//! What one call of a tool of Writer's changes in the vault, told to the chat that made it
//! (`vault_writes`). Tauri-free.
//!
//! The call is bound to the turn it starts in. A tool runs on a thread of its own, which a Stop does
//! not end, and a skill is written when the user approves it, maybe long after the call answered: a
//! change made once that turn is over is not the next turn's.

use super::changes::{ChangeStore, Looked};
use super::events::TurnChangesSummary;
use crate::vault_writes::{Change, Ledger};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;

/// The chat's turn a call was made in, and where its changes go.
pub struct CallChanges {
    store: Arc<ChangeStore>,
    chat_id: String,
    root: PathBuf,
    turn: u64,
    /// Gets the record of what was changed after the turn was over.
    finished_late: Box<dyn Fn(TurnChangesSummary)>,
    /// What the change that is being made found.
    told: Cell<Option<Looked>>,
    late: RefCell<Vec<Looked>>,
}

impl CallChanges {
    /// For a call of the chat `chat_id` in the vault at `root`, made in the turn `turn`
    /// ([`ChangeStore::turn_of`], asked when the call starts).
    pub fn new(
        store: Arc<ChangeStore>,
        chat_id: &str,
        root: PathBuf,
        turn: u64,
        finished_late: impl Fn(TurnChangesSummary) + 'static,
    ) -> CallChanges {
        CallChanges {
            store,
            chat_id: chat_id.to_string(),
            root,
            turn,
            finished_late: Box::new(finished_late),
            told: Cell::new(None),
            late: RefCell::default(),
        }
    }
}

impl Ledger for CallChanges {
    fn about_to(&self, change: &Change) {
        self.told.set(Some(self.store.look(&self.root, change)));
    }

    fn done(&self, made: bool) {
        if let Some(looked) = self.told.take().filter(|_| made) {
            let late = self
                .store
                .keep(&self.chat_id, self.turn, &self.root, looked);
            self.late.borrow_mut().extend(late);
        }
    }

    fn ended(&self) {
        let late = self.late.take();
        if late.is_empty() {
            return;
        }
        if let Some(summary) = self.store.finish_late(&self.chat_id, &self.root, late) {
            (self.finished_late)(summary);
        }
    }
}
