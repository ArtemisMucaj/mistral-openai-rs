//! What the two APIs have in common on the wire.

use serde_json::{json, Value};

use crate::domain::{Image, RelayError};

pub fn invalid(message: impl Into<String>) -> RelayError {
    RelayError::InvalidRequest(message.into())
}

pub fn image(url: &str) -> Result<Image, RelayError> {
    url.strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .map(|(mime_type, data)| Image {
            mime_type: mime_type.to_owned(),
            data: data.to_owned(),
        })
        .ok_or_else(|| invalid("images must be base64 data URLs"))
}

/// A function's parameters, or an empty object schema if it declares none.
pub fn parameters(schema: Option<Value>) -> Value {
    match schema {
        Some(Value::Object(mut schema)) if !schema.is_empty() => {
            // Agents insist on a type, but callers may leave it out.
            schema.entry("type").or_insert_with(|| "object".into());
            schema.into()
        }
        _ => json!({ "type": "object", "properties": {} }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_schemas_that_name_no_type() {
        let schema = json!({ "properties": { "city": {} }, "required": ["city"] });
        let kept = parameters(Some(schema));
        assert_eq!(kept["type"], "object");
        assert_eq!(kept["required"][0], "city");
        for none in [None, Some(Value::Null), Some(json!({}))] {
            assert_eq!(parameters(none)["type"], "object");
        }
    }
}
