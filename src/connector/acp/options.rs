//! Reads the session options (model, thinking level) the agent advertises.

use serde_json::Value;

/// Values offered for one option. Agents may nest them in named groups.
pub fn values<'a>(session: &'a Value, option_id: &str) -> Vec<&'a str> {
    let list = |value: &'a Value| value.as_array().map(Vec::as_slice).unwrap_or_default();
    list(&session["configOptions"])
        .iter()
        .filter(|option| option["id"] == option_id)
        .flat_map(|option| list(&option["options"]))
        .flat_map(|entry| match entry["options"].as_array() {
            Some(group) => group.as_slice(),
            None => std::slice::from_ref(entry),
        })
        .filter_map(|entry| entry["value"].as_str())
        .collect()
}

/// The closest thinking level the model offers for an OpenAI effort.
pub fn thinking_level<'a>(effort: &str, offered: &[&'a str]) -> Option<&'a str> {
    let preferences: &[&str] = match effort {
        "none" => &["off", "low"],
        "minimal" => &["low", "off"],
        "low" => &["low", "medium"],
        "medium" => &["medium", "high"],
        "high" => &["high", "max"],
        "xhigh" | "max" => &["max", "high"],
        _ => &[],
    };
    preferences
        .iter()
        .find_map(|wanted| offered.iter().find(|level| *level == wanted).copied())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_flat_and_grouped_options() {
        let session = json!({ "configOptions": [
            { "id": "mode", "options": [{ "value": "ask" }] },
            { "id": "model", "options": [
                { "value": "a" },
                { "group": "more", "options": [{ "value": "b" }] },
            ]},
        ]});
        assert_eq!(values(&session, "model"), ["a", "b"]);
        assert!(values(&session, "thinking").is_empty());
    }

    #[test]
    fn effort_falls_back_to_a_level_the_model_has() {
        assert_eq!(
            thinking_level("none", &["low", "medium", "high"]),
            Some("low")
        );
        assert_eq!(thinking_level("xhigh", &["off", "high"]), Some("high"));
        assert_eq!(thinking_level("other", &["low"]), None);
    }
}
