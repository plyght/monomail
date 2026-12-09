//! The list of conversations, drafts or the outbox, under the search field.

use crate::format;
use crate::keys;
use crate::preferences::{Preferences, Preview};
use crate::theme::{self, content};
use crate::window::{MailWindow, Place, Rows};
use gpui::Focusable;
use gpui::{
    ClickEvent, Context, FontWeight, Hsla, MouseButton, MouseDownEvent, SharedString, Window, div,
    prelude::*, px, uniform_list,
};
use monomail_core::compose::Draft;
use monomail_core::model::{Role, Summary};
use monomail_core::store::{OutState, Outgoing};
use std::ops::Range;

/// How tall a row is with this much preview.
fn row_height(preview: Preview) -> f32 {
    match preview {
        Preview::None => 52.,
        Preview::One => 70.,
        Preview::Two => 86.,
    }
}

impl MailWindow {
    pub(crate) fn list_header(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // The mailbox's own counts, not just the rows read so far.
        let unread = match (&self.rows, &self.place) {
            (Rows::Mail(_), Place::Unified(role)) => self.unread_in(*role) as usize,
            (Rows::Mail(_), Place::Mailbox(id)) => self
                .mailboxes
                .iter()
                .find(|m| m.id == *id)
                .map_or(0, |m| m.unread as usize),
            (Rows::Mail(rows), _) => rows.iter().filter(|r| !r.flags.seen).count(),
            _ => 0,
        };
        let total = self.rows.len();
        let plus = if self.more { "+" } else { "" };
        let subtitle = match &self.rows {
            _ if !self.query.is_empty() => format!("{total}{plus} found"),
            Rows::Mail(_) if unread > 0 => format!("{unread} unread"),
            Rows::Mail(_) => format!("{total}{plus} conversations"),
            Rows::Drafts(_) => format!("{total} drafts"),
            Rows::Outbox(_) => format!("{total} waiting"),
        };
        let searching = self.search.focus_handle(cx).is_focused(window);
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(
                crate::theme::drag_area()
                    .h(px(theme::TITLE_BAR_HEIGHT))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(theme::TEXT_TITLE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if self.query.is_empty() {
                                self.place_title()
                            } else {
                                "Search".into()
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(content(0.5))
                            .child(subtitle),
                    ),
            )
            .child(
                div().px_2().pb_2().child(
                    theme::field(if searching {
                        theme::accent()
                    } else {
                        content(0.12)
                    })
                    .h(px(theme::FIELD_HEIGHT))
                    .px_2()
                    .gap_2()
                    .child(theme::icon("search", 14.))
                    .child(div().flex_1().min_w_0().child(self.search.clone()))
                    .when(!self.query.is_empty(), |d| {
                        d.child(
                            theme::row_icon_button(
                                "clear-search",
                                "Clear Search",
                                "cancel-01",
                                content(0.55),
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.search.update(cx, |field, cx| field.clear(cx));
                                    window.focus(&this.focus, cx);
                                },
                            )),
                        )
                    }),
                ),
            )
    }

    pub(crate) fn list_view(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let count = self.rows.len();
        if count == 0 {
            return self.empty_list().into_any_element();
        }
        let preview = cx.global::<Preferences>().preview;
        let height = match &self.rows {
            Rows::Mail(_) => row_height(preview),
            Rows::Drafts(_) => row_height(Preview::One),
            Rows::Outbox(_) => 72.,
        };
        uniform_list(
            "rows",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                if range.end + 60 >= count {
                    this.want_more(cx);
                }
                range
                    .map(|index| this.list_row(index, height, cx).into_any_element())
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list_scroll)
        .flex_1()
        .into_any_element()
    }

    fn empty_list(&self) -> impl IntoElement {
        let (icon, text) = if !self.query.is_empty() {
            ("search", "No mail matches your search.".to_string())
        } else if self.accounts.is_empty() {
            (
                "mail",
                "Add an account in Settings to see your mail.".to_string(),
            )
        } else {
            match &self.place {
                Place::Unified(Role::Inbox) => ("inbox", "Your inbox is empty.".to_string()),
                Place::Drafts => ("drafts", "No drafts.".to_string()),
                Place::Outbox => ("clock", "Nothing waiting to send.".to_string()),
                _ => ("mail", format!("Nothing in {}.", self.place_title())),
            }
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .text_size(px(theme::TEXT_BODY))
            .text_color(content(0.5))
            .child(theme::icon(icon, 28.).text_color(content(0.3)))
            .child(text)
    }

    fn list_row(
        &mut self,
        index: usize,
        height: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let selected = match &self.rows {
            Rows::Mail(rows) => rows
                .get(index)
                .is_some_and(|r| self.selected.contains(&r.id)),
            _ => self.cursor == Some(index),
        };
        // A hairline between rows, but not against a selected one, whose
        // own color divides it.
        let next_selected = match &self.rows {
            Rows::Mail(rows) => rows
                .get(index + 1)
                .is_some_and(|r| self.selected.contains(&r.id)),
            _ => self.cursor == Some(index + 1),
        };
        let last = index + 1 >= self.rows.len();
        let divided = !selected && !next_selected && !last;
        let body = match &self.rows {
            Rows::Mail(rows) => {
                let sent = matches!(self.place, Place::Unified(Role::Sent))
                    || matches!(&self.place, Place::Mailbox(id) if self.mailboxes.iter().any(|m| m.id == *id && m.role == Role::Sent));
                let several_accounts = self.accounts.len() > 1;
                let account_dot = several_accounts
                    .then(|| rows[index].account.clone())
                    .and_then(|id| {
                        self.accounts
                            .iter()
                            .find(|a| a.id == id)
                            .map(|a| crate::sidebar::account_color(a.color.as_deref(), &a.email))
                    });
                mail_row(
                    &rows[index],
                    selected,
                    sent,
                    account_dot,
                    cx.global::<Preferences>().preview,
                )
                .into_any_element()
            }
            Rows::Drafts(rows) => draft_row(&rows[index], selected).into_any_element(),
            Rows::Outbox(rows) => self
                .outbox_row(&rows[index], selected, cx)
                .into_any_element(),
        };
        div()
            .id(("row", index))
            .relative()
            .h(px(height))
            .px_2()
            .pb(px(theme::ROW_GAP))
            .cursor_pointer()
            .when(divided, |d| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(theme::ROW_GAP / 2. - 0.5))
                        .left(px(18.))
                        .right(px(18.))
                        .h(px(1.))
                        .bg(content(0.08)),
                )
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_row_menu(index, event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let modifiers = event.modifiers();
                window.focus(&this.focus, cx);
                // Clicking the open conversation again closes it.
                if event.click_count() == 1
                    && !keys::primary(&modifiers)
                    && !modifiers.shift
                    && let Rows::Mail(rows) = &this.rows
                    && let Some(row) = rows.get(index)
                    && this.open.as_ref().is_some_and(|o| o.message == row.id)
                    && this.selected == [row.id]
                {
                    this.close_message(cx);
                    return;
                }
                // A second click opens the conversation in a window of its
                // own, to read beside the list.
                if event.click_count() == 2
                    && let Rows::Mail(rows) = &this.rows
                    && let Some(row) = rows.get(index)
                {
                    crate::open_message_window(row.id, cx);
                    return;
                }
                this.choose(
                    index,
                    keys::primary(&modifiers),
                    modifiers.shift,
                    window,
                    cx,
                );
            }))
            .child(body)
    }

    fn outbox_row(
        &self,
        out: &Outgoing,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = out.id;
        let (state, failed) = match out.state {
            OutState::Waiting => (
                format!(
                    "Sends {}",
                    format::short_date(out.send_at, monomail_core::now()).to_lowercase()
                ),
                false,
            ),
            OutState::Sending => ("Sending…".to_string(), false),
            OutState::Failed => (
                out.error.clone().unwrap_or_else(|| "Couldn't send".into()),
                true,
            ),
        };
        let ink = if selected {
            theme::on_accent()
        } else {
            content(1.)
        };
        frame(selected)
            .child(
                div().flex().items_center().gap_2().child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ink)
                        .child(if out.subject.trim().is_empty() {
                            "No Subject".to_string()
                        } else {
                            out.subject.clone()
                        }),
                ),
            )
            .child(muted_line(
                format!("To {}", out.envelope.to.join(", ")),
                selected,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(if failed && !selected {
                                theme::danger()
                            } else {
                                theme::row_muted(selected)
                            })
                            .child(state),
                    )
                    .child(
                        theme::text_button(
                            ("send-now", id as usize),
                            "Send Now",
                            theme::ButtonLook::Secondary,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Err(e) = this.mail.retry_send(id) {
                                this.show_toast(e.message, None, None, true, cx);
                            }
                            this.reload(cx);
                        })),
                    )
                    .child(
                        theme::text_button(
                            ("unsend", id as usize),
                            "Edit",
                            theme::ButtonLook::Ghost,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| match this.mail.cancel_send(id) {
                                Ok(draft) => {
                                    this.open_composer(draft, window, cx);
                                    this.reload(cx);
                                }
                                Err(e) => this.show_toast(e.message, None, None, true, cx),
                            },
                        )),
                    ),
            )
    }
}

/// A row's rounded frame, filled when chosen.
fn frame(selected: bool) -> gpui::Div {
    div()
        .size_full()
        .px(px(10.))
        .py(px(7.))
        .rounded(px(theme::RADIUS_ROW))
        .flex()
        .flex_col()
        .gap(px(2.))
        .overflow_hidden()
        .map(|d| {
            if selected {
                d.bg(theme::accent())
            } else {
                d.hover(|s| s.bg(content(0.06)))
            }
        })
}

fn muted_line(text: String, selected: bool) -> impl IntoElement {
    div()
        .truncate()
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::row_muted(selected))
        .child(text)
}

fn mail_row(
    summary: &Summary,
    selected: bool,
    sent: bool,
    account: Option<Hsla>,
    preview: Preview,
) -> impl IntoElement {
    let unread = !summary.flags.seen;
    let ink = if selected {
        theme::on_accent()
    } else {
        content(1.)
    };
    let muted = theme::row_muted(selected);
    let who = if sent {
        let to: Vec<String> = summary.to.iter().map(|a| a.display().to_string()).collect();
        format!(
            "To {}",
            if to.is_empty() {
                "nobody".to_string()
            } else {
                to.join(", ")
            }
        )
    } else {
        summary.from.display().to_string()
    };
    let subject = if summary.subject.trim().is_empty() {
        "No Subject".to_string()
    } else {
        summary.subject.clone()
    };
    let lines = match preview {
        Preview::None => 0,
        Preview::One => 1,
        Preview::Two => 2,
    };
    let now = monomail_core::now();
    frame(selected)
        .relative()
        .child(
            div()
                .absolute()
                .left(px(-1.))
                .top(px(12.))
                .size(px(7.))
                .rounded_full()
                .when(unread, |d| {
                    d.bg(if selected {
                        theme::on_accent()
                    } else {
                        theme::accent()
                    })
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_BODY))
                        .line_height(px(18.))
                        .font_weight(if unread {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(ink)
                        .child(who),
                )
                .when(summary.thread_count > 1, |d| {
                    d.child(
                        div()
                            .px(px(5.))
                            .rounded_full()
                            .bg(if selected {
                                theme::on_accent().opacity(0.2)
                            } else {
                                content(0.08)
                            })
                            .text_size(px(theme::TEXT_CAPTION))
                            .text_color(muted)
                            .child(summary.thread_count.to_string()),
                    )
                })
                .when(summary.has_attachments, |d| {
                    d.child(theme::icon("paperclip", 12.).text_color(muted))
                })
                .when(summary.flags.flagged, |d| {
                    d.child(theme::icon("star-filled", 12.).text_color(if selected {
                        theme::on_accent()
                    } else {
                        theme::tint_yellow()
                    }))
                })
                .children(account.map(|color| div().size(px(6.)).rounded_full().bg(color)))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(muted)
                        .child(format::short_date(summary.date, now)),
                ),
        )
        .child(
            div()
                .truncate()
                .text_size(px(theme::TEXT_BODY))
                .line_height(px(18.))
                .font_weight(if unread {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(ink)
                .child(subject),
        )
        .when(lines > 0, |d| {
            d.child(
                div()
                    .text_size(px(theme::TEXT_SMALL))
                    .line_height(px(16.))
                    .max_h(px(16. * lines as f32))
                    .overflow_hidden()
                    .text_color(muted)
                    .child(SharedString::from(summary.snippet.clone())),
            )
        })
}

fn draft_row(draft: &Draft, selected: bool) -> impl IntoElement {
    let ink = if selected {
        theme::on_accent()
    } else {
        content(1.)
    };
    let to: Vec<String> = draft.to.iter().map(|a| a.display().to_string()).collect();
    frame(selected)
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .text_color(if selected { ink } else { theme::danger() })
                        .text_size(px(theme::TEXT_BODY))
                        .child("Draft"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(ink)
                        .text_size(px(theme::TEXT_BODY))
                        .child(if to.is_empty() {
                            "No recipients".to_string()
                        } else {
                            to.join(", ")
                        }),
                ),
        )
        .child(
            div()
                .truncate()
                .text_size(px(theme::TEXT_BODY))
                .text_color(ink)
                .child(if draft.subject.trim().is_empty() {
                    "No Subject".to_string()
                } else {
                    draft.subject.clone()
                }),
        )
        .child(muted_line(
            draft
                .body
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .to_string(),
            selected,
        ))
}
