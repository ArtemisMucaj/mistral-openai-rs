use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::transcript;
use super::{Agent, ToolResults, Turn};
use crate::domain::{Conversation, Message, Model, RelayError, Role};

struct Suspended {
    call_ids: HashSet<String>,
    since: Instant,
    turn: Box<dyn Turn>,
}

/// Matches each chat request to a turn: a paused one when the request brings
/// its tool results, a new one otherwise.
pub struct Relay {
    agent: Arc<dyn Agent>,
    tool_timeout: Duration,
    suspended: Mutex<Vec<Suspended>>,
}

impl Relay {
    /// `tool_timeout` is how long a paused turn waits for its tool results.
    pub fn new(agent: Arc<dyn Agent>, tool_timeout: Duration) -> Self {
        Self {
            agent,
            tool_timeout,
            suspended: Mutex::new(Vec::new()),
        }
    }

    pub async fn models(&self) -> Result<Vec<Model>, RelayError> {
        self.agent.models().await
    }

    /// Results for a turn that is gone (expired, or lost in a restart) are not
    /// an error: the history holds them, so a new turn can pick up from there.
    pub async fn open(&self, conversation: &Conversation) -> Result<Box<dyn Turn>, RelayError> {
        if let Some(turn) = self.resume(&conversation.messages)? {
            return Ok(turn);
        }
        self.agent.start(transcript::render(conversation)?).await
    }

    /// Keep a turn that is waiting for the results of `call_ids`.
    pub fn suspend(&self, turn: Box<dyn Turn>, call_ids: impl IntoIterator<Item = String>) {
        self.lock().push(Suspended {
            call_ids: call_ids.into_iter().collect(),
            since: Instant::now(),
            turn,
        });
    }

    /// Cancel turns whose results never came.
    pub fn expire(&self) {
        let timeout = self.tool_timeout;
        self.lock()
            .retain(|suspended| suspended.since.elapsed() < timeout);
    }

    fn resume(&self, messages: &[Message]) -> Result<Option<Box<dyn Turn>>, RelayError> {
        // Some clients put each result right after its call, so calls may sit
        // between the results.
        let results: ToolResults = messages
            .iter()
            .rev()
            .take_while(|message| message.role == Role::Tool || !message.tool_calls.is_empty())
            .filter_map(|message| Some((message.tool_call_id.clone()?, message.text.clone())))
            .collect();
        let mut suspended = self.lock();
        let Some(index) = suspended
            .iter()
            .position(|entry| entry.call_ids.iter().any(|id| results.contains_key(id)))
        else {
            return Ok(None);
        };
        if let Some(missing) = suspended[index]
            .call_ids
            .iter()
            .find(|id| !results.contains_key(*id))
        {
            return Err(RelayError::InvalidRequest(format!(
                "missing a tool message for tool_call_id '{missing}'"
            )));
        }
        let mut turn = suspended.swap_remove(index).turn;
        turn.submit(results);
        Ok(Some(turn))
    }

    /// The list stays consistent even if a holder panicked, so poisoning is
    /// ignored.
    fn lock(&self) -> MutexGuard<'_, Vec<Suspended>> {
        self.suspended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}
