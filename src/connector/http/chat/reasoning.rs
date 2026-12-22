//! `reasoning_details`: the field, first used by OpenRouter, in which clients
//! keep signed thinking and send it back.

use serde_json::{json, Value};

use crate::domain::{Thought, ThoughtBody};

pub fn detail(thought: &Thought) -> Value {
    let mut detail = match &thought.body {
        ThoughtBody::Encrypted(data) => json!({ "type": "reasoning.encrypted", "data": data }),
        // Open WebUI drops details that have neither text nor data.
        ThoughtBody::Signed { text, signature } if text.is_empty() => json!({
            "type": "reasoning.text", "text": "", "signature": signature, "data": "signed",
        }),
        ThoughtBody::Signed { text, signature } => json!({
            "type": "reasoning.text", "text": text, "signature": signature,
        }),
    };
    detail["format"] = thought.format.as_str().into();
    // Clients merge details that share an index, so each gets its own.
    detail["index"] = (uuid::Uuid::new_v4().as_u128() as u32).into();
    detail
}

/// Details that no model could check are left out.
pub fn thoughts(details: &[Value]) -> Vec<Thought> {
    details.iter().filter_map(thought).collect()
}

fn thought(detail: &Value) -> Option<Thought> {
    let field = |key: &str| detail[key].as_str().map(str::to_owned);
    let body = match detail["type"].as_str()? {
        "reasoning.encrypted" => ThoughtBody::Encrypted(field("data")?),
        "reasoning.text" => ThoughtBody::Signed {
            text: field("text").unwrap_or_default(),
            signature: field("signature")?,
        },
        _ => return None,
    };
    Some(Thought {
        format: field("format")?,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thoughts_survive_the_round_trip() {
        let sent = [
            ThoughtBody::Signed {
                text: "Hm.".into(),
                signature: "s".into(),
            },
            ThoughtBody::Encrypted("d".into()),
        ]
        .map(|body| Thought {
            format: "f".into(),
            body,
        });
        let mut details: Vec<Value> = sent.iter().map(detail).collect();
        details.push(json!({ "type": "reasoning.text", "text": "unsigned", "format": "f" }));
        assert_eq!(thoughts(&details), sent);
    }
}
