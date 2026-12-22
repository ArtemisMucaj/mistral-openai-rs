use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::domain::Message;

/// How many responses can still be continued by id.
const CAPACITY: usize = 256;

/// A conversation, one shared block of messages per request or answer.
pub type Blocks = Vec<Arc<Vec<Message>>>;

/// Recent conversations, for `previous_response_id`. In memory only.
#[derive(Default)]
pub struct History {
    entries: Mutex<VecDeque<(String, Blocks)>>,
}

impl History {
    pub fn get(&self, id: &str) -> Option<Blocks> {
        self.lock()
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, blocks)| blocks.clone())
    }

    pub fn insert(&self, id: String, blocks: Blocks) {
        let mut entries = self.lock();
        if entries.len() == CAPACITY {
            entries.pop_front();
        }
        entries.push_back((id, blocks));
    }

    /// Every change is a single step, so poisoning is ignored.
    fn lock(&self) -> MutexGuard<'_, VecDeque<(String, Blocks)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgets_the_oldest() {
        let history = History::default();
        for id in 0..=CAPACITY {
            history.insert(id.to_string(), Vec::new());
        }
        assert!(history.get("0").is_none());
        assert!(history.get("1").is_some());
    }
}
