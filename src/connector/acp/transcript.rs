//! Renders a conversation as one prompt, because an agent session accepts only
//! user messages.

use std::fmt::Write;

use crate::domain::{
    AnswerFormat, Conversation, Image, Message, RelayError, Role, Tool, ToolChoice,
};

/// A conversation rendered as one message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prompt {
    pub text: String,
    pub images: Vec<Image>,
    pub tools: Vec<Tool>,
}

pub fn render(conversation: &Conversation) -> Result<Prompt, RelayError> {
    let (system, history): (Vec<&Message>, Vec<&Message>) = conversation
        .messages
        .iter()
        .partition(|message| message.role == Role::System);
    if history.is_empty() && system.is_empty() {
        return Err(RelayError::InvalidRequest("messages is empty".into()));
    }

    let mut sections = Vec::new();
    let instructions = instructions(conversation, &system);
    if !instructions.is_empty() {
        sections.push(format!(
            "<instructions>\n{}\n</instructions>",
            instructions.join("\n\n")
        ));
    }

    match history.split_last() {
        Some((last, earlier)) if last.role == Role::User => {
            if !earlier.is_empty() {
                sections.push(transcript(earlier));
            }
            sections.push(with_image_notes(last));
        }
        Some(_) => {
            sections.push(transcript(&history));
            sections.push("Continue the conversation as the assistant.".into());
        }
        None => {}
    }

    Ok(Prompt {
        text: sections.join("\n\n"),
        images: history
            .iter()
            .flat_map(|message| message.images.iter().cloned())
            .collect(),
        tools: offered_tools(conversation)?,
    })
}

fn offered_tools(conversation: &Conversation) -> Result<Vec<Tool>, RelayError> {
    match &conversation.tool_choice {
        ToolChoice::None => Ok(Vec::new()),
        ToolChoice::Auto | ToolChoice::Required => Ok(conversation.tools.clone()),
        ToolChoice::Named(name) => conversation
            .tools
            .iter()
            .find(|tool| &tool.name == name)
            .map(|tool| vec![tool.clone()])
            .ok_or_else(|| {
                RelayError::InvalidRequest(format!("tool_choice names unknown tool '{name}'"))
            }),
    }
}

fn instructions(conversation: &Conversation, system: &[&Message]) -> Vec<String> {
    let mut parts: Vec<String> = system.iter().map(|message| message.text.clone()).collect();
    if matches!(
        conversation.tool_choice,
        ToolChoice::Required | ToolChoice::Named(_)
    ) {
        parts.push("You must call at least one of the caller's functions.".into());
    }
    match &conversation.format {
        AnswerFormat::Text => {}
        AnswerFormat::Json => {
            parts.push("Answer with one JSON object only: no prose, no code fence.".into());
        }
        AnswerFormat::Schema(schema) => parts.push(format!(
            "Answer with one JSON document only: no prose, no code fence. \
             It must match this JSON Schema:\n{schema}"
        )),
    }
    parts
}

fn transcript(messages: &[&Message]) -> String {
    let mut text = String::from("<conversation>\n");
    for message in messages {
        let content = with_image_notes(message);
        // Writing to a `String` cannot fail.
        let _ = match message.role {
            Role::Tool => writeln!(
                text,
                "<tool_result id=\"{}\">\n{content}\n</tool_result>",
                message.tool_call_id.as_deref().unwrap_or_default()
            ),
            Role::Assistant => writeln!(text, "<assistant>\n{content}\n</assistant>"),
            Role::User | Role::System => writeln!(text, "<user>\n{content}\n</user>"),
        };
        for call in &message.tool_calls {
            let _ = writeln!(
                text,
                "<tool_call id=\"{}\" name=\"{}\">\n{}\n</tool_call>",
                call.id, call.name, call.arguments
            );
        }
    }
    text.push_str("</conversation>");
    text
}

/// Images travel after the text, so the text says where each one belongs.
fn with_image_notes(message: &Message) -> String {
    match message.images.len() {
        0 => message.text.clone(),
        count => format!("{}\n[{count} image(s) attached here]", message.text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ToolCall;
    use serde_json::json;

    fn conversation(messages: Vec<Message>) -> Conversation {
        Conversation {
            messages,
            ..Conversation::default()
        }
    }

    #[test]
    fn a_lone_user_message_is_sent_as_is() {
        let prompt = render(&conversation(vec![Message::new(Role::User, "Hi")])).unwrap();
        assert_eq!(prompt.text, "Hi");
    }

    #[test]
    fn history_keeps_roles_calls_and_results() {
        let mut call = Message::new(Role::Assistant, "");
        call.tool_calls.push(ToolCall {
            id: "c1".into(),
            name: "add".into(),
            arguments: r#"{"a":1}"#.into(),
        });
        let mut result = Message::new(Role::Tool, "2");
        result.tool_call_id = Some("c1".into());
        let prompt = render(&conversation(vec![
            Message::new(Role::System, "Be terse."),
            Message::new(Role::User, "Add"),
            call,
            result,
        ]))
        .unwrap();
        assert!(prompt
            .text
            .starts_with("<instructions>\nBe terse.\n</instructions>"));
        assert!(prompt
            .text
            .contains("<tool_call id=\"c1\" name=\"add\">\n{\"a\":1}"));
        assert!(prompt.text.contains("<tool_result id=\"c1\">\n2"));
    }

    #[test]
    fn tool_choice_limits_the_offer() {
        let tool = |name: &str| Tool {
            name: name.into(),
            description: String::new(),
            parameters: json!({}),
        };
        let mut request = conversation(vec![Message::new(Role::User, "Hi")]);
        request.tools = vec![tool("a"), tool("b")];
        request.tool_choice = ToolChoice::Named("b".into());
        assert_eq!(render(&request).unwrap().tools, vec![tool("b")]);
        request.tool_choice = ToolChoice::None;
        assert!(render(&request).unwrap().tools.is_empty());
        request.tool_choice = ToolChoice::Named("c".into());
        assert!(render(&request).is_err());
    }
}
