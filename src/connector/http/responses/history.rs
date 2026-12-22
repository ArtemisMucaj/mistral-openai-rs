use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::domain::Message;

/// How many responses can still be continued by id.
const CAPACITY: usize = 256;
/// How much text and image data they may hold together. What two of them share
/// counts twice, so the real use is lower.
const MAX_BYTES: usize = 128 * 1024 * 1024;

/// A conversation, one shared block of messages per request or answer.
pub type Blocks = Vec<Arc<Vec<Message>>>;

struct Entry {
    id: String,
    blocks: Blocks,
    bytes: usize,
}

#[derive(Default)]
struct Entries {
    list: VecDeque<Entry>,
    bytes: usize,
}

/// Recent conversations, for `previous_response_id`. In memory only.
#[derive(Default)]
pub struct History {
    entries: Mutex<Entries>,
}

impl History {
    pub fn get(&self, id: &str) -> Option<Blocks> {
        self.lock()
            .list
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.blocks.clone())
    }

    /// The newest conversation is kept however large it is.
    pub fn insert(&self, id: String, blocks: Blocks) {
        let bytes = blocks.iter().flat_map(|block| block.iter()).map(size).sum();
        let mut entries = self.lock();
        while entries.list.len() >= CAPACITY || entries.bytes + bytes > MAX_BYTES {
            let Some(oldest) = entries.list.pop_front() else {
                break;
            };
            entries.bytes -= oldest.bytes;
        }
        entries.bytes += bytes;
        entries.list.push_back(Entry { id, blocks, bytes });
    }

    /// Nothing here panics halfway through a change, so poisoning is ignored.
    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn size(message: &Message) -> usize {
    let images = message.images.iter().map(|image| image.data.len());
    let calls = message.tool_calls.iter().map(|call| call.arguments.len());
    message.text.len() + images.chain(calls).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Role;

    #[test]
    fn forgets_the_oldest() {
        let history = History::default();
        for id in 0..=CAPACITY {
            history.insert(id.to_string(), Vec::new());
        }
        assert!(history.get("0").is_none());
        assert!(history.get("1").is_some());
    }

    #[test]
    fn forgets_when_the_messages_get_too_large() {
        let history = History::default();
        let half = "x".repeat(MAX_BYTES / 2);
        for id in ["a", "b", "c"] {
            let message = Message::new(Role::User, half.clone());
            history.insert(id.into(), vec![Arc::new(vec![message])]);
        }
        assert!(history.get("a").is_none());
        assert!(history.get("c").is_some());
    }
}
