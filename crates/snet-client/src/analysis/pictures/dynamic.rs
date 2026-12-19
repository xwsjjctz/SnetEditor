//! The evaluated live values of one picture (`GET /pictures/{name}/state`), in the form the
//! renderer reads them. A value the backend could not compute is kept with its reason, so the
//! picture can show it unobtrusively (a dim placeholder and a tooltip) instead of failing.

use crate::model::{PictureState, PictureValue};
use std::collections::BTreeMap;

/// One evaluated link or widget.
#[derive(Debug, Clone, PartialEq)]
pub enum Dyn {
    Num(f64),
    Text(String),
    /// No value: `unsupported` means the backend cannot compute the link at all, otherwise the
    /// link is computable but an input has no live value yet.
    Missing {
        reason: String,
        unsupported: bool,
    },
}

/// All evaluated values of one picture, keyed like the model's links (`<id>/<class>:<prop>`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DynState {
    pub values: BTreeMap<String, Dyn>,
    /// Tags whose live value is stale (the picture still shows them).
    pub stale: Vec<String>,
}

impl DynState {
    /// Convert the client's answer. Null (a value that is not a finite number) is a missing value.
    pub fn from_state(state: &PictureState) -> Self {
        Self {
            values: state
                .values
                .iter()
                .map(|(key, value)| (key.clone(), convert(value)))
                .collect(),
            stale: state.stale_tags.clone(),
        }
    }

    /// The numeric value of a key, if it has one.
    pub fn num(&self, key: &str) -> Option<f64> {
        match self.values.get(key) {
            Some(Dyn::Num(value)) => Some(*value),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Dyn> {
        self.values.get(key)
    }

    /// Number of keys with a value and of keys without one (unavailable, unsupported).
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut ok = 0;
        let mut unavailable = 0;
        let mut unsupported = 0;
        for value in self.values.values() {
            match value {
                Dyn::Num(_) | Dyn::Text(_) => ok += 1,
                Dyn::Missing {
                    unsupported: true, ..
                } => unsupported += 1,
                Dyn::Missing { .. } => unavailable += 1,
            }
        }
        (ok, unavailable, unsupported)
    }
}

fn convert(value: &PictureValue) -> Dyn {
    match value {
        PictureValue::Number(value) => Dyn::Num(*value),
        PictureValue::Text(text) => Dyn::Text(text.clone()),
        PictureValue::Unsupported { unsupported } => Dyn::Missing {
            reason: unsupported.clone(),
            unsupported: true,
        },
        PictureValue::Unavailable { unavailable } => Dyn::Missing {
            reason: unavailable.clone(),
            unsupported: false,
        },
        PictureValue::Other(_) => Dyn::Missing {
            reason: "没有有限的数值".to_owned(),
            unsupported: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_backend_value_kind_maps_to_one_dyn() {
        let mut values = BTreeMap::new();
        values.insert("a".to_owned(), PictureValue::Number(2.5));
        values.insert("b".to_owned(), PictureValue::Text("开".to_owned()));
        values.insert(
            "c".to_owned(),
            PictureValue::Unsupported {
                unsupported: "脚本".to_owned(),
            },
        );
        values.insert(
            "d".to_owned(),
            PictureValue::Unavailable {
                unavailable: "无实时值".to_owned(),
            },
        );
        values.insert("e".to_owned(), PictureValue::Other(serde_json::Value::Null));
        let state = PictureState {
            picture: "P".to_owned(),
            etag: "\"x\"".to_owned(),
            values,
            stale_tags: vec!["TI0001.AV".to_owned()],
            notes: Vec::new(),
        };
        let dynamic = DynState::from_state(&state);
        assert_eq!(dynamic.num("a"), Some(2.5));
        assert_eq!(dynamic.get("b"), Some(&Dyn::Text("开".to_owned())));
        assert_eq!(
            dynamic.get("c"),
            Some(&Dyn::Missing {
                reason: "脚本".to_owned(),
                unsupported: true
            })
        );
        assert!(matches!(
            dynamic.get("d"),
            Some(Dyn::Missing {
                unsupported: false,
                ..
            })
        ));
        assert!(matches!(dynamic.get("e"), Some(Dyn::Missing { .. })));
        assert_eq!(dynamic.num("b"), None, "text is not a number");
        assert_eq!(dynamic.counts(), (2, 2, 1));
        assert_eq!(dynamic.stale, vec!["TI0001.AV".to_owned()]);
    }
}
