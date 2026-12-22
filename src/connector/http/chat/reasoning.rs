//! `reasoning_details`: the field, first used by OpenRouter, in which clients
//! keep signed thinking and send it back.

use serde_json::{json, Value};

use crate::domain::Thought;

const FORMAT: &str = "anthropic-claude-v1";

pub fn detail(thought: &Thought) -> Value {
    // Clients merge details that share an index, so each gets its own.
    let index = uuid::Uuid::new_v4().as_u128() as u32;
    match thought {
        Thought::Encrypted(data) => json!({
            "type": "reasoning.encrypted", "data": data, "format": FORMAT, "index": index,
        }),
        Thought::Signed { text, signature } => {
            let mut detail = json!({
                "type": "reasoning.text",
                "text": text,
                "signature": signature,
                "format": FORMAT,
                "index": index,
            });
            if text.is_empty() {
                // Open WebUI drops details that have neither text nor data.
                detail["data"] = "signed".into();
            }
            detail
        }
    }
}

/// Details in another model's format are left out.
pub fn thoughts(details: &[Value]) -> Vec<Thought> {
    let text = |detail: &Value, key: &str| detail[key].as_str().unwrap_or_default().to_owned();
    details
        .iter()
        .filter(|detail| detail["format"] == FORMAT)
        .filter_map(|detail| match detail["type"].as_str() {
            Some("reasoning.encrypted") => Some(Thought::Encrypted(text(detail, "data"))),
            Some("reasoning.text") if detail["signature"].is_string() => Some(Thought::Signed {
                text: text(detail, "text"),
                signature: text(detail, "signature"),
            }),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thoughts_survive_the_round_trip() {
        let sent = [
            Thought::Signed {
                text: "Hm.".into(),
                signature: "s".into(),
            },
            Thought::Encrypted("d".into()),
        ];
        let mut details: Vec<Value> = sent.iter().map(detail).collect();
        details.push(json!({ "type": "reasoning.text", "text": "x", "format": "other" }));
        assert_eq!(thoughts(&details), sent);
    }
}
