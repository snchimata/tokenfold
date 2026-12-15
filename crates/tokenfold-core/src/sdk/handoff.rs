use serde::Deserialize;
use serde_json::{Value, json};

use super::Code;
use crate::retrieval_store::handoff::{Error, Handoff, MAX_VALUE_BYTES};
use crate::transforms::redaction::contains_storage_secret;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Call {
    Save {
        value: Value,
        key: Option<String>,
        ttl: Option<u64>,
    },
    Load {
        key: String,
    },
    Keys,
    Delete {
        key: String,
    },
}

impl Call {
    pub(super) fn execute(self, store: Option<&super::ClientStore>) -> Result<Value, Code> {
        let (namespace, store) = store.ok_or(Code::NeedsStore)?;
        let handoff = Handoff::new(store, namespace)?;
        Ok(match self {
            Self::Save { value, key, ttl } => {
                let bytes = serde_json::to_vec(&value).map_err(|_| Code::NotJson)?;
                if bytes.len() > MAX_VALUE_BYTES {
                    return Err(Code::TooLarge);
                }
                check_value(&value, 0)?;
                let key = handoff.save(key, &bytes, ttl)?;
                // Strings are text, never parsed as JSON; use compact lossless JSON for values.
                let output = match value {
                    Value::String(text) => text,
                    _ => String::from_utf8(bytes).map_err(|_| Code::Internal)?,
                };
                json!({ "key": key, "output": output })
            }
            Self::Load { key } => {
                let bytes = handoff.load(&key)?;
                let value: Value = serde_json::from_slice(&bytes).map_err(|_| Code::Internal)?;
                // Older records may predate the current secret screen.
                check_value(&value, 0)?;
                json!({ "value": value })
            }
            Self::Keys => json!({ "keys": handoff.keys()? }),
            Self::Delete { key } => json!({ "deleted": handoff.delete(&key)? }),
        })
    }
}

fn check_value(value: &Value, depth: usize) -> Result<(), Code> {
    if depth > 64 {
        return Err(Code::NotJson);
    }
    match value {
        Value::String(text) if contains_storage_secret(text.as_bytes()) => {
            return Err(Code::SecretDetected);
        }
        Value::Number(number)
            if number
                .as_f64()
                .is_some_and(|n| n.fract() == 0.0 && n.abs() > 9_007_199_254_740_991.0) =>
        {
            return Err(Code::NotJson);
        }
        Value::Array(items) => {
            for value in items {
                check_value(value, depth + 1)?;
            }
        }
        Value::Object(entries) => {
            for (key, value) in entries {
                if contains_storage_secret(key.as_bytes()) {
                    return Err(Code::SecretDetected);
                }
                check_value(value, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl From<Error> for Code {
    fn from(error: Error) -> Self {
        match error {
            Error::BadOption => Self::BadOption,
            Error::Secret => Self::SecretDetected,
            Error::Full => Self::StoreFull,
            Error::Missing => Self::NotFound,
            Error::Expired => Self::Expired,
            Error::Unavailable => Self::StoreUnavailable,
        }
    }
}
