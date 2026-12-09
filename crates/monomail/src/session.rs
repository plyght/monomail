//! What each window had open, saved as JSON in the support folder so a
//! relaunch, or a click on the Dock after the last window closed, comes back
//! to it: the place, the search, the open conversation and the frame. As in
//! Monodrive, only `run` turns saving on, so tests and the examples leave the
//! file alone, and a file from another version or one that doesn't read
//! means starting fresh.

use crate::window::Place;
use gpui::{App, Global, Task};
use monomail_core::model::{MailboxId, MessageId, Role};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

const VERSION: u32 = 1;
const SAVE_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    version: u32,
    pub windows: Vec<WindowState>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    pub place: Saved,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub query: String,
    /// The conversation in the reader, by the row it opened from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Frame>,
}

/// Where a window was, in points on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// A [`Place`] as saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Saved {
    Unified { role: Role },
    Starred,
    Snoozed,
    Mailbox { id: MailboxId },
    Drafts,
    Outbox,
}

impl From<&Place> for Saved {
    fn from(place: &Place) -> Self {
        match place {
            Place::Unified(role) => Saved::Unified { role: *role },
            Place::Starred => Saved::Starred,
            Place::Snoozed => Saved::Snoozed,
            Place::Mailbox(id) => Saved::Mailbox { id: *id },
            Place::Drafts => Saved::Drafts,
            Place::Outbox => Saved::Outbox,
        }
    }
}

impl From<&Saved> for Place {
    fn from(saved: &Saved) -> Self {
        match saved {
            Saved::Unified { role } => Place::Unified(*role),
            Saved::Starred => Place::Starred,
            Saved::Snoozed => Place::Snoozed,
            Saved::Mailbox { id } => Place::Mailbox(*id),
            Saved::Drafts => Place::Drafts,
            Saved::Outbox => Place::Outbox,
        }
    }
}

impl Session {
    pub fn of(windows: Vec<WindowState>) -> Self {
        Self {
            version: VERSION,
            windows,
        }
    }
}

/// `bytes` as a session; `None` if it's another version, broken, or empty.
pub fn decode(bytes: &[u8]) -> Option<Session> {
    let mut session: Session = serde_json::from_slice(bytes).ok()?;
    if session.version != VERSION {
        return None;
    }
    session.windows.retain(|w| {
        w.frame
            .is_none_or(|f| f.width.is_finite() && f.height.is_finite() && f.width > 0.)
    });
    (!session.windows.is_empty()).then_some(session)
}

pub fn load(path: &Path) -> Option<Session> {
    decode(&std::fs::read(path).ok()?)
}

pub fn save(path: &Path, session: &Session) {
    let Ok(json) = serde_json::to_vec_pretty(session) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = monomail_core::write_atomically(path, &json);
}

/// Where the session goes, and each open window's state as last said.
struct Store {
    path: PathBuf,
    windows: Vec<(u64, WindowState)>,
    /// The last window to close while no other was open. It's the session
    /// until another opens, so the Dock and a relaunch come back to it.
    last_closed: Option<WindowState>,
    pending: Task<()>,
}
impl Global for Store {}

impl Store {
    fn session(&self) -> Session {
        let mut windows: Vec<_> = self.windows.iter().map(|(_, s)| s.clone()).collect();
        if windows.is_empty() {
            windows.extend(self.last_closed.clone());
        }
        Session::of(windows)
    }
}

pub fn path() -> Option<PathBuf> {
    Some(monomail_core::support_dir()?.join("windows.json"))
}

/// Turns saving on.
pub fn init(path: PathBuf, cx: &mut App) {
    cx.set_global(Store {
        path,
        windows: Vec::new(),
        last_closed: None,
        pending: Task::ready(()),
    });
    // A save still waiting when the app quits would be lost.
    cx.on_app_quit(|cx| {
        let store = cx.global::<Store>();
        let (path, session) = (store.path.clone(), store.session());
        async move { save(&path, &session) }
    })
    .detach();
}

/// Keeps what window `key` shows, and saves shortly after, off the UI thread.
pub fn update(key: u64, state: WindowState, cx: &mut App) {
    let Some(store) = cx.try_global::<Store>() else {
        return;
    };
    if store
        .windows
        .iter()
        .any(|(window, kept)| *window == key && *kept == state)
    {
        return;
    }
    let store = cx.global_mut::<Store>();
    match store.windows.iter_mut().find(|(window, _)| *window == key) {
        Some((_, kept)) => *kept = state,
        None => store.windows.push((key, state)),
    }
    store.last_closed = None;
    schedule(cx);
}

/// Window `key` closed. If it was the last, its state stays, so reopening
/// comes back to it.
pub fn forget(key: u64, cx: &mut App) {
    if !cx.has_global::<Store>() {
        return;
    }
    let store = cx.global_mut::<Store>();
    let Some(at) = store.windows.iter().position(|(window, _)| *window == key) else {
        return;
    };
    let closed = store.windows.remove(at).1;
    if store.windows.is_empty() {
        store.last_closed = Some(closed);
    }
    schedule(cx);
}

/// The state of the last window to close, if no other is open.
pub fn last_closed(cx: &App) -> Option<WindowState> {
    let store = cx.try_global::<Store>()?;
    store
        .windows
        .is_empty()
        .then(|| store.last_closed.clone())
        .flatten()
}

/// Replacing the pending save drops it, so only the last change is written.
fn schedule(cx: &mut App) {
    let timer = cx.background_executor().timer(SAVE_DELAY);
    let store = cx.global::<Store>();
    let (path, session) = (store.path.clone(), store.session());
    let pending = cx.background_executor().spawn(async move {
        timer.await;
        save(&path, &session);
    });
    cx.global_mut::<Store>().pending = pending;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(place: Saved) -> WindowState {
        WindowState {
            place,
            query: String::new(),
            open: Some(7),
            frame: Some(Frame {
                x: 10.,
                y: 20.,
                width: 1200.,
                height: 800.,
            }),
        }
    }

    #[test]
    fn a_session_reads_back_as_saved() {
        let session = Session::of(vec![
            state(Saved::Unified { role: Role::Inbox }),
            state(Saved::Mailbox { id: 4 }),
        ]);
        let bytes = serde_json::to_vec(&session).unwrap();
        assert_eq!(decode(&bytes), Some(session));
    }

    #[test]
    fn a_file_that_is_old_or_broken_means_starting_fresh() {
        assert_eq!(decode(b"not json"), None);
        assert_eq!(decode(b"{}"), None);
        let older = br#"{"version":0,"windows":[{"place":{"kind":"starred"}}]}"#;
        assert_eq!(decode(older), None);
        let empty = br#"{"version":1,"windows":[]}"#;
        assert_eq!(decode(empty), None);
    }

    #[test]
    fn places_round_trip() {
        for place in [
            Place::Unified(Role::Sent),
            Place::Starred,
            Place::Snoozed,
            Place::Mailbox(3),
            Place::Drafts,
            Place::Outbox,
        ] {
            assert_eq!(Place::from(&Saved::from(&place)), place);
        }
    }

    #[test]
    fn saving_writes_only_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("support/windows.json");
        let session = Session::of(vec![state(Saved::Drafts)]);
        save(&path, &session);
        assert_eq!(load(&path), Some(session));
    }
}
