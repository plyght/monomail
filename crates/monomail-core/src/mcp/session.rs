//! What a session's tools share: the mail, and the undos its changes left.

use super::contract::{Code, ToolError};
use crate::actions::Undo;
use crate::service::Mail;
use std::collections::VecDeque;
use std::sync::Arc;

/// How many undos a session keeps; older ones are forgotten.
const UNDOS_KEPT: usize = 32;

pub(super) struct Session {
    pub(super) mail: Arc<Mail>,
    /// Newest last.
    undos: VecDeque<Kept>,
    next: u64,
}

struct Kept {
    id: String,
    /// What it undoes, as a toast says it: "Archived 2 messages".
    what: String,
    undo: Undo,
}

impl Session {
    pub(super) fn new(mail: Arc<Mail>) -> Self {
        Self {
            mail,
            undos: VecDeque::new(),
            next: 1,
        }
    }

    /// Keeps `undo` and returns the id that takes it back.
    pub(super) fn keep(&mut self, what: String, undo: Undo) -> String {
        let id = format!("u{}", self.next);
        self.next += 1;
        self.undos.push_back(Kept {
            id: id.clone(),
            what,
            undo,
        });
        while self.undos.len() > UNDOS_KEPT {
            self.undos.pop_front();
        }
        id
    }

    /// Takes the undo with `id`, or the newest, out of the session.
    pub(super) fn take(&mut self, id: Option<&str>) -> Result<(String, String, Undo), ToolError> {
        let at = match id {
            Some(id) => self.undos.iter().position(|kept| kept.id == id).ok_or_else(|| {
                ToolError::new(
                    Code::NotFound,
                    format!("There's no undo {id} in this session: it was used, or is one of more than {UNDOS_KEPT} ago."),
                )
            })?,
            None => self
                .undos
                .len()
                .checked_sub(1)
                .ok_or_else(|| ToolError::new(Code::NotFound, "Nothing in this session to undo."))?,
        };
        let kept = self
            .undos
            .remove(at)
            .ok_or_else(|| ToolError::new(Code::Internal, "lost the undo"))?;
        Ok((kept.id, kept.what, kept.undo))
    }

    /// Puts an undo back after it failed, so it can be tried again.
    pub(super) fn restore(&mut self, id: String, what: String, undo: Undo) {
        self.undos.push_back(Kept { id, what, undo });
    }
}
