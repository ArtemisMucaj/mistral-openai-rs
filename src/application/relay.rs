use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::{Agent, ToolResults, Turn};
use crate::domain::{Conversation, Event, Message, Model, RelayError, Role, ToolCall};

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
    /// So can one for results with images, which a paused turn cannot take.
    pub async fn open(
        self: &Arc<Self>,
        conversation: &Conversation,
    ) -> Result<OpenTurn, RelayError> {
        let turn = match self.resume(&conversation.messages)? {
            Some(turn) => turn,
            None => self.agent.start(conversation).await?,
        };
        Ok(OpenTurn {
            relay: Arc::clone(self),
            turn: Some(turn),
        })
    }

    fn suspend(&self, turn: Box<dyn Turn>, calls: &[ToolCall]) {
        self.lock().push(Suspended {
            call_ids: calls.iter().map(|call| call.id.clone()).collect(),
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
        let answers = messages
            .iter()
            .rev()
            .take_while(|message| message.role == Role::Tool || !message.tool_calls.is_empty());
        let with_images: HashSet<&String> = answers
            .clone()
            .filter(|message| !message.images.is_empty())
            .filter_map(|message| message.tool_call_id.as_ref())
            .collect();
        let results: ToolResults = answers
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
        let Suspended {
            call_ids, mut turn, ..
        } = suspended.swap_remove(index);
        let has_images = call_ids.iter().any(|id| with_images.contains(id));
        if has_images || !turn.is_alive() {
            return Ok(None);
        }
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

/// The part of a turn that answers one request. Dropping it before its end
/// cancels the turn.
pub struct OpenTurn {
    relay: Arc<Relay>,
    /// Gone once the answer is complete.
    turn: Option<Box<dyn Turn>>,
}

impl OpenTurn {
    /// The next event, or `None` once the answer is complete or has failed.
    ///
    /// A turn that waits for tool results is back with the relay before its
    /// calls are returned, because the client may answer them at once.
    pub async fn next(&mut self) -> Result<Option<Event>, RelayError> {
        let Some(turn) = &mut self.turn else {
            return Ok(None);
        };
        let event = turn.next().await;
        match &event {
            Ok(Event::ToolCalls { calls, .. }) => {
                if let Some(turn) = self.turn.take().filter(|turn| turn.awaits_results()) {
                    self.relay.suspend(turn, calls);
                }
            }
            Ok(Event::Finished { .. }) | Err(_) => self.turn = None,
            Ok(_) => {}
        }
        event.map(Some)
    }

    pub fn is_over(&self) -> bool {
        self.turn.is_none()
    }
}
