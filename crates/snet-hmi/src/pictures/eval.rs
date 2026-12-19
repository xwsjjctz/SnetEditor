//! Evaluating dynamic links against live values: an [`ItemSource`] over the live table and the
//! tag registry, and the link rule step (linear / table / format).

use super::model::{ExtProp, Instance};
use crate::core::{LiveSource, LiveValue, SymbolResolver, Tag, TagId, TagRegistry, ValueKind};
use serde_json::{json, Value as Json};
use snet_protocol::expression::{
    Dialect, EvalContext, Expr, ItemName, ItemRef, ItemSource, Value, POINT_ATTRIBUTES,
};
use snet_protocol::picture_runtime::{Link, LinkRule, ScriptType};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
};

/// What evaluating one link (or condition) came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Number(f64),
    Text(String),
    /// Cannot be computed by this backend (unknown item, script outside the supported
    /// superset, rule not implemented ...). Static: asking again will not help.
    Unsupported(String),
    /// Could be computed, but an input has no live value yet.
    Unavailable(String),
}

impl Outcome {
    pub fn to_json(&self) -> Json {
        match self {
            Outcome::Number(v) => super::json::num(*v),
            Outcome::Text(s) => json!(s),
            Outcome::Unsupported(reason) => json!({"unsupported": reason}),
            Outcome::Unavailable(reason) => json!({"unavailable": reason}),
        }
    }
}

/// `S<digits>_<hex program>_<block>`: an algorithm block symbol, whose pins the
/// [`SymbolResolver`] maps to record points.
pub fn looks_like_pin_symbol(tag: &str) -> bool {
    let mut chars = tag.chars();
    if !matches!(chars.next(), Some('S' | 's')) {
        return false;
    }
    let rest = chars.as_str();
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && rest[digits..].starts_with('_') && rest.len() > digits + 1
}

enum Miss {
    Unsupported(String),
    Unavailable(String),
}

/// Reads items for the expression evaluator and remembers why a read failed and which
/// live values were stale.
pub struct LiveItems<'a> {
    pub registry: &'a TagRegistry,
    pub live: &'a dyn LiveSource,
    pub symbols: &'a dyn SymbolResolver,
    /// `TAG.ATTR` (upper case) → value, taking precedence over everything (`?point=`).
    pub overrides: &'a HashMap<String, f64>,
    miss: RefCell<Option<Miss>>,
    stale: RefCell<BTreeSet<String>>,
}

impl<'a> LiveItems<'a> {
    pub fn new(
        registry: &'a TagRegistry,
        live: &'a dyn LiveSource,
        symbols: &'a dyn SymbolResolver,
        overrides: &'a HashMap<String, f64>,
    ) -> Self {
        Self {
            registry,
            live,
            symbols,
            overrides,
            miss: RefCell::new(None),
            stale: RefCell::new(BTreeSet::new()),
        }
    }

    /// Stale tags touched so far.
    pub fn stale_tags(&self) -> BTreeSet<String> {
        self.stale.borrow().clone()
    }

    fn miss(&self, miss: Miss) -> Option<Value> {
        let mut slot = self.miss.borrow_mut();
        if slot.is_none() {
            *slot = Some(miss);
        }
        None
    }

    fn take_miss(&self) -> Option<Miss> {
        self.miss.borrow_mut().take()
    }

    fn live_number(&self, tag: &Tag) -> Option<(LiveValue, Value)> {
        let live = self.live.get(tag.id)?;
        let value = number_value(tag.kind, live.value);
        Some((live, value))
    }

    fn read_point(&self, tag: &Tag, attr: &str) -> Option<Value> {
        match attr {
            "AV" => match self.live_number(tag) {
                Some((live, value)) => {
                    if live.stale {
                        self.stale.borrow_mut().insert(tag.name.clone());
                    }
                    Some(value)
                }
                None => self.miss(Miss::Unavailable(format!("no live value for {}", tag.name))),
            },
            "QS" => match self.live.get(tag.id).and_then(|l| l.quality) {
                // The raw quality word; its bit meaning is not confirmed.
                Some(word) => Some(Value::Int(i64::from(word))),
                None => self.miss(Miss::Unavailable(format!(
                    "no quality word for {}",
                    tag.name
                ))),
            },
            "TG" => Some(Value::Str(tag.name.clone())),
            "CM" => Some(Value::Str(tag.comment.clone().unwrap_or_default())),
            "UN" => Some(Value::Str(tag.unit.clone().unwrap_or_default())),
            "HS" | "LS" => match tag.range {
                Some((low, high)) => Some(Value::Double(if attr == "HS" { high } else { low })),
                None => self.miss(Miss::Unsupported(format!(
                    "{}.{attr}: the point has no engineering range",
                    tag.name
                ))),
            },
            "HH" | "HI" | "LO" | "LL" | "DT" | "DB" => match alarm_limit(tag, attr) {
                Some(value) => Some(Value::Double(value)),
                None => self.miss(Miss::Unsupported(format!(
                    "{}.{attr}: not in the alarm summary of the point",
                    tag.name
                ))),
            },
            "AS" | "FC" => self.miss(Miss::Unsupported(format!(
                "{}.{attr}: attribute not mapped (alarm/quality bit semantics unconfirmed)",
                tag.name
            ))),
            _ => self.read_pin(&tag.name, attr),
        }
    }

    /// Algorithm block pin (`S0_B_2.SP1`) or template pin of a point, through the resolver.
    fn read_pin(&self, base: &str, pin: &str) -> Option<Value> {
        if !looks_like_pin_symbol(base) {
            return self.miss(Miss::Unsupported(format!(
                "{base}.{pin}: not a record-point attribute and not an algorithm block pin"
            )));
        }
        let symbol = format!("{base}.{pin}");
        let Some(id) = self.symbols.resolve_pin_for_read(&symbol) else {
            // A pin holding a constant in the program shows that constant.
            if let Some(constant) = self.symbols.pin_constant(&symbol) {
                return Some(Value::Double(constant));
            }
            return self.miss(Miss::Unsupported(format!("unknown pin {symbol}")));
        };
        match self.live.get(id) {
            Some(live) => {
                let kind = self
                    .registry
                    .get(id)
                    .map(|tag| tag.kind)
                    .unwrap_or(ValueKind::Float);
                if live.stale {
                    self.stale.borrow_mut().insert(symbol);
                }
                Some(number_value(kind, live.value))
            }
            None => self.miss(Miss::Unavailable(format!("no live value for {symbol}"))),
        }
    }
}

fn number_value(kind: ValueKind, value: f64) -> Value {
    match kind {
        ValueKind::Float => Value::Double(value),
        ValueKind::Int | ValueKind::Other => {
            if value.fract() == 0.0 && value.abs() < 9.0e18 {
                Value::Int(value as i64)
            } else {
                Value::Double(value)
            }
        }
    }
}

/// Alarm limit from the registry's alarm summary (shape owned by the alarms module; accepts
/// the vendor attribute names, case-insensitive, or the spelled-out ones).
fn alarm_limit(tag: &Tag, attr: &str) -> Option<f64> {
    let summary = tag.alarm.as_ref()?;
    let names: &[&str] = match attr {
        "HH" => &["hh", "high_high", "highhigh"],
        "HI" => &["hi", "high"],
        "LO" => &["lo", "low"],
        "LL" => &["ll", "low_low", "lowlow"],
        "DT" => &["dt", "deviation", "variation"],
        "DB" => &["db", "deadband", "dead_band"],
        _ => return None,
    };
    let object = summary.as_object()?;
    object.iter().find_map(|(key, value)| {
        let key = key.to_ascii_lowercase();
        names.contains(&key.as_str()).then(|| value.as_f64())?
    })
}

impl ItemSource for LiveItems<'_> {
    fn value(&self, item: &ItemRef) -> Option<Value> {
        let attr = item.attr_or_default().to_ascii_uppercase();
        if let Some(value) = self
            .overrides
            .get(&format!("{}.{attr}", item.tag.to_uppercase()))
        {
            return Some(Value::Double(*value));
        }
        match self.registry.by_name(&item.tag) {
            Some(tag) => self.read_point(tag, &attr),
            None => {
                if looks_like_pin_symbol(&item.tag) {
                    self.read_pin(&item.tag, &attr)
                } else if POINT_ATTRIBUTES.iter().any(|(name, _, _)| *name == attr) {
                    self.miss(Miss::Unsupported(format!(
                        "unknown record point {}",
                        item.tag
                    )))
                } else {
                    self.miss(Miss::Unsupported(format!(
                        "unknown item {}.{attr}",
                        item.tag
                    )))
                }
            }
        }
    }
}

/// Parse a link's source expression in the dialect its script type calls for.
pub fn compile_link(link: &Link) -> Result<Expr, String> {
    let source = link.expression.trim();
    if source.is_empty() {
        return Err("empty expression".into());
    }
    match link.script_type {
        ScriptType::SinglePoint | ScriptType::SimpleExpression => {
            snet_protocol::expression::parse(source, Dialect::Simple)
                .map_err(|e| format!("expression not parsed: {e}"))
        }
        ScriptType::Script => snet_protocol::expression::parse(source, Dialect::Script)
            .map_err(|e| format!("script outside the supported expression subset: {e}")),
        ScriptType::Unknown(n) => Err(format!("unknown script type {n}")),
    }
}

/// Parse a bare expression (an action condition): `script` selects the script superset.
pub fn compile_link_source(source: &str, script: bool) -> Result<Expr, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("empty expression".into());
    }
    let dialect = if script {
        Dialect::Script
    } else {
        Dialect::Simple
    };
    snet_protocol::expression::parse(source, dialect)
        .map_err(|e| format!("expression not parsed: {e}"))
}

/// Evaluate `expr`; `instance_tag` is what `.ATTR` items resolve against.
pub fn evaluate_expr(
    expr: &Expr,
    instance_tag: Option<&str>,
    items: &LiveItems<'_>,
) -> Result<Value, Outcome> {
    let ctx = EvalContext { instance_tag };
    let _ = items.take_miss();
    for name in expr.items() {
        if matches!(name, ItemName::Template { .. }) {
            return Err(Outcome::Unsupported(format!(
                "{}: reference to a template instance that is not bound in this picture",
                name.display_name()
            )));
        }
        if let Err(error) = name.resolve(&ctx) {
            return Err(Outcome::Unsupported(format!(
                "{}: no gallery-instance binding to resolve it against ({error})",
                name.display_name()
            )));
        }
    }
    match expr.evaluate(items, &ctx) {
        Ok(evaluation) => Ok(evaluation.value),
        Err(error) => Err(match items.take_miss() {
            Some(Miss::Unsupported(reason)) => Outcome::Unsupported(reason),
            Some(Miss::Unavailable(reason)) => Outcome::Unavailable(reason),
            None => Outcome::Unsupported(format!("evaluation failed: {error}")),
        }),
    }
}

/// Apply the link's rule to the expression value for a property of `prop_type`
/// (`[ValTypeName]`: 4 text, 0/9 float, 3/5/8 integer-like).
pub fn apply_rule(link: &Link, value: Value, prop_type: Option<i64>) -> Outcome {
    let text_prop = prop_type == Some(4);
    let number = match (&value, &link.rule) {
        // A text source shown as is. The editor's default rule for a text property is the
        // `%f` format, which would otherwise make every text-valued parameter unusable.
        (Value::Str(text), LinkRule::Direct | LinkRule::Format { .. }) => {
            return Outcome::Text(text.clone())
        }
        (Value::Str(_), _) => {
            return Outcome::Unsupported(
                "the rule needs a numeric source but the expression gave text".into(),
            )
        }
        (other, _) => other.as_f64().unwrap_or(0.0),
    };
    let finite = |v: f64| {
        if v.is_finite() {
            Outcome::Number(v)
        } else {
            Outcome::Unsupported("result is not a finite number".into())
        }
    };
    match &link.rule {
        LinkRule::Direct => {
            if text_prop {
                // Vendor runtime: a direct link on a text property gives an empty string.
                Outcome::Text(link.apply_text(number))
            } else {
                finite(number)
            }
        }
        LinkRule::Linear { .. } => match link.apply_number(number) {
            Some(v) => finite(v),
            None => Outcome::Unsupported("linear rule gave no number".into()),
        },
        LinkRule::Table { value_type, .. } => {
            if text_prop || *value_type == 4 {
                Outcome::Text(link.apply_text(number))
            } else {
                match link.apply_number(number) {
                    Some(v) => finite(v),
                    None => Outcome::Unsupported(
                        "the value table has text rows for a numeric property".into(),
                    ),
                }
            }
        }
        LinkRule::Format { .. } => Outcome::Text(link.apply_text(number)),
        LinkRule::DateTime { .. } => {
            Outcome::Unsupported("time-format rule: style table unconfirmed".into())
        }
        LinkRule::Other(n) => Outcome::Unsupported(format!("link rule {n} is not implemented")),
    }
}

/// Value of an instance extension property: the stored value, or its link's result.
fn ext_value(ext: &ExtProp, tag: Option<&str>, items: &LiveItems<'_>) -> Result<Value, Outcome> {
    let Some((link, compiled)) = &ext.link else {
        return Ok(ext.value.clone());
    };
    match evaluate_in(link, compiled, tag, &[], ext.value_type, items) {
        Outcome::Number(v) if v.fract() == 0.0 && v.abs() < 9.0e18 => Ok(Value::Int(v as i64)),
        Outcome::Number(v) => Ok(Value::Double(v)),
        Outcome::Text(text) => Ok(Value::Str(text)),
        Outcome::Unsupported(reason) => Err(Outcome::Unsupported(format!(
            "instance property .{}: {reason}",
            ext.name
        ))),
        Outcome::Unavailable(reason) => Err(Outcome::Unavailable(format!(
            "instance property .{}: {reason}",
            ext.name
        ))),
    }
}

/// Rebuild `expr` with `.NAME` items that name an instance extension property replaced by
/// the property's value.
fn substitute_ext(
    expr: &Expr,
    tag: Option<&str>,
    ext: &[ExtProp],
    items: &LiveItems<'_>,
) -> Result<Expr, Outcome> {
    let recurse = |e: &Expr| substitute_ext(e, tag, ext, items);
    Ok(match expr {
        Expr::Item(ItemName::Relative { attr }) => {
            match ext.iter().find(|p| p.name.eq_ignore_ascii_case(attr)) {
                Some(prop) => Expr::Literal(ext_value(prop, tag, items)?),
                None => expr.clone(),
            }
        }
        Expr::Literal(_) | Expr::Item(_) => expr.clone(),
        Expr::Unary(op, inner) => Expr::Unary(*op, Box::new(recurse(inner)?)),
        Expr::Binary(op, a, b) => Expr::Binary(*op, Box::new(recurse(a)?), Box::new(recurse(b)?)),
        Expr::Call(func, args) => Expr::Call(
            *func,
            args.iter().map(recurse).collect::<Result<Vec<_>, _>>()?,
        ),
        Expr::Assign(name, value) => Expr::Assign(name.clone(), Box::new(recurse(value)?)),
        Expr::If(cond, then, otherwise) => Expr::If(
            Box::new(recurse(cond)?),
            Box::new(recurse(then)?),
            match otherwise {
                Some(e) => Some(Box::new(recurse(e)?)),
                None => None,
            },
        ),
    })
}

fn evaluate_in(
    link: &Link,
    compiled: &Result<Expr, String>,
    tag: Option<&str>,
    ext: &[ExtProp],
    prop_type: Option<i64>,
    items: &LiveItems<'_>,
) -> Outcome {
    // The time-format rule shows the clock; its source expression is not evaluated.
    if matches!(link.rule, LinkRule::DateTime { .. }) {
        return Outcome::Unsupported("time-format rule: style table unconfirmed".into());
    }
    let expr = match compiled {
        Ok(expr) => expr,
        Err(reason) => return Outcome::Unsupported(reason.clone()),
    };
    match evaluate_with_ext(expr, tag, ext, items) {
        Ok(value) => apply_rule(link, value, prop_type),
        Err(outcome) => outcome,
    }
}

fn evaluate_with_ext(
    expr: &Expr,
    tag: Option<&str>,
    ext: &[ExtProp],
    items: &LiveItems<'_>,
) -> Result<Value, Outcome> {
    if ext.is_empty() {
        return evaluate_expr(expr, tag, items);
    }
    let substituted = substitute_ext(expr, tag, ext, items)?;
    evaluate_expr(&substituted, tag, items)
}

/// Evaluate a source expression inside an instance (extension properties and binding).
pub fn evaluate_source(
    expr: &Expr,
    instance: Option<&Instance>,
    items: &LiveItems<'_>,
) -> Result<Value, Outcome> {
    let tag = instance.and_then(|inst| inst.tag.as_deref());
    let ext = instance.map(|inst| inst.ext.as_slice()).unwrap_or_default();
    evaluate_with_ext(expr, tag, ext, items)
}

/// Whole link: expression (with the instance's extension properties and binding) then rule.
pub fn evaluate_link(
    link: &Link,
    compiled: &Result<Expr, String>,
    instance: Option<&Instance>,
    prop_type: Option<i64>,
    items: &LiveItems<'_>,
) -> Outcome {
    let tag = instance.and_then(|inst| inst.tag.as_deref());
    let ext = instance.map(|inst| inst.ext.as_slice()).unwrap_or_default();
    evaluate_in(link, compiled, tag, ext, prop_type, items)
}
/// Registry lookup that also accepts a packed index when exactly one point has it.
pub fn tag_by_index(registry: &TagRegistry, index: u32) -> Option<&Tag> {
    let mut found = registry
        .all()
        .iter()
        .filter(|tag| u32::from(tag.id.index) == index);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// `TagId` as `{name, station, index}`.
pub fn tag_json(registry: &TagRegistry, id: TagId) -> Json {
    json!({
        "name": registry.get(id).map(|tag| tag.name.as_str()),
        "station": id.station,
        "index": id.index,
    })
}
