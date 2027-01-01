//! Where this computer moved messages a moment ago.
//!
//! The delta of a folder names every message that left it, and only a look at the message says
//! where it is. After a move of 5,000 emails those are 5,000 requests, and the new mail behind
//! them in the delta would wait for minutes. For a move of this `GraphMail` the answer is known.
//!
//! A newer move by another device is not lost: the folder that got the message from this computer
//! is in the sync too, and its delta says that the message left it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The most messages to remember: about 10 MB. Any other one costs its look.
const MOST: usize = 20_000;

#[derive(Default)]
pub(super) struct OwnMoves(Mutex<HashMap<String, Arc<str>>>);

impl OwnMoves {
    /// Graph moved the message to the folder.
    pub fn note(&self, id: &str, folder: &str) {
        let mut moves = self.0.lock().unwrap();
        if moves.len() >= MOST && !moves.contains_key(id) {
            moves.clear();
        }
        moves.insert(id.into(), folder.into());
    }

    /// The message left a folder: where the move put it, one time.
    pub fn take(&self, id: &str) -> Option<Arc<str>> {
        self.0.lock().unwrap().remove(id)
    }
}
