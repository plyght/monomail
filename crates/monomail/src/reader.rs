//! The reader: a conversation's messages, the latest open. On macOS an HTML
//! message draws in a web view with remote content held back; elsewhere,
//! and for plain text, the app draws it from `html::to_blocks`.

use crate::format;
use crate::theme::{self, ButtonLook, content};
use crate::window::{MailWindow, Respond};
use base64_lite::decode as decode_base64;
use gpui::{
    ClickEvent, Context, FontStyle, FontWeight, HighlightStyle, Image, ImageFormat,
    InteractiveText, ScrollHandle, SharedString, StyledText, UnderlineStyle, Window, div, img,
    prelude::*, px,
};
use monomail_core::actions::Action;
use monomail_core::calendar::Answer;
use monomail_core::html::{self, Block, Span};
use monomail_core::model::{Address, MessageId, Summary, ThreadId};
use monomail_core::service::Reading;
use monomail_core::unsubscribe::How;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

pub enum Body {
    Loading,
    Ready(Rc<Rendered>),
    Failed(String),
}

pub struct Rendered {
    pub reading: Reading,
    pub blocks: Vec<Block>,
}

/// The conversation the reader shows.
pub struct Open {
    /// The row it was opened from.
    pub message: MessageId,
    pub thread: Option<ThreadId>,
    /// Oldest first.
    pub summaries: Vec<Summary>,
    pub expanded: HashSet<MessageId>,
    pub bodies: HashMap<MessageId, Body>,
    pub scroll: ScrollHandle,
    #[cfg(target_os = "macos")]
    pub page: Rc<std::cell::RefCell<Option<crate::web::Page>>>,
}

impl Open {
    /// The message replies go to: the newest one open.
    pub fn focused(&self) -> MessageId {
        self.summaries
            .iter()
            .rev()
            .find(|s| self.expanded.contains(&s.id))
            .map_or(self.message, |s| s.id)
    }
}

/// Which of a conversation's messages show open: the newest, and every one
/// not yet read.
fn expand(summaries: &[Summary]) -> HashSet<MessageId> {
    summaries
        .iter()
        .filter(|s| !s.flags.seen)
        .map(|s| s.id)
        .chain(summaries.last().map(|s| s.id))
        .collect()
}

/// Reads a body and lays it out, off the UI thread.
fn render(
    mail: &monomail_core::service::Mail,
    id: MessageId,
    remote: bool,
) -> Result<Rendered, String> {
    let reading = mail.read(id, remote).map_err(|e| e.message)?;
    let blocks = match (&reading.html, &reading.message.text) {
        (Some(clean), _) => html::to_blocks(&clean.html),
        (None, Some(text)) => html::text_to_blocks(text),
        (None, None) => Vec::new(),
    };
    Ok(Rendered { reading, blocks })
}

impl MailWindow {
    pub(crate) fn open_message(&mut self, message: MessageId, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|o| o.message == message) {
            return;
        }
        let mark_read = cx
            .global::<crate::preferences::Preferences>()
            .mark_read_on_open;
        let mut open = Open {
            message,
            thread: None,
            summaries: Vec::new(),
            expanded: HashSet::from([message]),
            bodies: HashMap::new(),
            scroll: ScrollHandle::new(),
            #[cfg(target_os = "macos")]
            page: Rc::default(),
        };
        // Read before, or read ahead: show it now, and check it behind that.
        let cached = self.threads.get(&message).cloned();
        if let Some((thread, summaries)) = &cached {
            open.thread = Some(*thread);
            open.expanded = expand(summaries);
            open.summaries = summaries.clone();
            open.scroll
                .scroll_to_item(open.summaries.len().saturating_sub(1));
        }
        for id in open.expanded.clone() {
            if let Some(rendered) = self.rendered.get(&(id, false)) {
                open.bodies.insert(id, Body::Ready(rendered.clone()));
            }
        }
        let known: HashSet<MessageId> = open.bodies.keys().copied().collect();
        self.open = Some(open);
        if mark_read
            && let crate::window::Rows::Mail(rows) = &mut self.rows
            && let Some(row) = rows.iter_mut().find(|r| r.id == message)
        {
            row.flags.seen = true;
        }
        let mail = self.mail.clone();
        let from_cache = cached.is_some();
        // One trip: the conversation, its open bodies, and marking it read.
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let thread = mail.thread_of(message)?;
                    let summaries = mail.thread(thread)?;
                    let expanded = expand(&summaries);
                    let unread = summaries.iter().any(|s| !s.flags.seen);
                    let bodies: Vec<_> = expanded
                        .iter()
                        .filter(|id| !known.contains(id))
                        .map(|&id| (id, render(&mail, id, false)))
                        .collect();
                    if mark_read && unread {
                        let _ = mail.act(&[message], &Action::Read { read: true });
                    }
                    Ok::<_, monomail_core::Error>((thread, summaries, expanded, bodies))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let (thread, mut summaries, expanded, bodies) = match loaded {
                    Ok(loaded) => loaded,
                    Err(e) => {
                        if let Some(open) = this.open.as_mut().filter(|o| o.message == message) {
                            open.bodies.insert(message, Body::Failed(e.message));
                            cx.notify();
                        }
                        return;
                    }
                };
                let bodies: Vec<(MessageId, Result<Rc<Rendered>, String>)> = bodies
                    .into_iter()
                    .map(|(id, read)| (id, read.map(Rc::new)))
                    .collect();
                for (id, read) in &bodies {
                    if let Ok(rendered) = read {
                        this.rendered.put((*id, false), rendered.clone());
                    }
                }
                let mut cached = summaries.clone();
                if mark_read {
                    for s in &mut cached {
                        s.flags.seen = true;
                    }
                }
                this.threads.put(message, (thread, cached));
                let Some(open) = this.open.as_mut().filter(|o| o.message == message) else {
                    return;
                };
                if from_cache {
                    // Keep what was opened; open only what's new since.
                    let new = summaries
                        .iter()
                        .filter(|s| !open.summaries.iter().any(|o| o.id == s.id))
                        .map(|s| s.id);
                    open.expanded.extend(new.collect::<Vec<_>>());
                } else {
                    open.expanded = expanded;
                    open.scroll
                        .scroll_to_item(summaries.len().saturating_sub(1));
                }
                if mark_read {
                    for s in &mut summaries {
                        s.flags.seen = true;
                    }
                }
                open.thread = Some(thread);
                open.summaries = summaries;
                for (id, read) in bodies {
                    open.bodies.insert(
                        id,
                        match read {
                            Ok(rendered) => Body::Ready(rendered),
                            Err(e) => Body::Failed(e),
                        },
                    );
                }
                let missing: Vec<MessageId> = open
                    .expanded
                    .iter()
                    .filter(|id| !open.bodies.contains_key(id))
                    .copied()
                    .collect();
                for id in missing {
                    this.load_body(id, false, cx);
                }
                this.prefetch_near(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads the conversations either side of the cursor ahead of time, so
    /// stepping to them shows them at once.
    pub(crate) fn prefetch_near(&mut self, cx: &mut Context<Self>) {
        let (Some(at), crate::window::Rows::Mail(rows)) = (self.cursor, &self.rows) else {
            return;
        };
        let near: Vec<MessageId> = [at + 1, at.wrapping_sub(1)]
            .into_iter()
            .filter_map(|i| rows.get(i))
            .map(|r| r.id)
            .filter(|id| !self.threads.contains(id))
            .collect();
        if near.is_empty() {
            return;
        }
        let mail = self.mail.clone();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    near.into_iter()
                        .filter_map(|id| {
                            let thread = mail.thread_of(id).ok()?;
                            let summaries = mail.thread(thread).ok()?;
                            let bodies: Vec<_> = expand(&summaries)
                                .into_iter()
                                .filter_map(|b| Some((b, render(&mail, b, false).ok()?)))
                                .collect();
                            Some((id, thread, summaries, bodies))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, _| {
                for (id, thread, summaries, bodies) in read {
                    this.threads.put(id, (thread, summaries));
                    for (b, rendered) in bodies {
                        this.rendered.put((b, false), Rc::new(rendered));
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn load_body(&mut self, id: MessageId, remote: bool, cx: &mut Context<Self>) {
        let cached = self.rendered.get(&(id, remote)).cloned();
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if !remote && matches!(open.bodies.get(&id), Some(Body::Ready(_) | Body::Loading)) {
            return;
        }
        if let Some(rendered) = cached {
            open.bodies.insert(id, Body::Ready(rendered));
            cx.notify();
            return;
        }
        open.bodies.insert(id, Body::Loading);
        let mail = self.mail.clone();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move { render(&mail, id, remote) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let body = match read {
                    Ok(rendered) => {
                        let rendered = Rc::new(rendered);
                        this.rendered.put((id, remote), rendered.clone());
                        Body::Ready(rendered)
                    }
                    Err(e) => Body::Failed(e),
                };
                if let Some(open) = this.open.as_mut() {
                    open.bodies.insert(id, body);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads the open conversation's flags and messages again.
    pub(crate) fn refresh_open(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.open.as_ref().and_then(|o| o.thread) else {
            return;
        };
        let mail = self.mail.clone();
        cx.spawn(async move |this, cx| {
            let summaries = cx
                .background_spawn(async move { mail.thread(thread) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let (Some(open), Ok(summaries)) = (this.open.as_mut(), summaries)
                    && open.thread == Some(thread)
                {
                    if summaries.is_empty() {
                        this.open = None;
                    } else {
                        let new: Vec<MessageId> = summaries
                            .iter()
                            .filter(|s| !open.summaries.iter().any(|o| o.id == s.id))
                            .map(|s| s.id)
                            .collect();
                        open.summaries = summaries;
                        open.expanded.extend(new.iter().copied());
                        for id in new {
                            this.load_body(id, false, cx);
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Loads remote images and styles in the message replies go to.
    pub(crate) fn show_remote(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.open.as_ref().map(Open::focused) {
            self.load_body(id, true, cx);
        }
    }

    fn toggle_expanded(&mut self, id: MessageId, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if !open.expanded.remove(&id) {
            open.expanded.insert(id);
            self.load_body(id, false, cx);
        }
        cx.notify();
    }

    pub(crate) fn reader_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let toolbar = self.reader_toolbar(cx);
        let body = if self.selected.len() > 1 {
            self.several_selected().into_any_element()
        } else if let Some(open) = &self.open {
            self.conversation(open, window, cx).into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(theme::TEXT_BODY))
                .text_color(content(0.4))
                .child(if self.rows.is_empty() {
                    ""
                } else {
                    "No conversation selected"
                })
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(body)
    }

    fn several_selected(&self) -> impl IntoElement {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(theme::icon("stack", 40.).text_color(content(0.3)))
            .child(
                div()
                    .text_size(px(theme::TEXT_TITLE))
                    .child(format!("{} conversations selected", self.selected.len())),
            )
            .child(
                div()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(content(0.5))
                    .child("Archive, move or mark them with the toolbar or the keys."),
            )
    }

    fn reader_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let has = self.open.is_some() || !self.selected.is_empty();
        let starred = self
            .open
            .as_ref()
            .and_then(|o| o.summaries.iter().find(|s| s.id == o.focused()))
            .is_some_and(|s| s.flags.flagged);
        let button = |id: &'static str, label: &'static str, icon: &'static str| {
            theme::tip_below(theme::icon_button(id, label, icon, has), label)
        };
        let solo = self.solo;
        // A rounded card starts below the window's top edge; its toolbar is
        // shorter by that much, so its buttons stay level with the title bar.
        let inset = !solo
            && cx
                .global::<crate::preferences::Preferences>()
                .workspace_style
                == crate::preferences::WorkspaceStyle::Rounded;
        crate::theme::drag_area()
            .h(px(theme::TITLE_BAR_HEIGHT - if inset { 16. } else { 0. }))
            .flex_shrink_0()
            .px_2()
            // Clear of the traffic lights, in a window of its own.
            .when(solo, |d| d.pl(px(78.)))
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(content(0.06))
            .child(
                button("archive", "Archive", "archive").on_click(
                    cx.listener(|this, _, window, cx| this.act(Action::Archive, window, cx)),
                ),
            )
            .child(
                button("trash", "Move to Trash", "trash").on_click(
                    cx.listener(|this, _, window, cx| this.act(Action::Trash, window, cx)),
                ),
            )
            .child(button("junk", "Junk", "junk").on_click(
                cx.listener(|this, _, window, cx| {
                    this.act(Action::Junk { junk: true }, window, cx)
                }),
            ))
            .child(div().w(px(8.)))
            .child(
                button("read", "Mark as Unread", "mail").on_click(cx.listener(
                    |this, _, window, cx| this.act(Action::Read { read: false }, window, cx),
                )),
            )
            .child(
                button(
                    "star",
                    if starred { "Unstar" } else { "Star" },
                    if starred { "star-filled" } else { "star" },
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act(Action::Star { starred: !starred }, window, cx)
                })),
            )
            .child(
                button("snooze", "Snooze Until Tomorrow", "snooze").on_click(cx.listener(
                    |this, _, window, cx| {
                        let until = format::tomorrow_morning(monomail_core::now());
                        this.act(Action::Snooze { until: Some(until) }, window, cx)
                    },
                )),
            )
            .when(!solo, |d| {
                d.child(
                    button("pop-out", "Open in New Window", "external-link")
                        .on_click(cx.listener(|this, _, _, cx| this.pop_out(cx))),
                )
            })
            .child(div().flex_1())
            .child(button("reply", "Reply", "reply").on_click(
                cx.listener(|this, _, window, cx| this.respond(Respond::Reply, None, window, cx)),
            ))
            .child(button("reply-all", "Reply All", "reply-all").on_click(
                cx.listener(|this, _, window, cx| {
                    this.respond(Respond::ReplyAll, None, window, cx)
                }),
            ))
            .child(button("forward", "Forward", "forward").on_click(
                cx.listener(|this, _, window, cx| this.respond(Respond::Forward, None, window, cx)),
            ))
    }

    fn conversation(
        &self,
        open: &Open,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let subject = open
            .summaries
            .last()
            .map(|s| s.subject.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "No Subject".into());
        let labels: Vec<String> = open
            .summaries
            .iter()
            .flat_map(|s| s.labels.iter().cloned())
            .fold(Vec::new(), |mut all, l| {
                if !all.contains(&l) {
                    all.push(l);
                }
                all
            });
        let focused = open.focused();
        // A window with no AppKit view behind it, as the snapshot's, draws
        // HTML natively instead.
        #[cfg(target_os = "macos")]
        let web = match open.bodies.get(&focused) {
            Some(Body::Ready(rendered)) if crate::native_view::content_view(window).is_some() => {
                rendered
                    .reading
                    .html
                    .as_ref()
                    .map(|clean| clean.html.clone())
            }
            _ => None,
        };
        #[cfg(not(target_os = "macos"))]
        let web: Option<String> = None;
        let heading = div()
            .px_5()
            .pt_4()
            .pb_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(px(24.))
                    .child(subject),
            )
            .when(!labels.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .children(labels.into_iter().map(|label| {
                            div()
                                .px_2()
                                .h(px(18.))
                                .flex()
                                .items_center()
                                .rounded_full()
                                .bg(content(0.08))
                                .text_size(px(theme::TEXT_CAPTION))
                                .text_color(content(0.7))
                                .child(label)
                        })),
                )
            });
        let mut cards = Vec::new();
        for (index, summary) in open.summaries.iter().enumerate() {
            let expanded = open.expanded.contains(&summary.id);
            // On macOS the newest open message draws in the web view below.
            if web.is_some() && summary.id == focused {
                continue;
            }
            cards.push(
                self.message_card(index, summary, expanded, open.bodies.get(&summary.id), cx)
                    .into_any_element(),
            );
        }
        if open.summaries.is_empty() {
            cards.push(loading().into_any_element());
        }
        match web {
            None => div()
                .id("conversation")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&open.scroll)
                .child(heading)
                .child(
                    div()
                        .px_4()
                        .pb_6()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(cards),
                )
                .into_any_element(),
            #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
            Some(html) => {
                let focused_summary = open.summaries.iter().find(|s| s.id == focused).cloned();
                let rendered = match open.bodies.get(&focused) {
                    Some(Body::Ready(rendered)) => Some(rendered.clone()),
                    _ => None,
                };
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(heading)
                    .when(!cards.is_empty(), |d| {
                        d.child(
                            div()
                                .id("earlier")
                                .max_h(px(220.))
                                .overflow_y_scroll()
                                .px_4()
                                .pb_2()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .children(cards),
                        )
                    })
                    .children(focused_summary.zip(rendered).map(|(summary, rendered)| {
                        div()
                            .px_4()
                            .child(self.message_header(&summary, Some(&rendered), true, cx))
                            .child(self.message_extras(&summary, &rendered, cx))
                    }))
                    .child(self.web_view(open, html, window))
                    .into_any_element()
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn web_view(&self, open: &Open, html: String, _window: &mut Window) -> impl IntoElement {
        let page = open.page.clone();
        gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let mut page = page.borrow_mut();
                if page.is_none() {
                    *page = crate::web::Page::new(window);
                }
                if let Some(page) = page.as_mut() {
                    page.show(&html);
                    page.place(bounds, window);
                }
            },
        )
        .flex_1()
        .min_h_0()
        .mx_4()
        .mb_4()
    }

    #[cfg(not(target_os = "macos"))]
    fn web_view(&self, _open: &Open, _html: String, _window: &mut Window) -> impl IntoElement {
        div()
    }

    fn message_card(
        &self,
        index: usize,
        summary: &Summary,
        expanded: bool,
        body: Option<&Body>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = summary.id;
        let card = div()
            .id(("message", index))
            .rounded(px(theme::RADIUS_CARD))
            .border_1()
            .border_color(content(0.08))
            .bg(theme::card_fill())
            .px_4()
            .py_3();
        if !expanded {
            return card
                .cursor_pointer()
                .hover(|s| s.bg(content(0.04)))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_expanded(id, cx)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(avatar(&summary.from, 28.))
                        .child(
                            div()
                                .w(px(160.))
                                .min_w(px(64.))
                                .flex_shrink(1.)
                                .truncate()
                                .text_size(px(theme::TEXT_BODY))
                                .font_weight(if summary.flags.seen {
                                    FontWeight::NORMAL
                                } else {
                                    FontWeight::SEMIBOLD
                                })
                                .child(summary.from.display().to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(content(0.55))
                                .child(summary.snippet.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(content(0.55))
                                .child(format::short_date(summary.date, monomail_core::now())),
                        ),
                )
                .into_any_element();
        }
        let rendered = match body {
            Some(Body::Ready(rendered)) => Some(rendered.clone()),
            _ => None,
        };
        card.child(self.message_header(summary, rendered.as_deref(), false, cx))
            .children(
                rendered
                    .as_ref()
                    .map(|r| self.message_extras(summary, r, cx)),
            )
            .child(match body {
                Some(Body::Ready(rendered)) => {
                    blocks_view(&rendered.blocks, ("body", index), cx).into_any_element()
                }
                Some(Body::Failed(error)) => div()
                    .py_2()
                    .text_size(px(theme::TEXT_BODY))
                    .text_color(theme::danger())
                    .child(error.clone())
                    .into_any_element(),
                _ => loading().into_any_element(),
            })
            .children(rendered.map(|r| self.attachments(&r, cx)))
            .into_any_element()
    }

    fn message_header(
        &self,
        summary: &Summary,
        rendered: Option<&Rendered>,
        flat: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = summary.id;
        let message = rendered.map(|r| &r.reading.message);
        let mine: Vec<String> = self
            .accounts
            .iter()
            .flat_map(|a| {
                std::iter::once(a.email.clone())
                    .chain(a.aliases.iter().map(|alias| alias.email.clone()))
            })
            .map(|email| email.to_ascii_lowercase())
            .collect();
        let named = |a: &monomail_core::model::Address| {
            if mine.contains(&a.email.to_ascii_lowercase()) {
                "me".to_string()
            } else {
                a.display().to_string()
            }
        };
        let mut to: Vec<String> = summary.to.iter().map(named).collect();
        if let Some(message) = message {
            to.extend(message.cc.iter().map(|a| format!("{} (cc)", named(a))));
        }
        let security = message.map(|m| m.security.clone()).unwrap_or_default();
        div()
            .when(flat, |d| d.pt_2())
            .flex()
            .items_start()
            .gap_3()
            .cursor_pointer()
            .id(("header", id as usize))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if !flat && event.click_count() == 1 {
                    this.toggle_expanded(id, cx);
                }
            }))
            .child(avatar(&summary.from, 36.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(theme::TEXT_BODY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(
                                        summary
                                            .from
                                            .name
                                            .clone()
                                            .unwrap_or_else(|| summary.from.email.clone()),
                                    ),
                            )
                            .when(summary.from.name.is_some() && !self.narrow_reader, |d| {
                                d.child(
                                    div()
                                        .truncate()
                                        .text_size(px(theme::TEXT_SMALL))
                                        .text_color(content(0.5))
                                        .child(format!("<{}>", summary.from.email)),
                                )
                            })
                            .when(security.signed, |d| {
                                d.child(badge(
                                    if security.verified == Some(true) {
                                        "Signed"
                                    } else {
                                        "Unverified"
                                    },
                                    "shield",
                                ))
                            })
                            .when(security.encrypted, |d| d.child(badge("Encrypted", "lock"))),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(content(0.55))
                            .child(format!(
                                "To {}",
                                if to.is_empty() {
                                    "undisclosed recipients".into()
                                } else {
                                    to.join(", ")
                                }
                            )),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(content(0.55))
                            .child(if self.narrow_reader {
                                format::short_date(summary.date, monomail_core::now())
                            } else {
                                format::long_date(summary.date)
                            }),
                    )
                    .child(
                        theme::row_icon_button(
                            ("reply-to", id as usize),
                            "Reply",
                            "reply",
                            content(0.55),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.respond(Respond::Reply, Some(id), window, cx)
                            },
                        )),
                    ),
            )
    }

    /// What sits between a message's header and its body: the remote
    /// content banner, an invitation, and leaving a mailing list.
    fn message_extras(
        &self,
        summary: &Summary,
        rendered: &Rendered,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = summary.id;
        let reading = &rendered.reading;
        let blocked = reading.html.as_ref().map_or(0, |h| h.blocked);
        let trackers = reading.html.as_ref().map_or(0, |h| h.trackers);
        let sender = summary.from.email.clone();
        let invite = reading.message.invite.clone();
        let list = reading.message.unsubscribe.is_some();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_3()
            .when(blocked > 0 && !reading.remote, |d| {
                d.child(
                    banner("image")
                        .child(div().flex_1().min_w(px(150.)).child(format!(
                            "Remote content is hidden to protect your privacy{}.",
                            if trackers > 0 {
                                format!(
                                    ", and {trackers} tracker{} removed",
                                    if trackers == 1 { " was" } else { "s were" }
                                )
                            } else {
                                String::new()
                            }
                        )))
                        .child(
                            theme::text_button(
                                ("load-remote", id as usize),
                                "Load",
                                ButtonLook::Secondary,
                            )
                            .flex_shrink_0()
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.load_body(id, true, cx)),
                            ),
                        )
                        .child(
                            theme::text_button(
                                ("trust", id as usize),
                                "Always from Sender",
                                ButtonLook::Ghost,
                            )
                            .flex_shrink_0()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    let _ = this.mail.trust_sender(&sender, true);
                                    this.load_body(id, true, cx);
                                },
                            )),
                        ),
                )
            })
            .when(blocked == 0 && trackers > 0, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(content(0.5))
                        .child(theme::icon("shield", 12.))
                        .child(format!(
                            "{trackers} tracker{} removed",
                            if trackers == 1 { "" } else { "s" }
                        )),
                )
            })
            .children(invite.map(|invite| {
                let when = format_ics(&invite.start);
                banner("calendar")
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(invite.summary.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_SMALL))
                                    .text_color(content(0.6))
                                    .child(match &invite.location {
                                        Some(at) => format!("{when} · {at}"),
                                        None => when,
                                    }),
                            ),
                    )
                    .when(invite.method.eq_ignore_ascii_case("REQUEST"), |d| {
                        d.children(
                            [Answer::Accept, Answer::Tentative, Answer::Decline]
                                .into_iter()
                                .map(|answer| {
                                    let label = match answer {
                                        Answer::Accept => "Accept",
                                        Answer::Tentative => "Maybe",
                                        Answer::Decline => "Decline",
                                    };
                                    theme::text_button(
                                        SharedString::from(format!("rsvp-{id}-{label}")),
                                        label,
                                        if answer == Answer::Accept {
                                            ButtonLook::Primary
                                        } else {
                                            ButtonLook::Secondary
                                        },
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            let mail = this.mail.clone();
                                            match mail.rsvp(id, answer) {
                                                Ok(()) => this.show_toast(
                                                    format!("Sent “{}”", answer.verb()),
                                                    None,
                                                    None,
                                                    false,
                                                    cx,
                                                ),
                                                Err(e) => {
                                                    this.show_toast(e.message, None, None, true, cx)
                                                }
                                            }
                                        },
                                    ))
                                }),
                        )
                    })
            }))
            .when(list, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(content(0.55))
                        .child("This message is from a mailing list.")
                        .child(
                            theme::text_button(
                                ("unsubscribe", id as usize),
                                "Unsubscribe",
                                ButtonLook::Ghost,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.unsubscribe(id, cx))),
                        ),
                )
            })
    }

    fn unsubscribe(&mut self, id: MessageId, cx: &mut Context<Self>) {
        let mail = self.mail.clone();
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(async move { mail.unsubscribe(id) })
                .await;
            let _ = this.update(cx, |this, cx| match done {
                Ok(How::Done) => this.show_toast("Unsubscribed".into(), None, None, false, cx),
                Ok(How::Mail { .. }) => this.show_toast(
                    "Sent a request to unsubscribe".into(),
                    None,
                    None,
                    false,
                    cx,
                ),
                Ok(How::Visit(url)) => {
                    cx.open_url(&url);
                    this.show_toast(
                        "Finish unsubscribing in your browser".into(),
                        None,
                        None,
                        false,
                        cx,
                    );
                }
                Err(e) => this.show_toast(e.message, None, None, true, cx),
            });
        })
        .detach();
    }

    fn attachments(&self, rendered: &Rendered, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let message = rendered.reading.message.summary.id;
        let shown: Vec<_> = rendered
            .reading
            .message
            .attachments
            .iter()
            .filter(|a| !a.inline)
            .cloned()
            .collect();
        div().when(!shown.is_empty(), |d| {
            d.pt_3()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(shown.into_iter().map(|attachment| {
                    let index = attachment.index;
                    div()
                        .id(SharedString::from(format!("attachment-{message}-{index}")))
                        .h(px(40.))
                        .px_3()
                        .rounded(px(theme::RADIUS_ROW))
                        .border_1()
                        .border_color(content(0.1))
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .hover(|s| s.bg(content(0.06)))
                        .child(theme::icon(
                            if attachment.mime.starts_with("image/") {
                                "image"
                            } else {
                                "file"
                            },
                            18.,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .max_w(px(220.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(theme::TEXT_SMALL))
                                        .child(attachment.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme::TEXT_CAPTION))
                                        .text_color(content(0.5))
                                        .child(format::size(attachment.size)),
                                ),
                        )
                        .child(theme::icon("download", 14.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.save_attachment(message, index, cx)
                        }))
                }))
        })
    }

    /// Saves an attachment to Downloads and shows it there.
    fn save_attachment(&mut self, message: MessageId, index: usize, cx: &mut Context<Self>) {
        let mail = self.mail.clone();
        let downloads = std::env::var_os("HOME")
            .map(|home| std::path::PathBuf::from(home).join("Downloads"))
            .unwrap_or_else(std::env::temp_dir);
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    std::fs::create_dir_all(&downloads)?;
                    mail.save_attachment(message, index, &downloads)
                })
                .await;
            let _ = this.update(cx, |this, cx| match saved {
                Ok(path) => {
                    cx.reveal_path(&path);
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    this.show_toast(format!("Saved {name} to Downloads"), None, None, false, cx);
                }
                Err(e) => this.show_toast(e.message, None, None, true, cx),
            });
        })
        .detach();
    }
}

fn loading() -> impl IntoElement {
    div()
        .py_4()
        .text_size(px(theme::TEXT_SMALL))
        .text_color(content(0.45))
        .child("Loading…")
}

fn banner(icon: &'static str) -> gpui::Div {
    div()
        .px_3()
        .py_2()
        .rounded(px(theme::RADIUS_ROW))
        .bg(content(0.05))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_3()
        .text_size(px(theme::TEXT_SMALL))
        .child(theme::icon(icon, 16.).flex_shrink_0())
}

fn badge(text: &'static str, icon: &'static str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .h(px(16.))
        .rounded_full()
        .bg(theme::success().opacity(0.14))
        .text_color(theme::success())
        .text_size(px(theme::TEXT_CAPTION))
        .child(theme::icon(icon, 10.).text_color(theme::success()))
        .child(text)
}

pub(crate) fn avatar(who: &Address, side: f32) -> impl IntoElement {
    let name = who.name.clone().unwrap_or_else(|| who.email.clone());
    div()
        .size(px(side))
        .flex_shrink_0()
        .rounded_full()
        .bg(gpui::hsla(format::avatar_hue(&who.email), 0.45, 0.45, 1.))
        .flex()
        .items_center()
        .justify_center()
        .text_color(gpui::white())
        .text_size(px(side * 0.4))
        .font_weight(FontWeight::MEDIUM)
        .child(format::initials(&name))
}

/// `20261210T150000Z` as the reader says it.
fn format_ics(at: &str) -> String {
    let digits: String = at.chars().filter(char::is_ascii_digit).collect();
    let utc = at.ends_with('Z');
    if digits.len() < 8 {
        return at.to_string();
    }
    let field = |range: std::ops::Range<usize>| {
        digits
            .get(range)
            .and_then(|d| d.parse::<u32>().ok())
            .unwrap_or(0)
    };
    let date = chrono::NaiveDate::from_ymd_opt(field(0..4) as i32, field(4..6), field(6..8));
    let time = chrono::NaiveTime::from_hms_opt(field(8..10), field(10..12), 0);
    match (date, time) {
        (Some(date), Some(time)) if digits.len() >= 12 => {
            let naive = date.and_time(time);
            let stamp = if utc {
                naive.and_utc().timestamp()
            } else {
                use chrono::TimeZone;
                chrono::Local
                    .from_local_datetime(&naive)
                    .single()
                    .map_or(0, |t| t.timestamp())
            };
            format::long_date(stamp)
        }
        (Some(date), _) => date.format("%a, %b %-d, %Y").to_string(),
        _ => at.to_string(),
    }
}

/// A message's body, drawn from its blocks.
pub(crate) fn blocks_view(
    blocks: &[Block],
    id: (&'static str, usize),
    cx: &mut Context<MailWindow>,
) -> impl IntoElement + use<> {
    let _ = cx;
    let mut column = div()
        .pt_3()
        .flex()
        .flex_col()
        .gap(px(8.))
        .text_size(px(theme::TEXT_BODY))
        .line_height(px(20.))
        .text_color(content(0.92));
    for (index, block) in blocks.iter().enumerate() {
        let key = SharedString::from(format!("{}-{}-{index}", id.0, id.1));
        column = column.child(match block {
            Block::Paragraph(spans) => spans_view(key, spans).into_any_element(),
            Block::Heading(level, spans) => div()
                .pt_1()
                .text_size(px(match level {
                    1 => 20.,
                    2 => 17.,
                    _ => 15.,
                }))
                .line_height(px(match level {
                    1 => 26.,
                    2 => 23.,
                    _ => 21.,
                }))
                .font_weight(FontWeight::SEMIBOLD)
                .child(spans_view(key, spans))
                .into_any_element(),
            Block::Item {
                depth,
                marker,
                spans,
            } => div()
                .pl(px(16. * f32::from(*depth)))
                .flex()
                .gap_2()
                .child(
                    div()
                        .w(px(16.))
                        .flex_shrink_0()
                        .text_color(content(0.55))
                        .child(marker.clone()),
                )
                .child(div().flex_1().min_w_0().child(spans_view(key, spans)))
                .into_any_element(),
            Block::Quote(spans) => div()
                .pl_3()
                .border_l_2()
                .border_color(content(0.2))
                .text_color(content(0.6))
                .child(spans_view(key, spans))
                .into_any_element(),
            Block::Code(text) => div()
                .px_3()
                .py_2()
                .rounded(px(theme::RADIUS_ROW))
                .bg(theme::well())
                .font_family(theme::MONO_FONT)
                .text_size(px(theme::TEXT_SMALL))
                .child(text.clone())
                .into_any_element(),
            Block::Image { src, alt } => image_view(src, alt).into_any_element(),
            Block::Rule => div().h(px(1.)).my_1().bg(content(0.12)).into_any_element(),
        });
    }
    column
}

fn image_view(src: &str, alt: &str) -> impl IntoElement {
    let decoded = src.strip_prefix("data:").and_then(|rest| {
        let (meta, data) = rest.split_once(',')?;
        let mime = meta.split(';').next()?;
        let format = match mime {
            "image/png" => ImageFormat::Png,
            "image/jpeg" | "image/jpg" => ImageFormat::Jpeg,
            "image/gif" => ImageFormat::Gif,
            "image/webp" => ImageFormat::Webp,
            "image/bmp" => ImageFormat::Bmp,
            _ => return None,
        };
        meta.ends_with(";base64")
            .then(|| decode_base64(data))
            .flatten()
            .map(|bytes| Arc::new(Image::from_bytes(format, bytes)))
    });
    match decoded {
        Some(image) => div()
            .child(img(image).max_w_full().max_h(px(480.)))
            .into_any_element(),
        None => div()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(content(0.45))
            .child(if alt.trim().is_empty() {
                "[image]".to_string()
            } else {
                format!("[image: {}]", alt.trim())
            })
            .into_any_element(),
    }
}

/// Runs of styled text, with links that open in the browser.
fn spans_view(id: SharedString, spans: &[Span]) -> impl IntoElement + use<> {
    let mut text = String::new();
    let mut highlights = Vec::new();
    let mut links = Vec::new();
    for span in spans {
        let start = text.len();
        text.push_str(&span.text);
        let range = start..text.len();
        if range.is_empty() {
            continue;
        }
        let mut style = HighlightStyle::default();
        if span.bold {
            style.font_weight = Some(FontWeight::SEMIBOLD);
        }
        if span.italic {
            style.font_style = Some(FontStyle::Italic);
        }
        if let Some(url) = &span.link {
            style.color = Some(theme::accent());
            style.underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(theme::accent().opacity(0.5)),
                wavy: false,
            });
            links.push((range.clone(), url.clone()));
        }
        if style != HighlightStyle::default() {
            highlights.push((range, style));
        }
    }
    let styled = StyledText::new(text).with_highlights(highlights);
    let ranges: Vec<_> = links.iter().map(|(range, _)| range.clone()).collect();
    let urls: Vec<String> = links.into_iter().map(|(_, url)| url).collect();
    InteractiveText::new(id, styled).on_click(ranges, move |index, _, cx| {
        if let Some(url) = urls.get(index)
            && (url.starts_with("http://")
                || url.starts_with("https://")
                || url.starts_with("mailto:"))
        {
            cx.open_url(url);
        }
    })
}

/// Base64 without a dependency of the app's own: inline images only.
mod base64_lite {
    pub fn decode(text: &str) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(text.len() * 3 / 4);
        let mut buffer = 0u32;
        let mut bits = 0;
        for byte in text.bytes() {
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                b'=' | b'\r' | b'\n' | b' ' => continue,
                _ => return None,
            };
            buffer = (buffer << 6) | u32::from(value);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((buffer >> bits) as u8);
                buffer &= (1 << bits) - 1;
            }
        }
        Some(out)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn decodes() {
            assert_eq!(super::decode("aGVsbG8=").unwrap(), b"hello");
        }
    }
}
