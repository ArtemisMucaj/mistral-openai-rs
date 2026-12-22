//! What the two APIs have in common on the wire.

use std::time::{SystemTime, UNIX_EPOCH};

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
    schema
        .filter(|schema| schema.get("type").is_some())
        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }))
}

/// Seconds since the Unix epoch.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
