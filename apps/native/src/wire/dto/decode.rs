//! Serde helpers for decoding hub replies into typed structs with the same
//! leniency as indexing a `serde_json::Value`: a reply that is not an object
//! reads as every field absent, and a field of the wrong type reads as absent
//! (exactly `value["x"].as_str()`), never as a failed reply.
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// `value` decoded as `T`; anything but an object (or an object `T` cannot
/// read) is `T::default()`, as `value["field"]` reads every field of a
/// non-object as absent.
pub fn object<T: DeserializeOwned + Default>(value: &Value) -> T {
    if value.is_object() {
        T::deserialize(value).unwrap_or_default()
    } else {
        T::default()
    }
}

/// A field that reads as absent when the hub sent another type (use with
/// `#[serde(default, deserialize_with = "lenient")]` on an `Option`).
pub fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(T::deserialize(value).ok())
}

/// A nested document kept as the hub sent it, telling an explicit `null`
/// (`Some(Value::Null)`, a clear) from an absent field (`None`, with
/// `#[serde(default)]`).
pub fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// A flag that is set only when the hub sent exactly `true` (`value["x"] == true`).
pub fn exactly_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(Value::deserialize(deserializer)? == Value::Bool(true))
}

/// The non-empty text of an optional id, as `as_str().filter(|s| !s.is_empty())`.
pub fn non_empty<T: AsRef<str>>(id: Option<T>) -> Option<T> {
    id.filter(|id| !id.as_ref().is_empty())
}

/// The `{ok, error}` most hub writes answer: refused only when `ok` is
/// exactly `false`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Ack {
    #[serde(default, deserialize_with = "lenient")]
    ok: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    error: Option<String>,
}

impl Ack {
    pub fn parse(reply: &Value) -> Self {
        object(reply)
    }

    /// The hub said no (`ok: false`).
    pub fn refused(&self) -> bool {
        self.ok == Some(false)
    }

    /// Why, when it said.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// `Err(why)` when refused, `fallback` when it gave no reason.
    pub fn check(&self, fallback: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.refused(), "{}", self.error().unwrap_or(fallback));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Debug, Default, Deserialize, PartialEq)]
    struct Probe {
        #[serde(default, deserialize_with = "lenient")]
        text: Option<String>,
        #[serde(default, deserialize_with = "present")]
        doc: Option<Value>,
        #[serde(default, deserialize_with = "exactly_true")]
        flag: bool,
    }

    #[test]
    fn decoding_reads_like_indexing_a_value() {
        assert_eq!(object::<Probe>(&json!(null)), Probe::default());
        assert_eq!(object::<Probe>(&json!(["x"])), Probe::default());
        assert_eq!(
            object::<Probe>(&json!({"text": 3, "flag": "true"})),
            Probe::default()
        );
        assert_eq!(
            object::<Probe>(&json!({"text": "a", "doc": null, "flag": true, "other": 1})),
            Probe {
                text: Some("a".into()),
                doc: Some(Value::Null),
                flag: true
            }
        );
    }
}
