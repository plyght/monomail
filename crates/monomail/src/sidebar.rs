//! The sidebar: every account's mail together first, then each account's
//! own mailboxes and labels.

use crate::theme::{self, content};
use crate::traffic_lights::{self, Side};
use crate::window::{MailWindow, Place};
use gpui::{
    Context, FontWeight, Hsla, MouseButton, SharedString, Window, div, prelude::*, px, rgb,
};
use monomail_core::model::{Mailbox, Role};
use monomail_core::sync::Status;

/// What a mailbox's row shows beside its name.
fn icon_for(role: Role, is_label: bool) -> &'static str {
    match role {
        Role::Inbox => "inbox",
        Role::Sent => "send",
        Role::Drafts => "drafts",
        Role::Archive | Role::All => "archive",
        Role::Junk => "junk",
        Role::Trash => "trash",
        Role::Starred => "star",
        Role::Important => "bell",
        Role::Custom if is_label => "tag",
        Role::Custom => "folder-01",
    }
}

impl MailWindow {
    pub(crate) fn sidebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let unified = [
            (
                Place::Unified(Role::Inbox),
                "Inbox",
                "inbox",
                self.unread_in(Role::Inbox),
            ),
            (Place::Starred, "Starred", "star", 0),
            (Place::Snoozed, "Snoozed", "snooze", 0),
            (Place::Drafts, "Drafts", "drafts", self.drafts_count as u32),
            (Place::Unified(Role::Sent), "Sent", "send", 0),
            (Place::Unified(Role::Archive), "Archive", "archive", 0),
            (
                Place::Unified(Role::Junk),
                "Junk",
                "junk",
                self.unread_in(Role::Junk),
            ),
            (Place::Unified(Role::Trash), "Trash", "trash", 0),
        ];
        let mut rows = div().flex().flex_col();
        for (place, name, icon, count) in unified {
            let active = self.place == place;
            rows = rows.child(self.sidebar_row(
                SharedString::from(format!("unified-{name}")),
                name.into(),
                icon,
                None,
                count,
                active,
                0,
                place,
                cx,
            ));
        }
        if self.outbox_count > 0 {
            let active = self.place == Place::Outbox;
            rows = rows.child(self.sidebar_row(
                "outbox".into(),
                "Outbox".into(),
                "clock",
                None,
                self.outbox_count as u32,
                active,
                0,
                Place::Outbox,
                cx,
            ));
        }
        let mut accounts = div().flex().flex_col();
        for account in self.accounts.clone() {
            let folded = self.folded.contains(&account.id);
            let status = self.statuses.get(&account.id).cloned();
            let id = account.id.clone();
            accounts =
                accounts.child(
                    div()
                        .id(SharedString::from(format!("account-{}", account.id)))
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            theme::section_line()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .child(
                                    div().size(px(8.)).rounded_full().flex_shrink_0().bg(
                                        account_color(account.color.as_deref(), &account.email),
                                    ),
                                )
                                .child(div().truncate().child(account.label.clone()))
                                .children(status_mark(status.as_ref())),
                        )
                        .child(div().mt_2().mr_1().child(theme::icon(
                            if folded {
                                "chevron-right"
                            } else {
                                "chevron-down-hi"
                            },
                            12.,
                        )))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.folded.remove(&id) {
                                this.folded.insert(id.clone());
                            }
                            cx.notify();
                        })),
                );
            if folded {
                continue;
            }
            let boxes: Vec<Mailbox> = self
                .mailboxes
                .iter()
                .filter(|m| m.account == account.id)
                .cloned()
                .collect();
            for mailbox in boxes {
                let depth = if mailbox.role == Role::Custom {
                    mailbox.path.matches(['/', '.']).count().min(4)
                } else {
                    0
                };
                let place = Place::Mailbox(mailbox.id);
                let active = self.place == place;
                let count = if matches!(
                    mailbox.role,
                    Role::Sent | Role::Trash | Role::Drafts | Role::All | Role::Archive
                ) {
                    0
                } else {
                    mailbox.unread
                };
                accounts = accounts.child(self.sidebar_row(
                    SharedString::from(format!("mailbox-{}", mailbox.id)),
                    mailbox.title().to_string().into(),
                    icon_for(mailbox.role, mailbox.is_label),
                    mailbox.color.as_deref().and_then(parse_color),
                    count,
                    active,
                    depth,
                    place,
                    cx,
                ));
            }
        }
        let busy = self.busy();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                crate::theme::drag_area()
                    .h(px(theme::TITLE_BAR_HEIGHT))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .pl(px(traffic_lights::REACH + 8.))
                    .pr_2()
                    .children(traffic_lights::buttons(Side::Left, window, cx).map(|b| b.mr_2()))
                    .child(div().flex_1())
                    .child(theme::tip_below(
                        theme::icon_button(
                            "sync",
                            "Get New Mail",
                            if busy { "rotate-cw" } else { "rotate-ccw" },
                            true,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.mail.sync_now(None);
                            cx.notify();
                        })),
                        "Get New Mail",
                    ))
                    .child(theme::tip_below(
                        theme::icon_button("compose", "New Message", "compose", true)
                            .on_click(cx.listener(|this, _, window, cx| this.compose(window, cx))),
                        "New Message",
                    )),
            )
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .pb_2()
                    .child(theme::section_label("Mailboxes"))
                    .child(rows)
                    .child(accounts),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .h(px(36.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        theme::icon_button("settings", "Settings", "settings", true).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.open_settings(false, window, cx)
                            }),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::TEXT_CAPTION))
                            .text_color(content(0.5))
                            .child(self.sync_line()),
                    ),
            )
    }

    /// What the sidebar's foot says about syncing.
    fn sync_line(&self) -> String {
        if self.accounts.is_empty() {
            return "No accounts".into();
        }
        let offline = self
            .statuses
            .values()
            .find(|s| matches!(s, Status::Offline(_) | Status::SignedOut(_)));
        match offline {
            Some(Status::SignedOut(_)) => "Sign in again in Settings".into(),
            Some(Status::Offline(_)) => "Offline".into(),
            _ if self.busy() => "Checking for mail…".into(),
            _ => "Up to date".into(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sidebar_row(
        &self,
        id: SharedString,
        name: SharedString,
        icon: &'static str,
        tint: Option<Hsla>,
        count: u32,
        active: bool,
        depth: usize,
        place: Place,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        theme::row_slot(id)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| this.go(place.clone(), window, cx)))
            .child(
                div()
                    .h(px(theme::SIDEBAR_ROW_HEIGHT))
                    .pl(px(8. + 14. * depth as f32))
                    .pr_2()
                    .rounded(px(theme::RADIUS_ROW))
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(theme::TEXT_BODY))
                    .map(|d| {
                        if active {
                            d.bg(content(0.1)).font_weight(FontWeight::MEDIUM)
                        } else {
                            d.group_hover(theme::ROW_GROUP, |s| s.bg(content(0.06)))
                        }
                    })
                    .child(theme::icon(icon, 16.).text_color(tint.unwrap_or(if active {
                        theme::accent()
                    } else {
                        content(0.6)
                    })))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .when(count > 0, |d| {
                        d.child(
                            div()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(content(0.55))
                                .child(count.to_string()),
                        )
                    }),
            )
    }
}

fn status_mark(status: Option<&Status>) -> Option<impl IntoElement> {
    let (icon, tip) = match status? {
        Status::Offline(e) | Status::SignedOut(e) => ("cloud-alert", e.clone()),
        _ => return None,
    };
    Some(
        div()
            .flex_shrink_0()
            .child(theme::icon(icon, 12.).text_color(theme::danger()))
            .id(SharedString::from(format!("status-{tip}")))
            .tooltip(move |_, cx| cx.new(|_| TextTip(tip.clone().into())).into()),
    )
}

struct TextTip(SharedString);

impl Render for TextTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        theme::floating(theme::Elevation::Popover)
            .px_2()
            .py_1()
            .max_w(px(320.))
            .text_size(px(theme::TEXT_SMALL))
            .child(div().relative().child(self.0.clone()))
    }
}

/// `#rrggbb` as a color.
pub(crate) fn parse_color(hex: &str) -> Option<Hsla> {
    let hex = hex.trim().trim_start_matches('#');
    (hex.len() == 6)
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
        .map(|v| rgb(v).into())
}

/// An account's dot: its own color, or one from its address.
pub(crate) fn account_color(color: Option<&str>, email: &str) -> Hsla {
    color
        .and_then(parse_color)
        .unwrap_or_else(|| gpui::hsla(crate::format::avatar_hue(email), 0.6, 0.55, 1.))
}
