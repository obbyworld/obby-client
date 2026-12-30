//! Reading what a host hands over as JSON.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use serde::de::DeserializeOwned;
use serde_json::Value;

/// Why we cannot read what a host gave us.
///
/// It names the field and leaves out its value, which can be a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputError(String);

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl core::error::Error for InputError {}

/// Read a [`Config`](crate::Config), a [`Command`](crate::Command) or anything else a host gives us,
/// from JSON. Every binding reads with this.
///
/// ```
/// use obby_client::{Command, from_json};
/// let why = from_json::<Command>(r##"{"type":"join","channel":"#obby","key":7}"##).unwrap_err();
/// assert_eq!(why.to_string(), "the field `key` holds a value we cannot read");
/// ```
pub fn from_json<T: DeserializeOwned>(json: &str) -> Result<T, InputError> {
    serde_json::from_str(json).map_err(|_| {
        InputError(match serde_json::from_str(json) {
            Ok(value) => explain::<T>(&value),
            Err(_) => "this is not JSON".to_string(),
        })
    })
}

fn explain<T: DeserializeOwned>(value: &Value) -> String {
    let why = |value: &Value| T::deserialize(value).err().map(|error| error.to_string());
    let error = why(value).unwrap_or_default();
    // the parser quotes values, but these two name a field
    if let Some(field) = error.strip_prefix("missing ") {
        return format!("the {field} is missing");
    }
    if let Some(name) = error.strip_prefix("unknown field `") {
        let name = name.split('`').next().unwrap_or_default();
        return format!("there is no field `{name}`");
    }
    match place(value, &why) {
        Some(place) => format!("the field `{place}` holds a value we cannot read"),
        None => "this has another shape than we expect".to_string(),
    }
}

/// The path to the value that does not read, found by leaving out one part after another.
///
/// A tagged enum loses the place of an error, because its reader collects all fields first.
fn place(value: &Value, why: &dyn Fn(&Value) -> Option<String>) -> Option<String> {
    let error = why(value);
    let (key, inner) = match value {
        Value::Object(fields) => {
            let mut needed = None;
            let mut found = None;
            for key in fields.keys() {
                let mut rest = fields.clone();
                rest.remove(key);
                let without = why(&Value::Object(rest));
                if without == error {
                    continue;
                }
                // what a command cannot do without changes the error too, so any other field, and
                // then any other than the tag, is the better answer
                if without.is_none_or(|error| error != format!("missing field `{key}`")) {
                    found = Some(key);
                } else if needed.is_none() || key != "type" {
                    needed = Some(key);
                }
            }
            let key = found.or(needed)?;
            let around = |inner: &Value| {
                let mut all = fields.clone();
                all.insert(key.clone(), inner.clone());
                why(&Value::Object(all))
            };
            (key.clone(), place(fields.get(key)?, &around))
        }
        Value::Array(items) => {
            let around = |inner: &Value| why(&Value::Array(alloc::vec![inner.clone()]));
            // even an empty list does not read, so the place takes no list at all
            if why(&Value::Array(Vec::new())).is_some() {
                return None;
            }
            let index = items.iter().position(|item| around(item).is_some())?;
            (index.to_string(), place(items.get(index)?, &around))
        }
        _ => return None,
    };
    Some(match inner {
        Some(inner) => format!("{key}.{inner}"),
        None => key,
    })
}
