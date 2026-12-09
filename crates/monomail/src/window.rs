//! The mail window: the sidebar of mailboxes, the list, the reader, and the
//! composer and Settings over them. What it shows it reads through
//! [`Mail`]; what it does it asks of it, off the UI thread.

use crate::commands::*;
use crate::composer::{Composer, ComposerEvent};
use crate::preferences::{self, Preferences};
use crate::reader::Open;
use crate::settings::{Settings, SettingsEvent};
use crate::text_field::{self, TextField};
use crate::{Shared, theme, traffic_lights};
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, MouseButton, Task, UniformListScrollHandle,
    Window, WindowAppearance, div, prelude::*, px,
};
use monomail_core::accounts::Account;
use monomail_core::actions::{Action, Undo};
use monomail_core::compose::Draft;
use monomail_core::model::{AccountId, Mailbox, MailboxId, MessageId, Role, Summary, ThreadId};
use monomail_core::search;
use monomail_core::service::Mail;
use monomail_core::store::{List, Outgoing, View};
use monomail_core::sync::{Event, Status};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Where the list is looking.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// Every account's mailbox of this role.
    Unified(Role),
    Starred,
    Snoozed,
    Mailbox(MailboxId),
    /// Messages being written, kept on this computer.
    Drafts,
    /// Messages waiting to go, or that couldn't.
    Outbox,
}

impl Place {
    pub fn view(&self) -> Option<View> {
        Some(match self {
            Place::Unified(role) => View::Role { role: *role },
            Place::Starred => View::Starred,
            Place::Snoozed => View::Snoozed,
            Place::Mailbox(id) => View::Mailbox { id: *id },
            Place::Drafts | Place::Outbox => return None,
        })
    }
}

pub enum Rows {
    Mail(Vec<Summary>),
    Drafts(Vec<Draft>),
    Outbox(Vec<Outgoing>),
}

impl Rows {
    pub fn len(&self) -> usize {
        match self {
            Rows::Mail(rows) => rows.len(),
            Rows::Drafts(rows) => rows.len(),
            Rows::Outbox(rows) => rows.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub struct Toast {
    pub text: String,
    pub undo: Option<Undo>,
    /// A message on its way, which Undo takes back.
    pub outbox: Option<i64>,
    pub error: bool,
    pub serial: u64,
}

/// How long a toast stays.
const TOAST_FOR: Duration = Duration::from_secs(8);
/// How many rows a list loads at a time.
const PAGE: usize = 200;
/// The narrowest the reader gets before the list gives way.
const READER_MIN: f32 = 440.;

pub struct MailWindow {
    pub(crate) focus: FocusHandle,
    pub(crate) mail: Arc<Mail>,
    pub(crate) accounts: Vec<Account>,
    pub(crate) mailboxes: Vec<Mailbox>,
    pub(crate) statuses: HashMap<AccountId, Status>,
    pub(crate) place: Place,
    pub(crate) search: Entity<TextField>,
    pub(crate) query: String,
    pub(crate) rows: Rows,
    pub(crate) limit: usize,
    /// The rows chosen, by their message id; the reader shows the last.
    pub(crate) selected: Vec<MessageId>,
    /// The row the keys move from.
    pub(crate) cursor: Option<usize>,
    pub(crate) list_scroll: UniformListScrollHandle,
    pub(crate) open: Option<Open>,
    /// Where a right click opened the message menu.
    pub(crate) row_menu: Option<gpui::Point<gpui::Pixels>>,
    pub(crate) composer: Option<Entity<Composer>>,
    pub(crate) settings: Option<Entity<Settings>>,
    pub(crate) toast: Option<Toast>,
    pub(crate) folded: HashSet<AccountId>,
    pub(crate) drafts_count: usize,
    pub(crate) outbox_count: usize,
    pub(crate) resizing: Option<Divider>,
    /// A window of one conversation, popped out of the list: the reader
    /// alone, closing when the conversation leaves.
    pub(crate) solo: bool,
    /// Whether the reader is too narrow for full dates and addresses.
    pub(crate) narrow_reader: bool,
    /// Whether rows older than the last loaded one exist.
    pub(crate) more: bool,
    /// The next page being read, while the list nears its end.
    paging: Option<Task<()>>,
    /// The rows of places seen lately, shown at once on going back.
    seen: crate::cache::Lru<Place, Vec<Summary>>,
    /// Conversations opened or read ahead, by the row they open from.
    pub(crate) threads: crate::cache::Lru<MessageId, (ThreadId, Vec<Summary>)>,
    /// Bodies laid out, by message and whether remote content was let in.
    pub(crate) rendered: crate::cache::Lru<(MessageId, bool), std::rc::Rc<crate::reader::Rendered>>,
    loading: Option<Task<()>>,
    reload_waiting: Option<Task<()>>,
    serial: u64,
    glass: Option<bool>,
    _events: Task<()>,
}

/// A divider being dragged, and where the drag started.
#[derive(Clone, Copy)]
pub(crate) enum Divider {
    Sidebar,
    List,
}

impl Focusable for MailWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MailWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let shared = cx.global::<Shared>().clone();
        let search =
            cx.new(|cx| TextField::new("Search", "Search", cx).with_font_size(theme::TEXT_BODY));
        cx.subscribe_in(
            &search,
            window,
            |this, field, _: &text_field::Changed, _, cx| {
                let query = field.read(cx).text().to_string();
                if query != this.query {
                    this.query = query;
                    this.limit = PAGE;
                    this.paging = None;
                    this.reload(cx);
                }
            },
        )
        .detach();
        let events = shared.hub.listen();
        let heard = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this.update(cx, |this, cx| this.hear(event, cx)).is_err() {
                    return;
                }
            }
        });
        let mut this = Self {
            focus: cx.focus_handle(),
            mail: shared.mail.clone(),
            accounts: Vec::new(),
            mailboxes: Vec::new(),
            statuses: HashMap::new(),
            place: Place::Unified(Role::Inbox),
            search,
            query: String::new(),
            rows: Rows::Mail(Vec::new()),
            limit: PAGE,
            selected: Vec::new(),
            row_menu: None,
            cursor: None,
            list_scroll: UniformListScrollHandle::new(),
            open: None,
            composer: None,
            settings: None,
            toast: None,
            folded: HashSet::new(),
            drafts_count: 0,
            outbox_count: 0,
            resizing: None,
            narrow_reader: false,
            solo: false,
            more: false,
            paging: None,
            seen: crate::cache::Lru::new(16),
            threads: crate::cache::Lru::new(64),
            rendered: crate::cache::Lru::new(48),
            loading: None,
            reload_waiting: None,
            serial: 0,
            glass: None,
            _events: heard,
        };
        this.reload_now(cx);
        // Moving or sizing the window draws nothing new, but the session
        // keeps where it is.
        cx.observe_window_bounds(window, |_, _, cx| cx.notify())
            .detach();
        window.focus(&this.focus, cx);
        // A first look: no accounts yet means Settings opens on adding one.
        if this.accounts.is_empty() {
            cx.defer_in(window, |this, window, cx| {
                this.open_settings(true, window, cx)
            });
        }
        this
    }

    // Loading

    fn list_request(&self) -> List {
        let now = monomail_core::now();
        let query = search::parse(&self.query, now);
        let view = if query.is_empty() {
            self.place.view()
        } else if query.mailbox.is_some() || query.role().is_some() {
            None
        } else {
            Some(View::Everything)
        };
        List {
            view,
            query,
            threaded: self.mail.settings().threaded,
            limit: self.limit,
            offset: 0,
            after: None,
        }
    }

    /// Reads the accounts, mailboxes and list again, at once: for the first
    /// frame, and for snapshots.
    /// Opens what the reader shows, or the row the keys are on, in a window
    /// of its own.
    pub(crate) fn pop_out(&mut self, cx: &mut Context<Self>) {
        if self.solo {
            return;
        }
        let id = self.open.as_ref().map(|o| o.message).or_else(|| {
            let ids = self.row_ids();
            self.cursor.and_then(|at| ids.get(at).copied())
        });
        if let Some(id) = id {
            crate::open_message_window(id, cx);
        }
    }

    /// Makes this the window of one conversation.
    pub(crate) fn solo(&mut self, message: MessageId, cx: &mut Context<Self>) {
        self.solo = true;
        self.open_message(message, cx);
    }

    /// Comes back to what a window showed when the app last ran.
    pub(crate) fn restore(&mut self, state: &crate::session::WindowState, cx: &mut Context<Self>) {
        let place = Place::from(&state.place);
        // A mailbox since deleted means the inbox.
        self.place = match place {
            Place::Mailbox(id) if !self.mailboxes.iter().any(|m| m.id == id) => {
                Place::Unified(Role::Inbox)
            }
            place => place,
        };
        if !state.query.is_empty() {
            let query = state.query.as_str();
            self.search.update(cx, |field, cx| {
                field.set_text(query, query.len()..query.len(), cx)
            });
        }
        self.query = state.query.clone();
        self.reload_now(cx);
        if let Some(id) = state.open
            && let Some(at) = self.row_ids().iter().position(|row| *row == id)
        {
            self.selected = vec![id];
            self.cursor = Some(at);
            self.list_scroll
                .scroll_to_item(at, gpui::ScrollStrategy::Center);
            self.open_message(id, cx);
        }
    }

    /// What a relaunch comes back to.
    fn session_state(&self, window: &Window) -> crate::session::WindowState {
        let bounds = window.window_bounds().get_bounds();
        crate::session::WindowState {
            place: (&self.place).into(),
            query: self.query.clone(),
            open: self.open.as_ref().map(|o| o.message),
            frame: Some(crate::session::Frame {
                x: f32::from(bounds.origin.x),
                y: f32::from(bounds.origin.y),
                width: f32::from(bounds.size.width),
                height: f32::from(bounds.size.height),
            }),
        }
    }

    pub fn reload_now(&mut self, cx: &mut Context<Self>) {
        let request = self.list_request();
        let loaded = load(&self.mail, &self.place, &request);
        self.land(loaded, cx);
    }

    /// Searches for `query` as if it were typed.
    pub fn search_for(&mut self, query: &str, cx: &mut Context<Self>) {
        self.search.update(cx, |field, cx| {
            field.set_text(query, query.len()..query.len(), cx)
        });
        self.query = query.to_string();
        self.limit = PAGE;
        self.reload_now(cx);
        cx.notify();
    }

    /// Reads them again off the UI thread.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (mail, place, request) = (self.mail.clone(), self.place.clone(), self.list_request());
        self.loading = Some(cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn({
                    let place = place.clone();
                    async move { load(&mail, &place, &request) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                if this.place == place {
                    this.land(loaded, cx);
                }
            });
        }));
    }

    /// Reloads after a burst of changes settles.
    fn reload_soon(&mut self, cx: &mut Context<Self>) {
        if self.reload_waiting.is_some() {
            return;
        }
        let timer = cx.background_executor().timer(Duration::from_millis(150));
        self.reload_waiting = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                this.reload_waiting = None;
                this.reload(cx);
                this.refresh_open(cx);
            });
        }));
    }

    /// Reads the page after the last row, when the list scrolls near its
    /// end: an endless list that never reads more than it shows.
    pub(crate) fn want_more(&mut self, cx: &mut Context<Self>) {
        if !self.more || self.paging.is_some() || self.loading.is_some() {
            return;
        }
        let Rows::Mail(rows) = &self.rows else {
            return;
        };
        let Some(last) = rows.last() else {
            return;
        };
        let mut request = self.list_request();
        request.limit = PAGE;
        request.after = Some((last.date, last.id));
        let (mail, place, query) = (self.mail.clone(), self.place.clone(), self.query.clone());
        self.paging = Some(cx.spawn(async move |this, cx| {
            let page = cx
                .background_spawn(async move { mail.list(&request) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.paging = None;
                if this.place != place || this.query != query {
                    return;
                }
                let Ok(page) = page else {
                    this.more = false;
                    return;
                };
                this.more = page.len() >= PAGE;
                if let Rows::Mail(rows) = &mut this.rows {
                    let have: HashSet<MessageId> = rows.iter().map(|r| r.id).collect();
                    rows.extend(page.into_iter().filter(|r| !have.contains(&r.id)));
                    this.limit = rows.len().max(PAGE);
                }
                cx.notify();
            });
        }));
    }

    fn land(&mut self, loaded: Loaded, cx: &mut Context<Self>) {
        self.accounts = loaded.accounts;
        self.mailboxes = loaded.mailboxes;
        self.drafts_count = loaded.drafts;
        self.outbox_count = loaded.outbox;
        self.more = loaded.full;
        if let Rows::Mail(rows) = &loaded.rows
            && self.query.is_empty()
        {
            self.seen.put(self.place.clone(), rows.clone());
        }
        self.rows = loaded.rows;
        let ids = self.row_ids();
        self.selected.retain(|id| ids.contains(id));
        self.cursor = self
            .selected
            .last()
            .and_then(|id| ids.iter().position(|i| i == id))
            .or(self.cursor.map(|c| c.min(ids.len().saturating_sub(1))))
            .filter(|_| !ids.is_empty());
        if self.selected.is_empty()
            && !self.solo
            && let Some(open) = &self.open
            && !ids.contains(&open.message)
        {
            self.open = None;
        }
        cx.notify();
    }

    pub(crate) fn row_ids(&self) -> Vec<MessageId> {
        match &self.rows {
            Rows::Mail(rows) => rows.iter().map(|r| r.id).collect(),
            _ => Vec::new(),
        }
    }

    fn hear(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Status { account, status } => {
                self.statuses.insert(account, status);
                cx.notify();
            }
            Event::Changed { .. } | Event::Arrived { .. } => self.reload_soon(cx),
            Event::Sent { subject, .. } => {
                self.show_toast(format!("Sent “{}”", short(&subject)), None, None, false, cx);
                self.reload_soon(cx);
            }
            Event::SendFailed { subject, error, .. } => {
                self.show_toast(
                    format!("Couldn't send “{}”: {error}", short(&subject)),
                    None,
                    None,
                    true,
                    cx,
                );
                self.reload_soon(cx);
            }
            Event::Dropped { error, .. } => {
                self.show_toast(
                    format!("The server refused a change: {error}"),
                    None,
                    None,
                    true,
                    cx,
                );
            }
        }
    }

    pub(crate) fn show_toast(
        &mut self,
        text: String,
        undo: Option<Undo>,
        outbox: Option<i64>,
        error: bool,
        cx: &mut Context<Self>,
    ) {
        self.serial += 1;
        let serial = self.serial;
        self.toast = Some(Toast {
            text,
            undo,
            outbox,
            error,
            serial,
        });
        let timer = cx.background_executor().timer(TOAST_FOR);
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                if this.toast.as_ref().is_some_and(|t| t.serial == serial) {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    // Moving around

    pub(crate) fn go(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if !self.query.is_empty() {
            self.query.clear();
            self.search.update(cx, |field, cx| field.clear(cx));
        }
        self.place = place;
        self.limit = PAGE;
        self.selected.clear();
        self.cursor = None;
        self.open = None;
        self.paging = None;
        // Seen before: show what it held at once, and bring it up to date
        // behind that.
        if let Some(rows) = self.seen.get(&self.place) {
            self.limit = rows.len().max(PAGE);
            self.rows = Rows::Mail(rows.clone());
        }
        self.list_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.reload(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(crate) fn place_title(&self) -> String {
        match &self.place {
            Place::Unified(role) => match role {
                Role::Inbox => "Inbox",
                Role::Sent => "Sent",
                Role::Drafts => "Drafts",
                Role::Archive | Role::All => "Archive",
                Role::Junk => "Junk",
                Role::Trash => "Trash",
                Role::Important => "Important",
                Role::Starred => "Starred",
                Role::Custom => "Mail",
            }
            .into(),
            Place::Starred => "Starred".into(),
            Place::Snoozed => "Snoozed".into(),
            Place::Drafts => "Drafts".into(),
            Place::Outbox => "Outbox".into(),
            Place::Mailbox(id) => self
                .mailboxes
                .iter()
                .find(|m| m.id == *id)
                .map_or_else(|| "Mailbox".into(), |m| m.title().to_string()),
        }
    }

    /// Chooses a row: alone, added to the choice, or the run up to it.
    /// Closes the open conversation and clears the selection; the list
    /// keeps its place.
    pub(crate) fn close_message(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        self.selected.clear();
        cx.notify();
    }

    pub(crate) fn choose(
        &mut self,
        index: usize,
        add: bool,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.rows {
            Rows::Mail(rows) => {
                let Some(row) = rows.get(index) else { return };
                let id = row.id;
                if extend && let Some(from) = self.cursor {
                    let (a, b) = (from.min(index), from.max(index));
                    for r in &rows[a..=b] {
                        if !self.selected.contains(&r.id) {
                            self.selected.push(r.id);
                        }
                    }
                    self.selected.retain(|s| *s != id);
                    self.selected.push(id);
                } else if add {
                    if let Some(at) = self.selected.iter().position(|s| *s == id) {
                        self.selected.remove(at);
                    } else {
                        self.selected.push(id);
                    }
                } else {
                    self.selected = vec![id];
                }
                self.cursor = Some(index);
                self.list_scroll
                    .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
                if self.selected.len() == 1 {
                    self.open_message(id, cx);
                } else {
                    self.open = None;
                }
            }
            Rows::Drafts(rows) => {
                if let Some(draft) = rows.get(index).cloned() {
                    self.cursor = Some(index);
                    self.open_composer(draft, window, cx);
                }
            }
            Rows::Outbox(_) => self.cursor = Some(index),
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.rows.len();
        if count == 0 {
            return;
        }
        let next = match self.cursor {
            Some(at) => (at as isize + by).clamp(0, count as isize - 1) as usize,
            None => 0,
        };
        if matches!(self.rows, Rows::Drafts(_)) {
            self.cursor = Some(next);
            cx.notify();
            return;
        }
        self.choose(next, false, extend, window, cx);
    }

    // Acting on mail

    /// What the commands act on: the chosen rows, or what the reader shows.
    fn targets(&self) -> Vec<MessageId> {
        if !self.selected.is_empty() {
            self.selected.clone()
        } else {
            self.open
                .as_ref()
                .map(|o| vec![o.message])
                .unwrap_or_default()
        }
    }

    pub(crate) fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        // Read and star show at once, before the store hears of them.
        if let Rows::Mail(rows) = &mut self.rows {
            for row in rows.iter_mut().filter(|r| targets.contains(&r.id)) {
                match action {
                    Action::Read { read } => row.flags.seen = read,
                    Action::Star { starred } => row.flags.flagged = starred,
                    _ => {}
                }
            }
        }
        let leaves = leaves_list(&action, &self.place);
        if self.solo && action_leaves_conversation(&action) {
            // Nothing left to show here; the toast shows in the list's window.
            let mail = self.mail.clone();
            let past = action.past();
            let done = cx.background_spawn(async move { mail.act(&targets, &action) });
            cx.spawn(async move |_, cx| {
                let done = done.await;
                cx.update(|cx| {
                    let (text, undo, error) = match done {
                        Ok(undo) => (past.to_string(), Some(undo), false),
                        Err(e) => (e.message, None, true),
                    };
                    crate::toast_in_main_window(text, undo, None, error, cx);
                });
            })
            .detach();
            window.remove_window();
            return;
        }
        if leaves && let Rows::Mail(rows) = &mut self.rows {
            // Gone from the list at once; the next row takes the reader.
            let first = rows.iter().position(|r| targets.contains(&r.id));
            rows.retain(|r| !targets.contains(&r.id));
            self.selected.clear();
            self.open = None;
            let advance = cx.global::<Preferences>().advance_to_older;
            if advance && let Some(at) = first.filter(|&at| at < rows.len()) {
                self.cursor = Some(at);
                let id = rows[at].id;
                self.selected = vec![id];
                self.open_message(id, cx);
            } else {
                self.cursor = first
                    .map(|at| at.saturating_sub(1))
                    .filter(|_| !rows.is_empty());
            }
        }
        let mail = self.mail.clone();
        let count = targets.len();
        let past = action.past();
        cx.spawn_in(window, async move |this, cx| {
            let done = cx
                .background_spawn(
                    async move { mail.act(&targets, &action).map(|undo| (undo, action)) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                match done {
                    Ok((undo, action)) => {
                        if !undo.is_empty() {
                            let what = if count == 1 {
                                "conversation".to_string()
                            } else {
                                format!("{count} conversations")
                            };
                            let text = if count == 1 && !action.whole_thread() {
                                past.to_string()
                            } else {
                                format!("{past} {what}")
                            };
                            this.show_toast(text, Some(undo), None, false, cx);
                        }
                    }
                    Err(e) => this.show_toast(e.message, None, None, true, cx),
                }
                this.reload(cx);
                this.refresh_open(cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(toast) = self.toast.take() else {
            return;
        };
        let mail = self.mail.clone();
        if let Some(outbox) = toast.outbox {
            cx.spawn_in(window, async move |this, cx| {
                let back = cx
                    .background_spawn(async move { mail.cancel_send(outbox) })
                    .await;
                let _ = this.update_in(cx, |this, window, cx| match back {
                    Ok(draft) => {
                        this.open_composer(draft, window, cx);
                        this.reload(cx);
                    }
                    Err(e) => this.show_toast(e.message, None, None, true, cx),
                });
            })
            .detach();
        } else if let Some(undo) = toast.undo {
            cx.spawn_in(window, async move |this, cx| {
                let done = cx.background_spawn(async move { mail.undo(&undo) }).await;
                let _ = this.update(cx, |this, cx| {
                    if let Err(e) = done {
                        this.show_toast(e.message, None, None, true, cx);
                    }
                    this.reload(cx);
                    this.refresh_open(cx);
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn toggle_read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let unread = self.first_target_summary().is_some_and(|s| !s.flags.seen);
        self.act(Action::Read { read: unread }, window, cx);
    }

    fn toggle_star(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let starred = self.first_target_summary().is_some_and(|s| s.flags.flagged);
        self.act(Action::Star { starred: !starred }, window, cx);
    }

    fn first_target_summary(&self) -> Option<Summary> {
        let id = *self.targets().first()?;
        match &self.rows {
            Rows::Mail(rows) => rows.iter().find(|r| r.id == id).cloned(),
            _ => None,
        }
        .or_else(|| {
            self.open
                .as_ref()
                .and_then(|o| o.summaries.iter().find(|s| s.id == id).cloned())
        })
    }

    // Writing

    pub(crate) fn compose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let account = match &self.place {
            Place::Mailbox(id) => self
                .mailboxes
                .iter()
                .find(|m| m.id == *id)
                .map(|m| m.account.clone()),
            _ => None,
        };
        match self.mail.new_draft(account.as_ref()) {
            Ok(draft) => self.open_composer(draft, window, cx),
            Err(e) => {
                self.show_toast(e.message, None, None, true, cx);
                self.open_settings(true, window, cx);
            }
        }
    }

    pub(crate) fn respond(
        &mut self,
        kind: Respond,
        message: Option<MessageId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(message) = message.or_else(|| self.open.as_ref().map(|o| o.focused())) else {
            return;
        };
        let mail = self.mail.clone();
        cx.spawn_in(window, async move |this, cx| {
            let draft = cx
                .background_spawn(async move {
                    match kind {
                        Respond::Reply => mail.reply(message, false),
                        Respond::ReplyAll => mail.reply(message, true),
                        Respond::Forward => mail.forward(message),
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match draft {
                Ok(draft) => this.open_composer(draft, window, cx),
                Err(e) => this.show_toast(e.message, None, None, true, cx),
            });
        })
        .detach();
    }

    pub(crate) fn open_composer(
        &mut self,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mail = self.mail.clone();
        let accounts = self.accounts.clone();
        let composer = cx.new(|cx| Composer::new(mail, accounts, draft, window, cx));
        cx.subscribe_in(
            &composer,
            window,
            |this, _, event: &ComposerEvent, window, cx| match event {
                ComposerEvent::Queued {
                    outbox,
                    subject,
                    delayed,
                } => {
                    this.composer = None;
                    window.focus(&this.focus, cx);
                    let text = if *delayed {
                        format!("Sending “{}”…", short(subject))
                    } else {
                        format!("Scheduled “{}”", short(subject))
                    };
                    this.show_toast(text, None, Some(*outbox), false, cx);
                    this.reload(cx);
                }
                ComposerEvent::Closed => {
                    this.composer = None;
                    window.focus(&this.focus, cx);
                    this.reload(cx);
                    cx.notify();
                }
                ComposerEvent::Problem(text) => this.show_toast(text.clone(), None, None, true, cx),
                ComposerEvent::PopOut(draft) => {
                    this.composer = None;
                    window.focus(&this.focus, cx);
                    crate::open_composer_window((**draft).clone(), cx);
                    cx.notify();
                }
            },
        )
        .detach();
        composer.update(cx, |composer, cx| composer.focus_first(window, cx));
        self.composer = Some(composer);
        cx.notify();
    }

    pub(crate) fn open_settings(
        &mut self,
        adding: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mail = self.mail.clone();
        let settings = cx.new(|cx| Settings::new(mail, adding, window, cx));
        cx.subscribe_in(
            &settings,
            window,
            |this, _, event: &SettingsEvent, window, cx| match event {
                SettingsEvent::Close => {
                    this.settings = None;
                    window.focus(&this.focus, cx);
                    this.reload(cx);
                    cx.notify();
                }
                SettingsEvent::Changed => this.reload(cx),
            },
        )
        .detach();
        settings.update(cx, |settings, cx| settings.focus(window, cx));
        self.settings = Some(settings);
        cx.notify();
    }

    fn sync_now(&mut self, cx: &mut Context<Self>) {
        self.mail.sync_now(None);
        cx.notify();
    }

    fn snooze_tomorrow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let until = crate::format::tomorrow_morning(monomail_core::now());
        self.act(Action::Snooze { until: Some(until) }, window, cx);
    }

    pub(crate) fn unread_in(&self, role: Role) -> u32 {
        self.mailboxes
            .iter()
            .filter(|m| m.role == role)
            .map(|m| m.unread)
            .sum()
    }

    pub(crate) fn busy(&self) -> bool {
        self.statuses
            .values()
            .any(|s| matches!(s, Status::Syncing | Status::Connecting))
    }

    fn zoom(&mut self, step: i32, cx: &mut Context<Self>) {
        preferences::update(cx, |p| {
            const STEPS: [u32; 8] = [75, 85, 100, 115, 125, 150, 175, 200];
            p.ui_scale = if step == 0 {
                100
            } else {
                let at = STEPS.iter().position(|s| *s >= p.ui_scale).unwrap_or(2) as i32;
                STEPS[(at + step).clamp(0, STEPS.len() as i32 - 1) as usize]
            };
        });
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Respond {
    Reply,
    ReplyAll,
    Forward,
}

/// Whether doing `action` here takes the rows out of the list.
/// Whether the conversation goes somewhere else, wherever it's shown.
fn action_leaves_conversation(action: &Action) -> bool {
    matches!(
        action,
        Action::Archive
            | Action::Trash
            | Action::Delete
            | Action::Junk { junk: true }
            | Action::Move { .. }
            | Action::Snooze { until: Some(_) }
    )
}

fn leaves_list(action: &Action, place: &Place) -> bool {
    match action {
        Action::Archive => !matches!(
            place,
            Place::Unified(Role::All | Role::Archive) | Place::Starred
        ),
        Action::Unarchive => matches!(place, Place::Unified(Role::All | Role::Archive)),
        Action::Trash | Action::Delete | Action::Snooze { until: Some(_) } => true,
        Action::Junk { junk } => *junk != matches!(place, Place::Unified(Role::Junk)),
        Action::Move { .. } => true,
        Action::Star { starred: false } => *place == Place::Starred,
        _ => false,
    }
}

pub(crate) fn short(subject: &str) -> String {
    let subject = if subject.trim().is_empty() {
        "No Subject"
    } else {
        subject.trim()
    };
    if subject.chars().count() > 40 {
        format!("{}…", subject.chars().take(39).collect::<String>())
    } else {
        subject.to_string()
    }
}

pub(crate) struct Loaded {
    /// Whether the list filled its page, so more may follow.
    full: bool,
    accounts: Vec<Account>,
    mailboxes: Vec<Mailbox>,
    rows: Rows,
    drafts: usize,
    outbox: usize,
}

fn load(mail: &Mail, place: &Place, request: &List) -> Loaded {
    let drafts = mail.drafts().unwrap_or_default();
    let outbox = mail.outbox().unwrap_or_default();
    let (drafts_count, outbox_count) = (drafts.len(), outbox.len());
    let rows = match place {
        Place::Drafts if request.query.is_empty() => Rows::Drafts(drafts),
        Place::Outbox if request.query.is_empty() => Rows::Outbox(outbox),
        _ => Rows::Mail(mail.list(request).unwrap_or_else(|e| {
            eprintln!("monomail: {}", e.message);
            Vec::new()
        })),
    };
    Loaded {
        full: matches!(&rows, Rows::Mail(r) if r.len() >= request.limit),
        accounts: mail.accounts(),
        mailboxes: mail.mailboxes(None).unwrap_or_default(),
        rows,
        drafts: drafts_count,
        outbox: outbox_count,
    }
}

impl Render for MailWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A conversation popped out isn't kept: the list it came from is.
        if !self.solo {
            let state = self.session_state(window);
            crate::session::update(window.window_handle().window_id().as_u64(), state, cx);
        }
        let prefs = cx.global::<Preferences>().clone();
        let system_light = matches!(
            window.appearance(),
            WindowAppearance::Light | WindowAppearance::VibrantLight
        );
        let glass = theme::configure(&prefs, system_light, traffic_lights::blurs(window));
        if self.glass != Some(glass) {
            self.glass = Some(glass);
            window.set_background_appearance(theme::backdrop(glass));
        }
        let zoom = prefs.ui_scale.clamp(50, 200) as f32 / 100.;
        if (window.content_zoom() - zoom).abs() > f32::EPSILON {
            window.defer(cx, move |window, cx| {
                window.set_content_zoom(zoom, cx);
                traffic_lights::pin(window, theme::TITLE_BAR_HEIGHT * zoom);
            });
        }
        let sheet = self.settings.is_some();
        let composing = self.composer.is_some();
        let root = div()
            .when(!sheet && !composing, |d| d.key_context("Mail"))
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .font_family(theme::UI_FONT)
            .text_color(theme::content(1.))
            .bg(theme::shell_fill())
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenAppearance, window, cx| {
                this.open_settings(false, window, cx);
                if let Some(settings) = &this.settings {
                    settings.update(cx, |settings, cx| settings.show_appearance(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(1, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(-1, cx)))
            .on_action(cx.listener(|this, _: &ResetZoom, _, cx| this.zoom(0, cx)))
            .when(!sheet && !composing, |d| {
                d.on_action(cx.listener(|this, _: &Compose, window, cx| this.compose(window, cx)))
                    .on_action(cx.listener(|this, _: &Reply, window, cx| {
                        this.respond(Respond::Reply, None, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &ReplyAll, window, cx| {
                        this.respond(Respond::ReplyAll, None, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &Forward, window, cx| {
                        this.respond(Respond::Forward, None, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &Archive, window, cx| {
                        let archived =
                            matches!(this.place, Place::Unified(Role::Archive | Role::All));
                        this.act(
                            if archived {
                                Action::Unarchive
                            } else {
                                Action::Archive
                            },
                            window,
                            cx,
                        )
                    }))
                    .on_action(cx.listener(|this, _: &Trash, window, cx| {
                        let action = if this.place == Place::Unified(Role::Trash) {
                            Action::Delete
                        } else {
                            Action::Trash
                        };
                        this.act(action, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &MarkJunk, window, cx| {
                        let junk = this.place != Place::Unified(Role::Junk);
                        this.act(Action::Junk { junk }, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &Mute, window, cx| {
                        this.act(Action::Mute { muted: true }, window, cx)
                    }))
                    .on_action(
                        cx.listener(|this, _: &ToggleRead, window, cx| {
                            this.toggle_read(window, cx)
                        }),
                    )
                    .on_action(
                        cx.listener(|this, _: &ToggleStar, window, cx| {
                            this.toggle_star(window, cx)
                        }),
                    )
                    .on_action(cx.listener(|this, _: &SnoozeTomorrow, window, cx| {
                        this.snooze_tomorrow(window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &crate::commands::Undo, window, cx| {
                        this.undo(window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                        this.step(1, false, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                        this.step(-1, false, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &ExtendNext, window, cx| {
                        this.step(1, true, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &ExtendPrevious, window, cx| {
                        this.step(-1, true, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                        this.selected = this.row_ids();
                        this.open = None;
                        cx.notify();
                    }))
                    .on_action(cx.listener(|this, _: &OpenInNewWindow, _, cx| this.pop_out(cx)))
                    .on_action(cx.listener(|this, _: &OpenSelected, window, cx| {
                        if let Some(at) = this.cursor {
                            this.choose(at, false, false, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                        let focus = this.search.focus_handle(cx);
                        window.focus(&focus, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ClearSearch, window, cx| {
                        if this.row_menu.is_some() {
                            this.row_menu = None;
                        } else if this.toast.is_some() {
                            this.toast = None;
                        } else if !this.query.is_empty() {
                            this.search.update(cx, |field, cx| field.clear(cx));
                        } else if this.selected.len() > 1 {
                            this.selected.clear();
                        } else if this.open.is_some() {
                            this.close_message(cx);
                        }
                        window.focus(&this.focus, cx);
                        cx.notify();
                    }))
                    .on_action(cx.listener(|this, _: &SyncNow, _, cx| this.sync_now(cx)))
                    .on_action(cx.listener(|_, _: &ToggleSidebar, _, cx| {
                        preferences::update(cx, |p| p.show_sidebar = !p.show_sidebar);
                        cx.notify();
                    }))
                    .on_action(cx.listener(|this, _: &ToggleThreads, _, cx| {
                        let mut settings = this.mail.settings();
                        settings.threaded = !settings.threaded;
                        let _ = this.mail.set_settings(settings);
                        this.reload(cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &ShowRemoteContent, _, cx| this.show_remote(cx)),
                    )
                    .on_action(cx.listener(|this, _: &GoInbox, window, cx| {
                        this.go(Place::Unified(Role::Inbox), window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &GoStarred, window, cx| {
                        this.go(Place::Starred, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &GoSent, window, cx| {
                        this.go(Place::Unified(Role::Sent), window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &GoDrafts, window, cx| {
                        this.go(Place::Drafts, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &GoArchive, window, cx| {
                        this.go(Place::Unified(Role::Archive), window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &GoTrash, window, cx| {
                        this.go(Place::Unified(Role::Trash), window, cx)
                    }))
            });
        if self.solo {
            self.narrow_reader = f32::from(window.viewport_size().width) < 560.;
            let root = root
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .bg(theme::pane_fill())
                        .child(self.reader_view(window, cx)),
                )
                .children(self.toast_view(cx))
                .children(self.composer.clone());
            return traffic_lights::frame(root, window).into_any_element();
        }
        let sidebar_width = if prefs.show_sidebar {
            prefs.sidebar_width
        } else {
            0.
        };
        // The list gives way before the reader does, so a small window still
        // leaves room to read.
        let viewport = f32::from(window.viewport_size().width);
        let room = viewport - sidebar_width - if prefs.show_sidebar { 8. } else { 16. };
        let list_width = prefs
            .list_width
            .min(room - READER_MIN)
            .max(*preferences::LIST_WIDTHS.start());
        self.narrow_reader = room - list_width < 520.;
        let boxy = prefs.workspace_style == preferences::WorkspaceStyle::Boxy;
        // With nothing to read, the list has the room.
        let reading = prefs.reader_pane == preferences::ReaderPane::Always
            || self.open.is_some()
            || self.selected.len() > 1;
        let root = root
            .when(prefs.show_sidebar, |d| {
                d.child(
                    div()
                        .w(px(sidebar_width))
                        .h_full()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .child(self.sidebar(window, cx)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    // The same space above, beside and below a rounded card.
                    .when(!boxy && reading, |d| d.pt_2().pr_2().pb_2())
                    .when(!reading, |d| d.pr_2())
                    .when(!prefs.show_sidebar, |d| d.pl_2())
                    .child(
                        div()
                            .when(reading, |d| d.w(px(list_width)).flex_shrink_0())
                            .when(!reading, |d| d.flex_1().min_w_0())
                            // The list's header stays level with the title bar.
                            .when(!boxy && reading, |d| d.mt(px(-8.)).mb(px(-8.)))
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(self.list_header(window, cx))
                            .child(self.list_view(window, cx)),
                    )
                    .when(reading, |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .flex()
                                .flex_col()
                                .bg(theme::pane_fill())
                                .border_color(theme::content(0.06))
                                .overflow_hidden()
                                .map(|d| {
                                    if boxy {
                                        d.border_l_1()
                                    } else {
                                        d.rounded(px(theme::RADIUS_CARD)).border_1()
                                    }
                                })
                                .child(self.reader_view(window, cx)),
                        )
                    }),
            )
            .child(self.divider(Divider::Sidebar, sidebar_width - 3., cx))
            .when(reading, |d| {
                d.child(self.divider(
                    Divider::List,
                    sidebar_width + list_width - 3. + if prefs.show_sidebar { 0. } else { 8. },
                    cx,
                ))
            })
            .children(self.toast_view(cx))
            .children(self.composer.clone())
            .children(self.settings.clone())
            .children(self.row_menu_view(cx))
            .when_some(self.resizing, |d, divider| {
                d.on_mouse_move(
                    cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                        if !event.dragging() {
                            this.resizing = None;
                            cx.notify();
                            return;
                        }
                        let x = f32::from(event.position.x);
                        preferences::update(cx, |p| match divider {
                            Divider::Sidebar => {
                                p.sidebar_width = x.clamp(
                                    *preferences::SIDEBAR_WIDTHS.start(),
                                    *preferences::SIDEBAR_WIDTHS.end(),
                                );
                            }
                            Divider::List => {
                                let start = if p.show_sidebar { p.sidebar_width } else { 8. };
                                p.list_width = (x - start).clamp(
                                    *preferences::LIST_WIDTHS.start(),
                                    *preferences::LIST_WIDTHS.end(),
                                );
                            }
                        });
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.resizing = None;
                        cx.notify();
                    }),
                )
            });
        traffic_lights::frame(root, window).into_any_element()
    }
}

impl MailWindow {
    /// The handle between two columns, which drags to resize them.
    fn divider(&self, divider: Divider, x: f32, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(match divider {
                Divider::Sidebar => "sidebar-divider",
                Divider::List => "list-divider",
            })
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(x))
            .w(px(6.))
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.resizing = Some(divider);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    fn toast_view(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let toast = self.toast.as_ref()?;
        let undoable = toast.undo.is_some() || toast.outbox.is_some();
        Some(
            div()
                .absolute()
                .bottom(px(20.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(crate::motion::rise_in(
                    theme::floating(theme::Elevation::Popover)
                        .id(("toast", toast.serial as usize))
                        .px_3()
                        .py_2()
                        .flex()
                        .items_center()
                        .gap_3()
                        .max_w(px(560.))
                        .text_size(px(theme::TEXT_BODY))
                        .child(
                            div()
                                .relative()
                                .when(toast.error, |d| d.text_color(theme::danger()))
                                .child(toast.text.clone()),
                        )
                        .when(undoable, |d| {
                            d.child(
                                theme::text_button(
                                    "toast-undo",
                                    "Undo",
                                    theme::ButtonLook::Secondary,
                                )
                                .relative()
                                .on_click(cx.listener(|this, _, window, cx| this.undo(window, cx))),
                            )
                        }),
                    ("toast-in", toast.serial as usize),
                )),
        )
    }
}
