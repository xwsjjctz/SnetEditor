//! UWin "简单表达式" (simple expression): tokenizer, parser and evaluator.
//!
//! The operator station uses this one-line language in picture dynamic links
//! (`.AM==1`, `not P1001_Y`, `(1- .QS)+(.ALARM)`, `FV1001.AV*100/.range`) and in the
//! "execute simple expression" event action (`TAG.AV=2`). The grammar, precedence and evaluation
//! rules below were reconstructed from the expressions stored in sample pictures and from
//! how the operator station evaluates them (local notes).
//!
//! Scope and safety:
//!
//! * Everything here is pure and offline. Reading an item goes through [`ItemSource`];
//!   assignments (`ITEM.AV=1`) are *not* performed, they are returned as
//!   [`Evaluation::assignments`] for the caller to act on.
//! * [`Dialect::Simple`] mirrors the vendor engine (space is the only whitespace, 256
//!   characters at most, keywords and functions case-insensitive).
//! * Pictures also carry dynamic links of the *script* kind (link type 1, evaluated by
//!   the vendor script manager). [`Dialect::Script`] is a
//!   best-effort superset for those: tabs/newlines count as blanks, and
//!   `IF … THEN … [ELSE …] END IF` plus `~` are accepted.
//!
//! Item references are *syntactic* ([`ItemName`]) until they meet an [`EvalContext`]:
//! `.ATTR` is template-relative and is resolved against the context tag of the gallery
//! instance the expression lives in; `#Name.ATTR#` names a template instance explicitly.
//! The resolved form handed to [`ItemSource`] is [`ItemRef`].

use std::{collections::HashMap, fmt};

/// Largest source length the vendor accepts (in GBK bytes: ASCII 1, anything else 2).
pub const MAX_SOURCE_LEN: usize = 256;
/// The vendor rejects expressions that compile to more than this many nodes (`表达式过长`).
pub const MAX_NODES: usize = 64;
/// Magnitude limit of every intermediate number (`溢出` beyond it): 2^96 - 1.
pub const NUMBER_LIMIT: f64 = 7.92282e28;
/// `==` / `!=` treat two numbers closer than this as equal.
pub const EQ_TOLERANCE: f64 = 1e-7;
/// Value of the `TIME()` pseudo function (a constant string).
pub const TIME_FUNCTION_VALUE: &str = "202008251330";

/// Point attribute names the operator station documents, `(name, meaning, analog_only)`.
///
/// Digital points only expose `AV QS AS TG FC UN CM`; the limit/deadband attributes are
/// analog only. Template pins (`.AM`, `.ALARM`, `.RF`, ...) and algorithm-block pins
/// (`BLOCK.SP1`, `BLOCK.Q`, ...) are user/library defined and are not listed here.
pub const POINT_ATTRIBUTES: &[(&str, &str, bool)] = &[
    ("AV", "实时值", false),
    ("QS", "质量戳（0 异常，1 正常）", false),
    ("AS", "报警状态（0 无报警，1 有报警）", false),
    ("TG", "位号", false),
    ("FC", "特征标识", false),
    ("UN", "工程单位", false),
    ("CM", "注释信息", false),
    ("HS", "工程上限", true),
    ("LS", "工程下限", true),
    ("HH", "高高限值", true),
    ("HI", "高报限值", true),
    ("LO", "低报限值", true),
    ("LL", "低低限值", true),
    ("DT", "变差限值", true),
    ("DB", "死区限值", true),
];

/// A runtime value. The vendor keeps every number in a double with an int/double tag;
/// booleans are the integers 0 and 1.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i64),
    Double(f64),
    Str(String),
}

impl Value {
    /// Numeric view (`None` for strings).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::Double(v) => Some(*v),
            Value::Str(_) => None,
        }
    }

    /// Truthiness the way `AND`/`OR`/conditions see it: any non-zero number. Strings have
    /// no truth value.
    pub fn is_true(&self) -> Option<bool> {
        self.as_f64().map(|v| v != 0.0)
    }

    fn from_f64_int(v: f64) -> Value {
        if v.fract() == 0.0 && v.abs() < 9.0e18 {
            Value::Int(v as i64)
        } else {
            Value::Double(v)
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(v) => write!(f, "{v}"),
            Value::Double(v) => f.write_str(&format_double(*v)),
            Value::Str(s) => f.write_str(s),
        }
    }
}

/// `STRING(x)` formatting of a double: integer digits, then `.dddd` (four truncated
/// decimals) only when there is a fractional part.
fn format_double(v: f64) -> String {
    let neg = v < 0.0;
    let abs = v.abs();
    let int_part = abs.trunc();
    let frac = abs - int_part;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&format!("{int_part:.0}"));
    if frac > 0.0 {
        let digits = (frac * 10_000.0 + 1e-9).trunc() as u32;
        out.push_str(&format!(".{digits:04}"));
    }
    out
}

/// A fully resolved item, as an [`ItemSource`] sees it: `tag` plus an optional attribute.
/// `attr == None` is the bare-tag form (`not P1001_Y`) and means the default attribute
/// `AV`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ItemRef {
    pub tag: String,
    pub attr: Option<String>,
}

impl ItemRef {
    /// The attribute, with the bare-tag default (`AV`) filled in.
    pub fn attr_or_default(&self) -> &str {
        self.attr.as_deref().unwrap_or("AV")
    }

    /// Canonical `TAG.ATTR` key (attribute upper-cased, `AV` for a bare tag).
    pub fn key(&self) -> String {
        format!(
            "{}.{}",
            self.tag,
            self.attr_or_default().to_ascii_uppercase()
        )
    }
}

/// How an item is written in the expression text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemName {
    /// `TAG`, `TAG.ATTR` (split at the first dot; later dots stay in the attribute).
    Named { tag: String, attr: Option<String> },
    /// `#Name.ATTR#`: an explicit template instance member.
    Template { name: String, attr: Option<String> },
    /// `.ATTR`: a pin of the template instance the expression belongs to.
    Relative { attr: String },
}

impl ItemName {
    /// Resolve against the context tag (the gallery instance's bound tag).
    pub fn resolve(&self, ctx: &EvalContext<'_>) -> Result<ItemRef, ExprError> {
        match self {
            ItemName::Named { tag, attr } | ItemName::Template { name: tag, attr } => Ok(ItemRef {
                tag: tag.clone(),
                attr: attr.clone(),
            }),
            ItemName::Relative { attr } => match ctx.instance_tag {
                Some(tag) => Ok(ItemRef {
                    tag: tag.to_owned(),
                    attr: Some(attr.clone()),
                }),
                None => Err(ExprError::eval(EvalErrorKind::NoContext(format!(
                    ".{attr}"
                )))),
            },
        }
    }

    /// The text form (`TAG.ATTR`, `.ATTR`, `#NAME.ATTR#`).
    pub fn display_name(&self) -> String {
        match self {
            ItemName::Named { tag, attr: None } => tag.clone(),
            ItemName::Named {
                tag,
                attr: Some(attr),
            } => format!("{tag}.{attr}"),
            ItemName::Template { name, attr: None } => format!("#{name}#"),
            ItemName::Template {
                name,
                attr: Some(attr),
            } => format!("#{name}.{attr}#"),
            ItemName::Relative { attr } => format!(".{attr}"),
        }
    }
}

fn split_item(text: &str) -> (String, Option<String>) {
    match text.split_once('.') {
        Some((tag, attr)) => (tag.to_owned(), Some(attr.to_owned())),
        None => (text.to_owned(), None),
    }
}

/// Where the evaluator reads item values from.
pub trait ItemSource {
    /// Current value of a resolved item, `None` when the item is unknown or has no value.
    fn value(&self, item: &ItemRef) -> Option<Value>;
}

/// Test/offline source: values keyed by [`ItemRef::key`] (`TAG.ATTR`, attribute upper-case).
impl ItemSource for HashMap<String, Value> {
    fn value(&self, item: &ItemRef) -> Option<Value> {
        self.get(&item.key()).cloned()
    }
}

/// Evaluation context: the tag a `.ATTR` relative reference resolves against.
#[derive(Clone, Copy, Debug, Default)]
pub struct EvalContext<'a> {
    pub instance_tag: Option<&'a str>,
}

impl<'a> EvalContext<'a> {
    pub fn with_instance(tag: &'a str) -> Self {
        Self {
            instance_tag: Some(tag),
        }
    }
}

/// Which language to accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// The vendor's "simple expression" language (picture link type 2, event expressions).
    Simple,
    /// Superset for script-type links (type 1): free whitespace, `IF…THEN…ELSE…END IF`, `~`.
    Script,
}

/// Binary operators, lowest to highest precedence (see [`BinOp::precedence`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Or,
    And,
    BitOr,
    BitAnd,
    Xor,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    Shl,
    Shr,
    Add,
    Sub,
    Mul,
    Div,
    IntDiv,
    Rem,
    Pow,
}

impl BinOp {
    /// Vendor priority classes: `=`0 `OR`1 `AND`2 `|`3 `&`4 `XOR`5 `== !=`6
    /// `< > <= >=`7 `<< >>`8 `+ -`9 `* / \ %`10 `^`11 (prefix `NOT ! -` bind at 12).
    pub fn precedence(self) -> u8 {
        match self {
            BinOp::Or => 1,
            BinOp::And => 2,
            BinOp::BitOr => 3,
            BinOp::BitAnd => 4,
            BinOp::Xor => 5,
            BinOp::Eq | BinOp::Ne => 6,
            BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => 7,
            BinOp::Shl | BinOp::Shr => 8,
            BinOp::Add | BinOp::Sub => 9,
            BinOp::Mul | BinOp::Div | BinOp::IntDiv | BinOp::Rem => 10,
            BinOp::Pow => 11,
        }
    }
}

const ASSIGN_PRECEDENCE: u8 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    /// `NOT x` / `!x`
    Not,
    /// `-x`
    Neg,
    /// `~x` (script dialect only)
    BitNot,
}

/// Built-in functions (keyword table 1 and `TIME`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Func {
    Abs,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sqr,
    Sqrt,
    Pow,
    Exp,
    Ln,
    Round,
    StrLen,
    LTrim,
    RTrim,
    Trim,
    Rgb,
    UMinus,
    Int,
    Double,
    Bool,
    Str,
    Hex,
    Time,
}

impl Func {
    fn lookup(upper: &str) -> Option<Func> {
        Some(match upper {
            "ABS" => Func::Abs,
            "SIN" => Func::Sin,
            "COS" => Func::Cos,
            "TAN" => Func::Tan,
            "ASIN" => Func::Asin,
            "ACOS" => Func::Acos,
            "ATAN" => Func::Atan,
            "SQR" => Func::Sqr,
            "SQRT" => Func::Sqrt,
            "POW" => Func::Pow,
            "EXP" => Func::Exp,
            "LN" => Func::Ln,
            "ROUND" => Func::Round,
            "STRLEN" => Func::StrLen,
            "LTRIM" => Func::LTrim,
            "RTRIM" => Func::RTrim,
            "TRIM" => Func::Trim,
            "RGB" => Func::Rgb,
            "UMINUS" => Func::UMinus,
            "INT" => Func::Int,
            "DOUBLE" => Func::Double,
            "BOOL" => Func::Bool,
            "STRING" => Func::Str,
            "HEX" => Func::Hex,
            "TIME" => Func::Time,
            _ => return None,
        })
    }

    /// Number of arguments (vendor: 1000-series = 1, 2000-series = 2, RGB = 3, TIME = 0).
    pub fn arity(self) -> usize {
        match self {
            Func::Time => 0,
            Func::Pow | Func::Round => 2,
            Func::Rgb => 3,
            _ => 1,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Func::Abs => "ABS",
            Func::Sin => "SIN",
            Func::Cos => "COS",
            Func::Tan => "TAN",
            Func::Asin => "ASIN",
            Func::Acos => "ACOS",
            Func::Atan => "ATAN",
            Func::Sqr => "SQR",
            Func::Sqrt => "SQRT",
            Func::Pow => "POW",
            Func::Exp => "EXP",
            Func::Ln => "LN",
            Func::Round => "ROUND",
            Func::StrLen => "STRLEN",
            Func::LTrim => "LTRIM",
            Func::RTrim => "RTRIM",
            Func::Trim => "TRIM",
            Func::Rgb => "RGB",
            Func::UMinus => "UMINUS",
            Func::Int => "INT",
            Func::Double => "DOUBLE",
            Func::Bool => "BOOL",
            Func::Str => "STRING",
            Func::Hex => "HEX",
            Func::Time => "TIME",
        }
    }
}

/// Parsed expression.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Literal(Value),
    Item(ItemName),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Call(Func, Vec<Expr>),
    /// `ITEM = value` (event actions only; never performed by [`Expr::evaluate`]).
    Assign(ItemName, Box<Expr>),
    /// Script dialect: `IF cond THEN a [ELSE b] END IF`.
    If(Box<Expr>, Box<Expr>, Option<Box<Expr>>),
}

impl Expr {
    /// Parse in the [`Dialect::Simple`] dialect.
    pub fn parse(src: &str) -> Result<Expr, ExprError> {
        parse(src, Dialect::Simple)
    }

    /// Items to subscribe to, including reads and writes in source order.
    /// Repeated references are preserved.
    pub fn items(&self) -> Vec<&ItemName> {
        let mut out = Vec::new();
        self.collect_items(&mut out);
        out
    }

    fn collect_items<'a>(&'a self, out: &mut Vec<&'a ItemName>) {
        match self {
            Expr::Literal(_) => {}
            Expr::Item(name) => out.push(name),
            Expr::Unary(_, e) => e.collect_items(out),
            Expr::Binary(_, a, b) => {
                a.collect_items(out);
                b.collect_items(out);
            }
            Expr::Call(_, args) => args.iter().for_each(|a| a.collect_items(out)),
            Expr::Assign(name, e) => {
                out.push(name);
                e.collect_items(out);
            }
            Expr::If(c, t, e) => {
                c.collect_items(out);
                t.collect_items(out);
                if let Some(e) = e {
                    e.collect_items(out);
                }
            }
        }
    }

    /// Number of compiled nodes (operands, operators, calls) as the vendor counts them.
    pub fn node_count(&self) -> usize {
        match self {
            Expr::Literal(_) | Expr::Item(_) => 1,
            Expr::Unary(_, e) => 1 + e.node_count(),
            Expr::Binary(_, a, b) => 1 + a.node_count() + b.node_count(),
            Expr::Call(_, args) => 1 + args.iter().map(Expr::node_count).sum::<usize>(),
            Expr::Assign(_, e) => 2 + e.node_count(),
            Expr::If(c, t, e) => {
                1 + c.node_count() + t.node_count() + e.as_ref().map_or(0, |e| e.node_count())
            }
        }
    }

    /// Evaluate. Item reads go to `source`; assignments are collected, not performed.
    pub fn evaluate(
        &self,
        source: &dyn ItemSource,
        ctx: &EvalContext<'_>,
    ) -> Result<Evaluation, ExprError> {
        let mut assignments = Vec::new();
        let value = eval(self, source, ctx, &mut assignments)?;
        Ok(Evaluation { value, assignments })
    }

    /// Evaluate to a boolean (visibility / condition links). Strings have no truth value.
    pub fn evaluate_bool(
        &self,
        source: &dyn ItemSource,
        ctx: &EvalContext<'_>,
    ) -> Result<bool, ExprError> {
        let value = self.evaluate(source, ctx)?.value;
        value
            .is_true()
            .ok_or_else(|| ExprError::eval(EvalErrorKind::NotBoolean))
    }
}

/// Result of [`Expr::evaluate`].
#[derive(Clone, Debug, PartialEq)]
pub struct Evaluation {
    pub value: Value,
    /// Writes the expression asked for (`ITEM.AV = 1`), in evaluation order. The caller
    /// decides whether and how to perform them.
    pub assignments: Vec<Assignment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Assignment {
    pub item: ItemRef,
    pub value: Value,
}

// ---------------------------------------------------------------------------------------
// errors

/// Why parsing failed. Messages follow the vendor's (`语法错误`, `类型不匹配`, ...).
#[derive(Clone, Debug, PartialEq)]
pub enum ParseErrorKind {
    Empty,
    TooLong,
    TooManyNodes,
    /// Character the lexer cannot classify (`不合法输入,不能识别`).
    UnknownChar(char),
    /// `请于数字后增加空格`: a letter right after a number.
    SpaceAfterNumber,
    /// `"."后缺少小数部分`
    MissingFraction,
    NumberOverflow,
    /// `缺少"`, `缺少'`, `缺少#`
    Unterminated(char),
    /// `转义字符的使用没有意义`: only `\"` and `\\` are escapes.
    BadEscape,
    /// `位置错误`: a token where it cannot be.
    Misplaced(String),
    /// `语句最后缺少参数` / `前缺少参与计算的参数`
    MissingOperand,
    /// `缺少)`
    MissingCloseParen,
    /// `缺少(` / function name without `(`
    MissingOpenParen,
    /// `前缺少计算符`: two operands next to each other.
    MissingOperator,
    /// Wrong number of function arguments.
    ArgCount {
        func: &'static str,
        expected: usize,
        got: usize,
    },
    /// `赋值失败,=左边对象不可赋值`
    NotAssignable,
    /// Script dialect only: malformed `IF … THEN … END IF`.
    BadIf,
    /// Input left over after a complete expression.
    TrailingInput(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum EvalErrorKind {
    /// `溢出`: result outside ±7.92282e28 (also division by zero).
    Overflow,
    /// `类型不匹配;…`
    TypeMismatch(&'static str),
    /// Item unknown / no value (`读取对象失败`).
    ItemUnavailable(String),
    /// `.ATTR` used without an instance context.
    NoContext(String),
    /// A function argument outside its domain (`LN` ≤ 0, `SQRT` < 0, ...).
    Domain(&'static str),
    /// A condition produced a string.
    NotBoolean,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprErrorKind {
    Parse(ParseErrorKind),
    Eval(EvalErrorKind),
}

/// Parse or evaluation error; `pos` is the character offset for parse errors.
#[derive(Clone, Debug, PartialEq)]
pub struct ExprError {
    pub kind: ExprErrorKind,
    pub pos: Option<usize>,
}

impl ExprError {
    fn parse(kind: ParseErrorKind, pos: usize) -> Self {
        Self {
            kind: ExprErrorKind::Parse(kind),
            pos: Some(pos),
        }
    }

    fn eval(kind: EvalErrorKind) -> Self {
        Self {
            kind: ExprErrorKind::Eval(kind),
            pos: None,
        }
    }
}

impl fmt::Display for ExprError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ExprErrorKind::Parse(kind) => {
                match kind {
                    ParseErrorKind::Empty => write!(f, "输入为空")?,
                    ParseErrorKind::TooLong => write!(f, "表达式过长")?,
                    ParseErrorKind::TooManyNodes => write!(f, "表达式过长（节点超过{MAX_NODES}）")?,
                    ParseErrorKind::UnknownChar(c) => write!(f, "不合法输入,不能识别'{c}'")?,
                    ParseErrorKind::SpaceAfterNumber => write!(f, "请于数字后增加空格")?,
                    ParseErrorKind::MissingFraction => write!(f, "\".\"后缺少小数部分")?,
                    ParseErrorKind::NumberOverflow => write!(f, "溢出")?,
                    ParseErrorKind::Unterminated(c) => write!(f, "缺少{c}")?,
                    ParseErrorKind::BadEscape => write!(f, "转义字符的使用没有意义")?,
                    ParseErrorKind::Misplaced(t) => write!(f, "位置错误 {t}")?,
                    ParseErrorKind::MissingOperand => write!(f, "语法错误;缺少参与计算的参数")?,
                    ParseErrorKind::MissingCloseParen => write!(f, "语法错误;缺少)")?,
                    ParseErrorKind::MissingOpenParen => write!(f, "语法错误;缺少(")?,
                    ParseErrorKind::MissingOperator => write!(f, "语法错误;缺少计算符")?,
                    ParseErrorKind::ArgCount {
                        func,
                        expected,
                        got,
                    } => write!(f, "语法错误;{func}需要{expected}个参数,实际{got}个")?,
                    ParseErrorKind::NotAssignable => write!(f, "赋值失败,=左边对象不可赋值")?,
                    ParseErrorKind::BadIf => write!(f, "语法错误;IF…THEN…END IF 不完整")?,
                    ParseErrorKind::TrailingInput(t) => write!(f, "语法错误;多余输入 {t}")?,
                }
                if let Some(pos) = self.pos {
                    write!(f, "（第{}个字符）", pos + 1)?;
                }
                Ok(())
            }
            ExprErrorKind::Eval(kind) => match kind {
                EvalErrorKind::Overflow => write!(f, "溢出"),
                EvalErrorKind::TypeMismatch(what) => write!(f, "类型不匹配;{what}"),
                EvalErrorKind::ItemUnavailable(item) => write!(f, "读取对象失败 {item}"),
                EvalErrorKind::NoContext(item) => {
                    write!(f, "相对引用 {item} 没有模板实例上下文")
                }
                EvalErrorKind::Domain(what) => write!(f, "{what}"),
                EvalErrorKind::NotBoolean => write!(f, "当前位置的结果不是布尔值"),
            },
        }
    }
}

impl std::error::Error for ExprError {}

// ---------------------------------------------------------------------------------------
// lexer

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Plus,
    Minus,
    Star,
    Slash,
    Backslash,
    Percent,
    Caret,
    Amp,
    Pipe,
    Bang,
    Assign,
    Lt,
    Gt,
    EqEq,
    Ne,
    Le,
    Ge,
    Shl,
    Shr,
    AndAnd,
    OrOr,
    Tilde,
    Xor,
}

impl Op {
    fn binary(self) -> Option<BinOp> {
        Some(match self {
            Op::Plus => BinOp::Add,
            Op::Minus => BinOp::Sub,
            Op::Star => BinOp::Mul,
            Op::Slash => BinOp::Div,
            Op::Backslash => BinOp::IntDiv,
            Op::Percent => BinOp::Rem,
            Op::Caret => BinOp::Pow,
            Op::Amp => BinOp::BitAnd,
            Op::Pipe => BinOp::BitOr,
            Op::Lt => BinOp::Lt,
            Op::Gt => BinOp::Gt,
            Op::EqEq => BinOp::Eq,
            Op::Ne => BinOp::Ne,
            Op::Le => BinOp::Le,
            Op::Ge => BinOp::Ge,
            Op::Shl => BinOp::Shl,
            Op::Shr => BinOp::Shr,
            Op::AndAnd => BinOp::And,
            Op::OrOr => BinOp::Or,
            Op::Xor => BinOp::Xor,
            Op::Bang | Op::Assign | Op::Tilde => return None,
        })
    }

    fn text(self) -> &'static str {
        match self {
            Op::Plus => "+",
            Op::Minus => "-",
            Op::Star => "*",
            Op::Slash => "/",
            Op::Backslash => "\\",
            Op::Percent => "%",
            Op::Caret => "^",
            Op::Amp => "&",
            Op::Pipe => "|",
            Op::Bang => "!",
            Op::Assign => "=",
            Op::Lt => "<",
            Op::Gt => ">",
            Op::EqEq => "==",
            Op::Ne => "!=",
            Op::Le => "<=",
            Op::Ge => ">=",
            Op::Shl => "<<",
            Op::Shr => ">>",
            Op::AndAnd => "&&",
            Op::OrOr => "||",
            Op::Tilde => "~",
            Op::Xor => "XOR",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(Value),
    Str(String),
    Item(ItemName),
    Func(Func),
    Op(Op),
    LParen,
    RParen,
    Comma,
    If,
    Then,
    Else,
    EndIf,
}

fn gbk_len(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

fn ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn ident_part(c: char) -> bool {
    ident_start(c) || c.is_ascii_digit()
}

fn lex(src: &str, dialect: Dialect) -> Result<Vec<(Tok, usize)>, ExprError> {
    let chars: Vec<char> = src.chars().collect();
    let script = dialect == Dialect::Script;
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let start = i;
        let err = |kind, at| ExprError::parse(kind, at);
        if c == ' ' || (script && matches!(c, '\t' | '\r' | '\n')) {
            i += 1;
        } else if c.is_ascii_digit() {
            let mut value = 0.0f64;
            while i < chars.len() && chars[i].is_ascii_digit() {
                value = value * 10.0 + f64::from(chars[i] as u8 - b'0');
                if value > NUMBER_LIMIT {
                    return Err(err(ParseErrorKind::NumberOverflow, start));
                }
                i += 1;
            }
            let mut is_double = false;
            if i < chars.len() && chars[i] == '.' {
                i += 1;
                if !(i < chars.len() && chars[i].is_ascii_digit()) {
                    return Err(err(ParseErrorKind::MissingFraction, start));
                }
                let mut scale = 0.1f64;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    value += f64::from(chars[i] as u8 - b'0') * scale;
                    scale *= 0.1;
                    i += 1;
                }
                is_double = true;
            }
            if i < chars.len() && chars[i].is_ascii_alphabetic() {
                return Err(err(ParseErrorKind::SpaceAfterNumber, i));
            }
            let literal = if is_double {
                Value::Double(value)
            } else {
                Value::from_f64_int(value)
            };
            out.push((Tok::Num(literal), start));
        } else if c == '"' {
            i += 1;
            let mut text = String::new();
            loop {
                match chars.get(i) {
                    None => return Err(err(ParseErrorKind::Unterminated('"'), start)),
                    Some('"') => {
                        i += 1;
                        break;
                    }
                    Some('\\') => match chars.get(i + 1) {
                        Some(&e @ ('"' | '\\')) => {
                            text.push(e);
                            i += 2;
                        }
                        Some(_) => return Err(err(ParseErrorKind::BadEscape, i)),
                        None => return Err(err(ParseErrorKind::Unterminated('"'), start)),
                    },
                    Some(&ch) => {
                        text.push(ch);
                        i += 1;
                    }
                }
            }
            out.push((Tok::Str(text), start));
        } else if c == '#' {
            let Some(len) = chars[i + 1..].iter().position(|&ch| ch == '#') else {
                return Err(err(ParseErrorKind::Unterminated('#'), start));
            };
            let inner: String = chars[i + 1..i + 1 + len].iter().collect();
            i += len + 2;
            let (name, attr) = split_item(&inner);
            out.push((Tok::Item(ItemName::Template { name, attr }), start));
        } else if c == '\'' {
            match (chars.get(i + 1), chars.get(i + 2)) {
                (Some(&ch), Some('\'')) if ch.is_ascii() => {
                    out.push((Tok::Num(Value::Int(i64::from(ch as u8))), start));
                    i += 3;
                }
                _ => return Err(err(ParseErrorKind::Unterminated('\''), start)),
            }
        } else if ident_start(c) {
            while i < chars.len() && (ident_part(chars[i]) || chars[i] == '.') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let upper = word.to_ascii_uppercase();
            let tok = match upper.as_str() {
                "OR" => Tok::Op(Op::OrOr),
                "AND" => Tok::Op(Op::AndAnd),
                "NOT" => Tok::Op(Op::Bang),
                "XOR" => Tok::Op(Op::Xor),
                "TRUE" => Tok::Num(Value::Int(1)),
                "FALSE" => Tok::Num(Value::Int(0)),
                "IF" if script => Tok::If,
                "THEN" if script => Tok::Then,
                "ELSE" if script => Tok::Else,
                "ENDIF" if script => Tok::EndIf,
                "END" if script => {
                    // `END IF`
                    let mut j = i;
                    while j < chars.len() && chars[j].is_whitespace() {
                        j += 1;
                    }
                    let word2: String = chars[j..]
                        .iter()
                        .take_while(|ch| ch.is_ascii_alphabetic())
                        .collect();
                    if word2.eq_ignore_ascii_case("IF") {
                        i = j + 2;
                        Tok::EndIf
                    } else {
                        Tok::Item(ItemName::Named {
                            tag: word,
                            attr: None,
                        })
                    }
                }
                other => match Func::lookup(other) {
                    Some(func) => Tok::Func(func),
                    None => {
                        let (tag, attr) = split_item(&word);
                        Tok::Item(ItemName::Named { tag, attr })
                    }
                },
            };
            out.push((tok, start));
        } else if c == '.'
            && chars
                .get(i + 1)
                .is_some_and(|&n| n.is_ascii_alphabetic() || n == '_' || !n.is_ascii())
        {
            i += 1;
            let name_start = i;
            while i < chars.len() && ident_part(chars[i]) {
                i += 1;
            }
            let attr: String = chars[name_start..i].iter().collect();
            out.push((Tok::Item(ItemName::Relative { attr }), start));
        } else {
            let next = chars.get(i + 1).copied();
            let (tok, len) = match (c, next) {
                ('+', _) => (Tok::Op(Op::Plus), 1),
                ('-', _) => (Tok::Op(Op::Minus), 1),
                ('*', _) => (Tok::Op(Op::Star), 1),
                ('/', _) => (Tok::Op(Op::Slash), 1),
                ('\\', _) => (Tok::Op(Op::Backslash), 1),
                ('%', _) => (Tok::Op(Op::Percent), 1),
                ('^', _) => (Tok::Op(Op::Caret), 1),
                ('(', _) => (Tok::LParen, 1),
                (')', _) => (Tok::RParen, 1),
                (',', _) => (Tok::Comma, 1),
                ('&', Some('&')) => (Tok::Op(Op::AndAnd), 2),
                ('&', _) => (Tok::Op(Op::Amp), 1),
                ('|', Some('|')) => (Tok::Op(Op::OrOr), 2),
                ('|', _) => (Tok::Op(Op::Pipe), 1),
                ('!', Some('=')) => (Tok::Op(Op::Ne), 2),
                ('!', _) => (Tok::Op(Op::Bang), 1),
                ('=', Some('=')) => (Tok::Op(Op::EqEq), 2),
                ('=', _) => (Tok::Op(Op::Assign), 1),
                ('<', Some('=')) => (Tok::Op(Op::Le), 2),
                ('<', Some('<')) => (Tok::Op(Op::Shl), 2),
                ('<', _) => (Tok::Op(Op::Lt), 1),
                ('>', Some('=')) => (Tok::Op(Op::Ge), 2),
                ('>', Some('>')) => (Tok::Op(Op::Shr), 2),
                ('>', _) => (Tok::Op(Op::Gt), 1),
                ('~', _) if script => (Tok::Op(Op::Tilde), 1),
                ('.', _) => return Err(err(ParseErrorKind::Misplaced(".".into()), start)),
                (other, _) => return Err(err(ParseErrorKind::UnknownChar(other), start)),
            };
            out.push((tok, start));
            i += len;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// parser

/// Parse `src` in the given dialect.
pub fn parse(src: &str, dialect: Dialect) -> Result<Expr, ExprError> {
    if dialect == Dialect::Simple && gbk_len(src) > MAX_SOURCE_LEN {
        return Err(ExprError::parse(ParseErrorKind::TooLong, 0));
    }
    let tokens = lex(src, dialect)?;
    if tokens.is_empty() {
        return Err(ExprError::parse(ParseErrorKind::Empty, 0));
    }
    let end = src.chars().count();
    let mut parser = Parser {
        tokens,
        pos: 0,
        end,
        dialect,
    };
    let expr = parser.parse_top()?;
    if let Some((tok, at)) = parser.tokens.get(parser.pos) {
        let text = match tok {
            Tok::RParen => ")".to_owned(),
            Tok::Comma => ",".to_owned(),
            Tok::Num(v) => v.to_string(),
            Tok::Str(s) => format!("\"{s}\""),
            Tok::Item(n) => n.display_name(),
            Tok::Func(f) => f.name().to_owned(),
            Tok::Op(o) => o.text().to_owned(),
            Tok::LParen => "(".to_owned(),
            Tok::If => "IF".to_owned(),
            Tok::Then => "THEN".to_owned(),
            Tok::Else => "ELSE".to_owned(),
            Tok::EndIf => "END IF".to_owned(),
        };
        let kind = match tok {
            Tok::RParen => ParseErrorKind::Misplaced(text),
            Tok::Num(_) | Tok::Str(_) | Tok::Item(_) | Tok::Func(_) | Tok::LParen => {
                ParseErrorKind::MissingOperator
            }
            _ => ParseErrorKind::TrailingInput(text),
        };
        return Err(ExprError::parse(kind, *at));
    }
    if dialect == Dialect::Simple && expr.node_count() > MAX_NODES {
        return Err(ExprError::parse(ParseErrorKind::TooManyNodes, 0));
    }
    Ok(expr)
}

struct Parser {
    tokens: Vec<(Tok, usize)>,
    pos: usize,
    end: usize,
    dialect: Dialect,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos).map(|(t, _)| t)
    }

    fn at(&self) -> usize {
        self.tokens.get(self.pos).map_or(self.end, |(_, p)| *p)
    }

    fn bump(&mut self) -> Option<(Tok, usize)> {
        let t = self.tokens.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn err(&self, kind: ParseErrorKind) -> ExprError {
        ExprError::parse(kind, self.at())
    }

    /// Whole input: a plain expression, or in the script dialect also an `IF` block.
    fn parse_top(&mut self) -> Result<Expr, ExprError> {
        self.parse_branch()
    }

    fn parse_branch(&mut self) -> Result<Expr, ExprError> {
        if self.dialect == Dialect::Script && self.peek() == Some(&Tok::If) {
            self.pos += 1;
            let cond = self.parse_binary(ASSIGN_PRECEDENCE)?;
            if self.bump().map(|(t, _)| t) != Some(Tok::Then) {
                return Err(self.err(ParseErrorKind::BadIf));
            }
            let then = self.parse_branch()?;
            let otherwise = if self.peek() == Some(&Tok::Else) {
                self.pos += 1;
                Some(Box::new(self.parse_branch()?))
            } else {
                None
            };
            if self.bump().map(|(t, _)| t) != Some(Tok::EndIf) {
                return Err(self.err(ParseErrorKind::BadIf));
            }
            return Ok(Expr::If(Box::new(cond), Box::new(then), otherwise));
        }
        self.parse_binary(ASSIGN_PRECEDENCE)
    }

    /// Precedence climbing; every binary operator (and `=`) is left associative.
    fn parse_binary(&mut self, min: u8) -> Result<Expr, ExprError> {
        let mut left = self.parse_unary()?;
        loop {
            let Some(&Tok::Op(op)) = self.peek() else {
                break;
            };
            if op == Op::Assign {
                if ASSIGN_PRECEDENCE < min {
                    break;
                }
                let at = self.at();
                self.pos += 1;
                let right = self.parse_binary(ASSIGN_PRECEDENCE + 1)?;
                let Expr::Item(name) = left else {
                    return Err(ExprError::parse(ParseErrorKind::NotAssignable, at));
                };
                left = Expr::Assign(name, Box::new(right));
                continue;
            }
            let Some(bin) = op.binary() else {
                break;
            };
            let prec = bin.precedence();
            if prec < min {
                break;
            }
            self.pos += 1;
            let right = self.parse_binary(prec + 1)?;
            left = Expr::Binary(bin, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    /// Prefix `NOT ! - ~` (priority 12, tighter than every binary operator).
    fn parse_unary(&mut self) -> Result<Expr, ExprError> {
        match self.peek() {
            Some(Tok::Op(Op::Bang)) => {
                self.pos += 1;
                Ok(Expr::Unary(UnOp::Not, Box::new(self.parse_unary()?)))
            }
            Some(Tok::Op(Op::Minus)) => {
                self.pos += 1;
                Ok(Expr::Unary(UnOp::Neg, Box::new(self.parse_unary()?)))
            }
            Some(Tok::Op(Op::Tilde)) => {
                self.pos += 1;
                Ok(Expr::Unary(UnOp::BitNot, Box::new(self.parse_unary()?)))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, ExprError> {
        let at = self.at();
        match self.bump() {
            None => Err(ExprError::parse(ParseErrorKind::MissingOperand, self.end)),
            Some((Tok::Num(v), _)) => Ok(Expr::Literal(v)),
            Some((Tok::Str(s), _)) => Ok(Expr::Literal(Value::Str(s))),
            Some((Tok::Item(n), _)) => Ok(Expr::Item(n)),
            Some((Tok::LParen, _)) => {
                let inner = self.parse_binary(ASSIGN_PRECEDENCE)?;
                match self.bump() {
                    Some((Tok::RParen, _)) => Ok(inner),
                    _ => Err(ExprError::parse(
                        ParseErrorKind::MissingCloseParen,
                        self.at(),
                    )),
                }
            }
            Some((Tok::Func(func), _)) => {
                if !matches!(self.peek(), Some(Tok::LParen)) {
                    return Err(self.err(ParseErrorKind::MissingOpenParen));
                }
                self.pos += 1;
                let mut args = Vec::new();
                if matches!(self.peek(), Some(Tok::RParen)) {
                    self.pos += 1;
                } else {
                    loop {
                        args.push(self.parse_binary(ASSIGN_PRECEDENCE)?);
                        match self.bump() {
                            Some((Tok::Comma, _)) => {}
                            Some((Tok::RParen, _)) => break,
                            _ => {
                                return Err(ExprError::parse(
                                    ParseErrorKind::MissingCloseParen,
                                    self.at(),
                                ))
                            }
                        }
                    }
                }
                if args.len() != func.arity() {
                    return Err(ExprError::parse(
                        ParseErrorKind::ArgCount {
                            func: func.name(),
                            expected: func.arity(),
                            got: args.len(),
                        },
                        at,
                    ));
                }
                Ok(Expr::Call(func, args))
            }
            Some((Tok::Op(op), pos)) => Err(ExprError::parse(
                ParseErrorKind::Misplaced(op.text().to_owned()),
                pos,
            )),
            Some((Tok::RParen, pos)) => Err(ExprError::parse(
                ParseErrorKind::Misplaced(")".to_owned()),
                pos,
            )),
            Some((Tok::Comma, pos)) => Err(ExprError::parse(
                ParseErrorKind::Misplaced(",".to_owned()),
                pos,
            )),
            Some((_, pos)) => Err(ExprError::parse(ParseErrorKind::BadIf, pos)),
        }
    }
}

// ---------------------------------------------------------------------------------------
// evaluator

fn mismatch(what: &'static str) -> ExprError {
    ExprError::eval(EvalErrorKind::TypeMismatch(what))
}

fn overflow() -> ExprError {
    ExprError::eval(EvalErrorKind::Overflow)
}

fn num(value: &Value, what: &'static str) -> Result<f64, ExprError> {
    value.as_f64().ok_or_else(|| mismatch(what))
}

/// Result of `+ - * ^`-style arithmetic: range check, Int tag preserved for int operands.
fn arith(result: f64, both_int: bool) -> Result<Value, ExprError> {
    if !result.is_finite() || result.abs() > NUMBER_LIMIT {
        return Err(overflow());
    }
    Ok(if both_int {
        Value::from_f64_int(result)
    } else {
        Value::Double(result)
    })
}

/// Truncating conversion used by the integer operators; operands beyond ±2^63 overflow.
fn to_i64(v: f64) -> Result<i64, ExprError> {
    if !(-9.223_372_036_854_776e18..=9.223_372_036_854_776e18).contains(&v) {
        return Err(overflow());
    }
    Ok(v as i64)
}

fn shift_left(a: i64, n: i64) -> i64 {
    if n >= 64 {
        0
    } else {
        a.wrapping_shl(n as u32)
    }
}

fn shift_right(a: i64, n: i64) -> i64 {
    if n >= 64 {
        if a < 0 {
            -1
        } else {
            0
        }
    } else {
        a >> n
    }
}

fn bool_value(b: bool) -> Value {
    Value::Int(i64::from(b))
}

fn eval(
    expr: &Expr,
    source: &dyn ItemSource,
    ctx: &EvalContext<'_>,
    writes: &mut Vec<Assignment>,
) -> Result<Value, ExprError> {
    match expr {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::Item(name) => {
            let item = name.resolve(ctx)?;
            source
                .value(&item)
                .ok_or_else(|| ExprError::eval(EvalErrorKind::ItemUnavailable(item.key())))
        }
        Expr::Unary(op, e) => {
            let v = eval(e, source, ctx, writes)?;
            match op {
                UnOp::Not => {
                    let x = num(&v, "NOT 不提供字符串操作")?;
                    Ok(bool_value(to_i64(x)? == 0))
                }
                UnOp::Neg => match v {
                    Value::Int(i) => Ok(Value::from_f64_int(-(i as f64))),
                    Value::Double(d) => Ok(Value::Double(-d)),
                    Value::Str(_) => Err(mismatch("\"-\"不提供字符串操作")),
                },
                UnOp::BitNot => {
                    let x = num(&v, "~ 不提供字符串操作")?;
                    Ok(Value::Int(!to_i64(x)?))
                }
            }
        }
        Expr::Binary(op, a, b) => {
            let l = eval(a, source, ctx, writes)?;
            let r = eval(b, source, ctx, writes)?;
            binary(*op, &l, &r)
        }
        Expr::Call(func, args) => {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(eval(arg, source, ctx, writes)?);
            }
            call(*func, &values)
        }
        Expr::Assign(name, e) => {
            let value = eval(e, source, ctx, writes)?;
            let item = name.resolve(ctx)?;
            writes.push(Assignment { item, value });
            Ok(Value::Int(1))
        }
        Expr::If(cond, then, otherwise) => {
            let c = eval(cond, source, ctx, writes)?;
            let truth = c
                .is_true()
                .ok_or_else(|| ExprError::eval(EvalErrorKind::NotBoolean))?;
            if truth {
                eval(then, source, ctx, writes)
            } else if let Some(other) = otherwise {
                eval(other, source, ctx, writes)
            } else {
                Ok(Value::Int(0))
            }
        }
    }
}

fn binary(op: BinOp, l: &Value, r: &Value) -> Result<Value, ExprError> {
    // `+` is the only operator that accepts two strings (concatenation).
    if op == BinOp::Add {
        match (l, r) {
            (Value::Str(a), Value::Str(b)) => {
                let mut s = a.clone();
                s.push_str(b);
                return Ok(Value::Str(s));
            }
            (Value::Str(_), _) | (_, Value::Str(_)) => {
                return Err(mismatch("字符串只能和字符串相加"));
            }
            _ => {}
        }
    }
    let what: &'static str = match op {
        BinOp::Sub => "\"-\" 号不提供字符串操作",
        BinOp::Mul => "\"*\" 号不提供字符串操作",
        BinOp::Div => "\"/\" 号不提供字符串操作",
        BinOp::IntDiv => "\"\\\" 号不提供字符串操作",
        BinOp::Rem => "\"%\" 号不提供字符串操作",
        BinOp::Pow => "求幂不提供字符串操作",
        BinOp::And | BinOp::Or | BinOp::BitAnd | BinOp::BitOr | BinOp::Shl | BinOp::Shr => {
            "与或非不提供字符串操作"
        }
        BinOp::Xor => "\"XOR\"不提供字符串操作",
        _ => "布尔结果不接受字符串参数",
    };
    let a = num(l, what)?;
    let b = num(r, what)?;
    let both_int = matches!((l, r), (Value::Int(_), Value::Int(_)));
    match op {
        BinOp::Add => arith(a + b, both_int),
        BinOp::Sub => arith(a - b, both_int),
        BinOp::Mul => arith(a * b, both_int),
        BinOp::Div => arith(a / b, false),
        BinOp::IntDiv => {
            let (x, y) = (to_i64(a)?, to_i64(b)?);
            if y == 0 {
                return Err(overflow());
            }
            Ok(Value::Int(x.wrapping_div(y)))
        }
        BinOp::Rem => {
            let (x, y) = (to_i64(a)?, to_i64(b)?);
            if y == 0 {
                return Err(overflow());
            }
            Ok(Value::Int(x.wrapping_rem(y)))
        }
        BinOp::Pow => {
            let p = a.powf(b);
            arith(p, both_int && b > 0.0)
        }
        BinOp::Or => Ok(bool_value(a != 0.0 || b != 0.0)),
        BinOp::And => Ok(bool_value(a != 0.0 && b != 0.0)),
        BinOp::BitOr => Ok(Value::Int(to_i64(a)? | to_i64(b)?)),
        BinOp::BitAnd => Ok(Value::Int(to_i64(a)? & to_i64(b)?)),
        BinOp::Xor => Ok(Value::Int(i64::from((a as i64 as i32) ^ (b as i64 as i32)))),
        BinOp::Eq => Ok(bool_value((a - b).abs() < EQ_TOLERANCE)),
        BinOp::Ne => Ok(bool_value((a - b).abs() >= EQ_TOLERANCE)),
        BinOp::Lt => Ok(bool_value(a < b)),
        BinOp::Gt => Ok(bool_value(a > b)),
        BinOp::Le => Ok(bool_value(a <= b)),
        BinOp::Ge => Ok(bool_value(a >= b)),
        BinOp::Shl => {
            let (x, n) = (to_i64(a)?, to_i64(b)?);
            Ok(Value::Int(if n > 0 {
                shift_left(x, n)
            } else {
                shift_right(x, n.saturating_neg())
            }))
        }
        BinOp::Shr => {
            let (x, n) = (to_i64(a)?, to_i64(b)?);
            Ok(Value::Int(if n > 0 {
                shift_right(x, n)
            } else {
                shift_left(x, n.saturating_neg())
            }))
        }
    }
}

fn hex_string(v: f64) -> String {
    let mut n = v.trunc();
    if n < 0.0 {
        n += 4_294_967_296.0;
    }
    format!("0x{:X}", n.max(0.0) as u64)
}

fn finite(v: f64) -> Result<Value, ExprError> {
    if v.is_finite() {
        Ok(Value::Double(v))
    } else {
        Err(overflow())
    }
}

fn call(func: Func, args: &[Value]) -> Result<Value, ExprError> {
    if func == Func::Time {
        return Ok(Value::Str(TIME_FUNCTION_VALUE.to_owned()));
    }
    // String-only functions first.
    match func {
        Func::StrLen => {
            return match &args[0] {
                Value::Str(s) => Ok(Value::Int(gbk_len(s) as i64)),
                _ => Err(mismatch("\"STRLEN\"只提供字符串操作")),
            }
        }
        Func::LTrim | Func::RTrim | Func::Trim => {
            return match &args[0] {
                Value::Str(s) => Ok(Value::Str(
                    match func {
                        Func::LTrim => s.trim_start_matches(' '),
                        Func::RTrim => s.trim_end_matches(' '),
                        _ => s.trim_matches(' '),
                    }
                    .to_owned(),
                )),
                _ => Err(mismatch("\"LTRIM\"只提供字符串操作")),
            }
        }
        Func::Str => {
            return Ok(Value::Str(match &args[0] {
                Value::Str(s) => s.clone(),
                other => other.to_string(),
            }))
        }
        _ => {}
    }
    let x = num(&args[0], "数值函数接收到了字符串参数")?;
    match func {
        Func::Abs => Ok(match &args[0] {
            Value::Int(i) => Value::from_f64_int((*i as f64).abs()),
            _ => Value::Double(x.abs()),
        }),
        Func::Sin => finite(x.sin()),
        Func::Cos => finite(x.cos()),
        Func::Tan => finite(x.tan()),
        Func::Asin => finite(x.asin()),
        Func::Acos => finite(x.acos()),
        Func::Atan => finite(x.atan()),
        Func::Sqr => finite(x * x),
        Func::Sqrt => {
            if x < 0.0 {
                Err(ExprError::eval(EvalErrorKind::Domain(
                    "\"SQRT\"参数要大于等于0",
                )))
            } else {
                finite(x.sqrt())
            }
        }
        Func::Exp => finite(x.exp()),
        Func::Ln => {
            if x <= 0.0 {
                Err(ExprError::eval(EvalErrorKind::Domain("\"LN\"参数要大于0")))
            } else {
                finite(x.ln())
            }
        }
        Func::Pow => {
            let y = num(&args[1], "数值函数接收到了字符串参数")?;
            arith(
                x.powf(y),
                matches!((&args[0], &args[1]), (Value::Int(_), Value::Int(_))) && y > 0.0,
            )
        }
        Func::Round => {
            let n = num(&args[1], "四舍五入不提供字符串操作")?;
            let digits = n.trunc() as i32;
            if digits >= 0 {
                let scale = 10f64.powi(digits);
                finite((x * scale).round() / scale)
            } else {
                let scale = 10f64.powi(-digits);
                finite((x / scale).round() * scale)
            }
        }
        Func::Rgb => {
            let g = num(&args[1], "\"rgb\"不提供字符串操作")?;
            let b = num(&args[2], "\"rgb\"不提供字符串操作")?;
            if [x, g, b].iter().any(|c| !(0.0..=255.0).contains(c)) {
                return Err(overflow());
            }
            Ok(Value::Int(
                (x as i64) | ((g as i64) << 8) | ((b as i64) << 16),
            ))
        }
        Func::UMinus => Ok(match &args[0] {
            Value::Int(i) => Value::from_f64_int(-(*i as f64)),
            _ => Value::Double(-x),
        }),
        Func::Int => Ok(Value::Int(to_i64(x.trunc())?)),
        Func::Double => Ok(Value::Double(x)),
        Func::Bool => Ok(bool_value(x != 0.0)),
        Func::Hex => Ok(Value::Str(hex_string(x))),
        Func::Time | Func::StrLen | Func::LTrim | Func::RTrim | Func::Trim | Func::Str => {
            unreachable!("handled above")
        }
    }
}

// ---------------------------------------------------------------------------------------
// tests

#[cfg(test)]
mod tests {
    use super::*;

    fn src(entries: &[(&str, Value)]) -> HashMap<String, Value> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    fn run(text: &str, source: &HashMap<String, Value>) -> Value {
        let ctx = EvalContext::with_instance("FV1001");
        Expr::parse(text)
            .unwrap_or_else(|e| panic!("{text}: {e}"))
            .evaluate(source, &ctx)
            .unwrap_or_else(|e| panic!("{text}: {e}"))
            .value
    }

    fn run_err(text: &str, source: &HashMap<String, Value>) -> ExprError {
        let ctx = EvalContext::with_instance("FV1001");
        Expr::parse(text)
            .unwrap_or_else(|e| panic!("{text}: {e}"))
            .evaluate(source, &ctx)
            .expect_err(text)
    }

    fn parse_err(text: &str) -> ParseErrorKind {
        match Expr::parse(text).expect_err(text).kind {
            ExprErrorKind::Parse(k) => k,
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn arithmetic_precedence_and_types() {
        let s = src(&[]);
        assert_eq!(run("1+2*3", &s), Value::Int(7));
        assert_eq!(run("(1+2)*3", &s), Value::Int(9));
        assert_eq!(run("2*(3+5)/4+100", &s), Value::Double(104.0));
        assert_eq!(run("7/2", &s), Value::Double(3.5));
        assert_eq!(run("12\\5", &s), Value::Int(2));
        assert_eq!(run("12%5", &s), Value::Int(2));
        assert_eq!(run("-12%5", &s), Value::Int(-2));
        assert_eq!(run("2^3", &s), Value::Int(8));
        let Value::Double(root) = run("2^0.5", &s) else {
            panic!()
        };
        assert!((root - 2f64.sqrt()).abs() < 1e-12);
        // Left associative: (2^3)^2.
        assert_eq!(run("2^3^2", &s), Value::Int(64));
        assert_eq!(run("10-4-3", &s), Value::Int(3));
        assert_eq!(run("1.5+1", &s), Value::Double(2.5));
    }

    #[test]
    fn prefix_operators_bind_tighter_than_power() {
        let s = src(&[]);
        // Vendor quirk: unary minus has priority 12, above `^` (11).
        assert_eq!(run("-2^2", &s), Value::Int(4));
        assert_eq!(run("2^-1", &s), Value::Double(0.5));
        assert_eq!(run("--3", &s), Value::Int(3));
        assert_eq!(run("1<=-3", &s), Value::Int(0));
        // NOT also binds tighter than comparison: (NOT 0) == 1.
        assert_eq!(run("NOT 0 == 1", &s), Value::Int(1));
        assert_eq!(run("!0", &s), Value::Int(1));
        // NOT truncates to an integer first.
        assert_eq!(run("NOT 0.5", &s), Value::Int(1));
    }

    #[test]
    fn logic_and_comparison_precedence() {
        let s = src(&[]);
        assert_eq!(run("1 AND 0", &s), Value::Int(0));
        assert_eq!(run("1 OR 0", &s), Value::Int(1));
        assert_eq!(run("1 && 0 || 1", &s), Value::Int(1));
        // AND is below the comparison and bitwise levels, OR below AND.
        assert_eq!(run("1 OR 0 AND 0", &s), Value::Int(1));
        assert_eq!(run("2 > 1 AND 3 > 2", &s), Value::Int(1));
        assert_eq!(run("1 XOR 0", &s), Value::Int(1));
        assert_eq!(run("1 XOR 1", &s), Value::Int(0));
        assert_eq!(run("12>3", &s), Value::Int(1));
        assert_eq!(run("3>=3", &s), Value::Int(1));
        assert_eq!(run("3!=3", &s), Value::Int(0));
        assert_eq!(run("1.00000001==1", &s), Value::Int(1));
        assert_eq!(run("1.001==1", &s), Value::Int(0));
        // `|` (3) and `&` (4) sit below the comparison level (6): `4 | 2 == 2` is
        // `4 | (2 == 2)`.
        assert_eq!(run("4 | 2 == 2", &s), Value::Int(5));
    }

    #[test]
    fn bitwise_and_shifts() {
        let s = src(&[]);
        assert_eq!(run("4095 & 1024", &s), Value::Int(1024));
        assert_eq!(run("4095 | 1024", &s), Value::Int(4095));
        assert_eq!(run("3<<5", &s), Value::Int(96));
        assert_eq!(run("96>>5", &s), Value::Int(3));
        // Negative counts reverse direction.
        assert_eq!(run("96<<-5", &s), Value::Int(3));
        assert_eq!(run("5 & 7", &s), Value::Int(5));
    }

    #[test]
    fn items_default_attribute_and_attributes() {
        let s = src(&[
            ("P1001_Y.AV", Value::Int(1)),
            ("FV1001.AV", Value::Double(42.5)),
            ("FV1001.QS", Value::Int(1)),
            ("FV1001.ALARM", Value::Int(0)),
            ("FV1001.AM", Value::Int(1)),
        ]);
        assert_eq!(run("not P1001_Y", &s), Value::Int(0));
        assert_eq!(run("NOT P1001_Y.AV", &s), Value::Int(0));
        assert_eq!(run("!P1001_Y.av", &s), Value::Int(0));
        assert_eq!(run("FV1001.AV*2", &s), Value::Double(85.0));
        // Template-relative `.ATTR` resolves against the instance tag.
        assert_eq!(run(".AM==1", &s), Value::Int(1));
        assert_eq!(run("(1- .QS)+(.ALARM)", &s), Value::Int(0));
        assert_eq!(run(".AV", &s), Value::Double(42.5));
        assert_eq!(run(".QS+.ALARM", &s), Value::Int(1));
    }

    #[test]
    fn relative_items_need_a_context_and_unknown_items_fail() {
        let s = src(&[("FV1001.AV", Value::Int(1))]);
        let e = Expr::parse(".AV").unwrap();
        let err = e.evaluate(&s, &EvalContext::default()).unwrap_err();
        assert!(matches!(
            err.kind,
            ExprErrorKind::Eval(EvalErrorKind::NoContext(_))
        ));
        let err = run_err("MISSING.AV + 1", &s);
        assert!(matches!(
            err.kind,
            ExprErrorKind::Eval(EvalErrorKind::ItemUnavailable(_))
        ));
    }

    #[test]
    fn template_and_chinese_pin_names() {
        let s = src(&[
            ("PIDINST.PV", Value::Double(10.0)),
            ("PIDINST.Q", Value::Double(50.0)),
            ("FV1001.范围", Value::Double(200.0)),
        ]);
        assert_eq!(run("#PIDINST.PV#", &s), Value::Double(10.0));
        // Multi-byte pin names: `.范围` is relative; `#X.Q#` is explicit.
        assert_eq!(run("#PIDINST.Q#*100/.范围", &s), Value::Double(25.0));
        let e = Expr::parse("#PIDINST.Q#*100/.范围").unwrap();
        let names: Vec<String> = e.items().iter().map(|n| n.display_name()).collect();
        assert_eq!(names, ["#PIDINST.Q#", ".范围"]);
    }

    #[test]
    fn division_by_zero_and_domain_errors() {
        let s = src(&[]);
        assert!(matches!(
            run_err("1/0", &s).kind,
            ExprErrorKind::Eval(EvalErrorKind::Overflow)
        ));
        assert!(matches!(
            run_err("LN(0)", &s).kind,
            ExprErrorKind::Eval(EvalErrorKind::Domain(_))
        ));
        assert!(matches!(
            run_err("SQRT(-1)", &s).kind,
            ExprErrorKind::Eval(EvalErrorKind::Domain(_))
        ));
        assert!(matches!(
            run_err("7\\0", &s).kind,
            ExprErrorKind::Eval(EvalErrorKind::Overflow)
        ));
        assert!(matches!(
            run_err("99999999999*99999999999*99999999999*99999999999", &s).kind,
            ExprErrorKind::Eval(EvalErrorKind::Overflow)
        ));
    }

    #[test]
    fn functions() {
        let s = src(&[("FV1001.AV", Value::Double(3.7))]);
        assert_eq!(run("ABS(-23.3)", &s), Value::Double(23.3));
        assert_eq!(run("abs(-4)", &s), Value::Int(4));
        assert_eq!(run("SQR(3)", &s), Value::Double(9.0));
        assert_eq!(run("SQRT(4)", &s), Value::Double(2.0));
        assert_eq!(run("POW(4,2)", &s), Value::Int(16));
        assert_eq!(run("ROUND(2.4614,2)", &s), Value::Double(2.46));
        assert_eq!(run("ROUND(3.1,0)", &s), Value::Double(3.0));
        assert_eq!(run("ROUND(1234,-2)", &s), Value::Double(1200.0));
        assert_eq!(run("INT(3.14)", &s), Value::Int(3));
        assert_eq!(run("INT(.AV)", &s), Value::Int(3));
        assert_eq!(run("BOOL(2.3)", &s), Value::Int(1));
        assert_eq!(run("BOOL(0)", &s), Value::Int(0));
        assert_eq!(run("DOUBLE(2)", &s), Value::Double(2.0));
        assert_eq!(run("UMINUS(-1)", &s), Value::Int(1));
        assert_eq!(run("RGB(255,0,16)", &s), Value::Int(255 | (16 << 16)));
        assert_eq!(run("HEX(1023)", &s), Value::Str("0x3FF".into()));
        assert_eq!(run("HEX(-1)", &s), Value::Str("0xFFFFFFFF".into()));
        assert_eq!(run("STRING(12)", &s), Value::Str("12".into()));
        assert_eq!(run("STRING(1.5)", &s), Value::Str("1.5000".into()));
        assert_eq!(run("TIME()", &s), Value::Str(TIME_FUNCTION_VALUE.into()));
        let e = run("EXP(1)", &s);
        assert_eq!(e, Value::Double(1f64.exp()));
        assert_eq!(run("LN(1)", &s), Value::Double(0.0));
    }

    #[test]
    fn strings() {
        let s = src(&[("TAG1.CM", Value::Str("  pump  ".into()))]);
        assert_eq!(run("STRLEN(\"STRING\")", &s), Value::Int(6));
        assert_eq!(run("STRLEN(\"泵\")", &s), Value::Int(2));
        assert_eq!(run("\"STR\" + \"ING\"", &s), Value::Str("STRING".into()));
        assert_eq!(run("LTRIM(\"  a \")", &s), Value::Str("a ".into()));
        assert_eq!(run("RTRIM(\"  a \")", &s), Value::Str("  a".into()));
        assert_eq!(run("TRIM(TAG1.CM)", &s), Value::Str("pump".into()));
        assert_eq!(run("\"a\\\"b\\\\\"", &s), Value::Str("a\"b\\".into()));
        assert_eq!(run("'A'", &s), Value::Int(65));
        assert!(matches!(
            run_err("\"a\" + 1", &s).kind,
            ExprErrorKind::Eval(EvalErrorKind::TypeMismatch(_))
        ));
        assert!(matches!(
            run_err("\"a\" == \"a\"", &s).kind,
            ExprErrorKind::Eval(EvalErrorKind::TypeMismatch(_))
        ));
        assert!(matches!(
            run_err("\"a\" - \"a\"", &s).kind,
            ExprErrorKind::Eval(EvalErrorKind::TypeMismatch(_))
        ));
    }

    #[test]
    fn keywords_are_case_insensitive_and_true_false() {
        let s = src(&[]);
        assert_eq!(run("true and False", &s), Value::Int(0));
        assert_eq!(run("TRUE or false", &s), Value::Int(1));
        assert_eq!(run("Not true", &s), Value::Int(0));
        assert_eq!(run("sqrt(16)+Abs(-1)", &s), Value::Double(5.0));
    }

    #[test]
    fn assignment_is_returned_not_performed() {
        let s = src(&[("FV1001.AV", Value::Int(1))]);
        let e = Expr::parse("P1001_SP.AV=2*3").unwrap();
        let out = e.evaluate(&s, &EvalContext::default()).unwrap();
        assert_eq!(out.value, Value::Int(1));
        assert_eq!(
            out.assignments,
            [Assignment {
                item: ItemRef {
                    tag: "P1001_SP".into(),
                    attr: Some("AV".into())
                },
                value: Value::Int(6),
            }]
        );
        // `==` is not assignment; lowest precedence: the whole right side is the value.
        let e = Expr::parse(".AV = 1 == 1").unwrap();
        let out = e.evaluate(&s, &EvalContext::with_instance("T1")).unwrap();
        assert_eq!(out.assignments[0].value, Value::Int(1));
        assert_eq!(out.assignments[0].item.key(), "T1.AV");
        assert_eq!(parse_err("1 = 2"), ParseErrorKind::NotAssignable);
        assert_eq!(parse_err("(A.AV) + 1 = 2"), ParseErrorKind::NotAssignable);
    }

    #[test]
    fn items_listing_matches_source_order() {
        let e = Expr::parse("((NOT .Fb) AND P1.PF) OR (.Fb AND .Stop)").unwrap();
        let names: Vec<String> = e.items().iter().map(|n| n.display_name()).collect();
        assert_eq!(names, [".Fb", "P1.PF", ".Fb", ".Stop"]);
        let e = Expr::parse("A.AV=B.AV+1").unwrap();
        let names: Vec<String> = e.items().iter().map(|n| n.display_name()).collect();
        assert_eq!(names, ["A.AV", "B.AV"]);
    }

    #[test]
    fn syntax_errors_follow_the_vendor() {
        assert_eq!(parse_err(""), ParseErrorKind::Empty);
        assert_eq!(parse_err("   "), ParseErrorKind::Empty);
        assert_eq!(parse_err("1 +"), ParseErrorKind::MissingOperand);
        assert_eq!(parse_err("* 2"), ParseErrorKind::Misplaced("*".into()));
        assert_eq!(parse_err("(1+2"), ParseErrorKind::MissingCloseParen);
        assert!(matches!(parse_err("1+2)"), ParseErrorKind::Misplaced(_)));
        assert_eq!(parse_err("1 2"), ParseErrorKind::MissingOperator);
        assert_eq!(parse_err("3A"), ParseErrorKind::SpaceAfterNumber);
        assert_eq!(parse_err("1."), ParseErrorKind::MissingFraction);
        assert_eq!(parse_err("\"abc"), ParseErrorKind::Unterminated('"'));
        assert_eq!(parse_err("'ab'"), ParseErrorKind::Unterminated('\''));
        assert_eq!(parse_err("#abc"), ParseErrorKind::Unterminated('#'));
        assert_eq!(parse_err("\"a\\n\""), ParseErrorKind::BadEscape);
        assert_eq!(parse_err("1 ? 2"), ParseErrorKind::UnknownChar('?'));
        // Only the space character is blank: tab / newline are rejected.
        assert_eq!(parse_err("1\t+2"), ParseErrorKind::UnknownChar('\t'));
        assert_eq!(parse_err("ABS 1"), ParseErrorKind::MissingOpenParen);
        assert!(matches!(
            parse_err("ABS(1,2)"),
            ParseErrorKind::ArgCount {
                expected: 1,
                got: 2,
                ..
            }
        ));
        assert!(matches!(
            parse_err("POW(1)"),
            ParseErrorKind::ArgCount {
                expected: 2,
                got: 1,
                ..
            }
        ));
        // A lone `.` is never an operator.
        assert_eq!(parse_err("1 . 2"), ParseErrorKind::Misplaced(".".into()));
        // No unary plus, no `<>`, no `.5`.
        assert!(Expr::parse("+1").is_err());
        assert!(Expr::parse("1<>2").is_err());
        assert!(Expr::parse(".5").is_err());
        // No exponent / hex literals.
        assert!(Expr::parse("1e3").is_err());
        assert!(Expr::parse("0x10").is_err());
        // `IF` is only a keyword in the script dialect.
        assert!(Expr::parse("IF A THEN B END IF").is_err());
    }

    #[test]
    fn length_and_node_limits() {
        let long = format!("A.AV{}", "+1".repeat(130));
        assert!(gbk_len(&long) > MAX_SOURCE_LEN);
        assert_eq!(parse_err(&long), ParseErrorKind::TooLong);
        let many = format!("A.AV{}", "+1".repeat(40));
        assert_eq!(parse_err(&many), ParseErrorKind::TooManyNodes);
        let ok = format!("A.AV{}", "+1".repeat(20));
        assert!(Expr::parse(&ok).is_ok());
        // Multi-byte characters count twice towards the 256-byte limit.
        let wide = "泵".repeat(129);
        assert_eq!(parse_err(&wide), ParseErrorKind::TooLong);
    }

    #[test]
    fn script_dialect_accepts_if_blocks_and_free_whitespace() {
        let text = "IF S1.TA == 0 THEN\nS1.DS\nELSE\n14\nEND IF";
        let e = parse(text, Dialect::Script).unwrap();
        let src_ok = src(&[("S1.TA", Value::Int(0)), ("S1.DS", Value::Int(7))]);
        let ctx = EvalContext::default();
        assert_eq!(e.evaluate(&src_ok, &ctx).unwrap().value, Value::Int(7));
        let src_else = src(&[("S1.TA", Value::Int(1)), ("S1.DS", Value::Int(7))]);
        assert_eq!(e.evaluate(&src_else, &ctx).unwrap().value, Value::Int(14));
        // Nested + tabs, `ENDIF`, no ELSE.
        let e = parse(
            "if A.AV\tTHEN IF B.AV THEN 1 ELSE 2 ENDIF endif",
            Dialect::Script,
        )
        .unwrap();
        assert_eq!(e.items().len(), 2);
        assert_eq!(parse("~4", Dialect::Script).unwrap(), {
            Expr::Unary(UnOp::BitNot, Box::new(Expr::Literal(Value::Int(4))))
        });
        assert!(parse("IF A THEN", Dialect::Script).is_err());
        // Script dialect has no length / node limit.
        let long = format!("A.AV{}", "+1".repeat(200));
        assert!(parse(&long, Dialect::Script).is_ok());
    }

    /// Opt-in corpus check against local pictures:
    /// `SNET_EXPR_CORPUS=<dir>[;<dir>...] cargo test -p snet-protocol -- --ignored expression_corpus`.
    /// Skips (passes) when the variable is unset or the directories are absent.
    #[test]
    #[ignore = "needs local .pic files; set SNET_EXPR_CORPUS"]
    fn expression_corpus() {
        use crate::picture::{decode_picture_text, parse_picture, PictureObject};

        fn walk(obj: &PictureObject, out: &mut Vec<(String, Option<u32>)>) {
            for prop in &obj.props {
                for link in &prop.links {
                    // link = [count, "target"(possibly multi-line), rule, obj, "", type]
                    let Some(first) = link.get(1) else { continue };
                    let mut end = 1;
                    let mut target = first.clone();
                    if target.starts_with('"') && !(target.len() > 1 && target.ends_with('"')) {
                        while end + 1 < link.len() {
                            end += 1;
                            target.push('\n');
                            target.push_str(&link[end]);
                            if link[end].ends_with('"') {
                                break;
                            }
                        }
                    }
                    let target = target
                        .strip_prefix('"')
                        .and_then(|t| t.strip_suffix('"'))
                        .unwrap_or(&target)
                        .to_owned();
                    let kind = link.get(end + 4).and_then(|t| t.trim().parse().ok());
                    out.push((target, kind));
                }
            }
            for child in &obj.children {
                walk(child, out);
            }
        }

        let Ok(dirs) = std::env::var("SNET_EXPR_CORPUS") else {
            eprintln!("skipping expression corpus: SNET_EXPR_CORPUS not set");
            return;
        };
        let mut files = Vec::new();
        for dir in dirs.split(';').filter(|d| !d.is_empty()) {
            let mut stack = vec![std::path::PathBuf::from(dir)];
            while let Some(path) = stack.pop() {
                let Ok(read) = std::fs::read_dir(&path) else {
                    continue;
                };
                for entry in read.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pic")) {
                        files.push(p);
                    }
                }
            }
        }
        if files.is_empty() {
            eprintln!("skipping expression corpus: no .pic files");
            return;
        }
        let mut links = Vec::new();
        let mut unreadable = 0;
        for file in &files {
            let parsed = std::fs::read(file)
                .ok()
                .and_then(|bytes| decode_picture_text(&bytes).ok())
                .and_then(|text| parse_picture(&text).ok());
            match parsed {
                Some(pic) => pic.roots.iter().for_each(|root| walk(root, &mut links)),
                None => unreadable += 1,
            }
        }
        // kind: 0 single point, 2 simple expression, 1 script (everything else).
        let mut stats: std::collections::BTreeMap<&str, (usize, usize)> = Default::default();
        let mut failures = std::collections::BTreeMap::<String, String>::new();
        let mut max_nodes = 0;
        let mut script_also_simple = 0;
        let mut distinct = std::collections::HashSet::new();
        for (target, kind) in &links {
            let (label, dialect) = match kind {
                Some(0) => ("single point (type 0)", Dialect::Simple),
                Some(2) => ("simple expression (type 2)", Dialect::Simple),
                _ => ("script (type 1)", Dialect::Script),
            };
            if !distinct.insert((label, target.clone())) {
                continue;
            }
            let entry = stats.entry(label).or_default();
            entry.0 += 1;
            if dialect == Dialect::Script && parse(target, Dialect::Simple).is_ok() {
                script_also_simple += 1;
            }
            match parse(target, dialect) {
                Ok(expr) => {
                    entry.1 += 1;
                    max_nodes = max_nodes.max(expr.node_count());
                }
                Err(e) => {
                    failures.insert(format!("[{label}] {target}"), e.to_string());
                }
            }
        }
        eprintln!("pictures: {} (unreadable {unreadable})", files.len());
        for (label, (total, ok)) in &stats {
            eprintln!("{label}: {ok}/{total} distinct expressions parse");
        }
        eprintln!("script-type links that are also valid simple expressions: {script_also_simple}");
        eprintln!("max compiled nodes among parsed: {max_nodes}");
        for (target, why) in failures.iter().take(60) {
            eprintln!("FAIL {target:?}: {why}");
        }
        assert!(
            failures.is_empty(),
            "{} corpus expressions failed",
            failures.len()
        );
    }
}
