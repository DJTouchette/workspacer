//! Typed bus parameters.
//!
//! A typed handler names its parameters as a `#[derive(Deserialize)]` struct
//! instead of indexing `params["…"]`. The structs keep the bus's historical
//! leniency, so converting a handler never changes what a caller sees:
//!
//! - parameters that are not an object (`null`, an array, a string) read as
//!   an empty object, the way `params["x"]` reads `Null` on them;
//! - a field marked [`lenient`] reads a value of the wrong type as absent,
//!   exactly like `params["x"].as_str()` / `.as_bool()` / `.as_u64()`;
//! - unknown fields are ignored.
//!
//! Validation with a caller-visible message stays in the handler (or in the
//! service's own validator), so the error text is unchanged.
use anyhow::Result;
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;

/// Parse a bus call's parameters into `P`. Non-object parameters read as `{}`.
pub fn parse<P: DeserializeOwned>(params: Value) -> Result<P> {
    let params = if params.is_object() {
        params
    } else {
        Value::Object(Default::default())
    };
    Ok(serde_json::from_value(params)?)
}

/// `deserialize_with` for an `Option<T>` field: a value of another type (or
/// `null`) is `None`, as `params["x"].as_T()` would read it. Pair it with
/// `#[serde(default)]` so a missing field is `None` too.
pub fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// `deserialize_with` for an `Option<Value>` field that tells a missing field
/// (`None`, with `#[serde(default)]`) from an explicit `null`
/// (`Some(Value::Null)`), as `params.get("x")` does.
pub fn present<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Deserialize, Default, Debug, PartialEq)]
    #[serde(default, rename_all = "camelCase")]
    struct Probe {
        #[serde(deserialize_with = "lenient")]
        session_id: Option<String>,
        #[serde(deserialize_with = "lenient")]
        enabled: Option<bool>,
        #[serde(deserialize_with = "lenient")]
        limit: Option<u64>,
        #[serde(deserialize_with = "lenient")]
        since: Option<i64>,
        raw: Value,
    }

    #[test]
    fn lenient_fields_read_like_value_accessors() {
        for params in [
            json!(null),
            json!([]),
            json!("x"),
            json!({}),
            json!({"sessionId":null,"enabled":null,"limit":null,"since":null}),
            json!({"sessionId":1,"enabled":"yes","limit":-1,"since":1.5}),
        ] {
            let probe: Probe = parse(params.clone()).unwrap();
            assert_eq!(
                (
                    probe.session_id.as_deref(),
                    probe.enabled,
                    probe.limit,
                    probe.since
                ),
                (
                    params["sessionId"].as_str(),
                    params["enabled"].as_bool(),
                    params["limit"].as_u64(),
                    params["since"].as_i64()
                ),
                "{params}"
            );
        }
        let probe: Probe =
            parse(json!({"sessionId":"s","enabled":true,"limit":3,"since":-2,"raw":[1],"extra":0}))
                .unwrap();
        assert_eq!(
            probe,
            Probe {
                session_id: Some("s".into()),
                enabled: Some(true),
                limit: Some(3),
                since: Some(-2),
                raw: json!([1]),
            }
        );
    }

    #[test]
    fn present_tells_a_missing_field_from_null() {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Budget {
            #[serde(deserialize_with = "present")]
            budget: Option<Value>,
        }
        for (params, expected) in [
            (json!({}), None),
            (json!(null), None),
            (json!({"budget":null}), Some(Value::Null)),
            (json!({"budget":"x"}), Some(json!("x"))),
        ] {
            let budget: Budget = parse(params.clone()).unwrap();
            assert_eq!(budget.budget, expected, "{params}");
            assert_eq!(budget.budget.as_ref(), params.get("budget"), "{params}");
        }
    }
}
