//! The menu a right click on a message opens: the same commands as the
//! Message menu and the toolbar, for the messages under the pointer.

use crate::commands::*;
use crate::theme::{self, content};
use crate::window::{MailWindow, Rows};
use gpui::{
    Action, AnyElement, Context, MouseButton, Pixels, Point, Window, anchored, deferred, div,
    prelude::*, px,
};

/// One entry: its label, icon and the command it runs. None draws a line.
type Entry = Option<(&'static str, &'static str, Box<dyn Action>)>;

impl MailWindow {
    /// Opens the menu at `at` for the row at `index`, selecting the row
    /// first unless it's already among the selected ones.
    pub fn open_row_menu(
        &mut self,
        index: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Rows::Mail(rows) = &self.rows else {
            return;
        };
        let Some(id) = rows.get(index).map(|r| r.id) else {
            return;
        };
        if !self.selected.contains(&id) {
            self.choose(index, false, false, window, cx);
        }
        window.focus(&self.focus, cx);
        self.row_menu = Some(at);
        cx.notify();
    }

    fn row_menu_entries(&self) -> Vec<Entry> {
        let Rows::Mail(rows) = &self.rows else {
            return Vec::new();
        };
        let chosen: Vec<_> = rows
            .iter()
            .filter(|r| self.selected.contains(&r.id))
            .collect();
        let all_read = chosen.iter().all(|r| r.flags.seen);
        let all_starred = !chosen.is_empty() && chosen.iter().all(|r| r.flags.flagged);
        let one = chosen.len() == 1;
        let mut entries: Vec<Entry> = Vec::new();
        if one {
            entries.push(Some((
                "Open in New Window",
                "external-link",
                Box::new(OpenInNewWindow),
            )));
            entries.push(None);
            entries.push(Some(("Reply", "reply", Box::new(Reply))));
            entries.push(Some(("Reply All", "reply-all", Box::new(ReplyAll))));
            entries.push(Some(("Forward", "forward", Box::new(Forward))));
            entries.push(None);
        }
        entries.push(Some((
            if all_read {
                "Mark as Unread"
            } else {
                "Mark as Read"
            },
            if all_read { "unread" } else { "mail-open" },
            Box::new(ToggleRead),
        )));
        entries.push(Some((
            if all_starred { "Unstar" } else { "Star" },
            "star",
            Box::new(ToggleStar),
        )));
        entries.push(Some((
            "Snooze Until Tomorrow",
            "snooze",
            Box::new(SnoozeTomorrow),
        )));
        entries.push(Some(("Mute Conversation", "bell-off", Box::new(Mute))));
        entries.push(None);
        entries.push(Some(("Archive", "archive", Box::new(Archive))));
        entries.push(Some(("Move to Junk", "junk", Box::new(MarkJunk))));
        entries.push(Some(("Move to Trash", "trash", Box::new(Trash))));
        entries
    }

    /// The open menu, over everything, with a catcher that closes it on a
    /// click elsewhere.
    pub(crate) fn row_menu_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let at = self.row_menu?;
        let entries = self.row_menu_entries();
        let menu = theme::floating(theme::Elevation::Popover)
            .id("row-menu")
            .w(px(220.))
            .p_1()
            .flex()
            .flex_col()
            .text_size(px(theme::TEXT_BODY))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .children(entries.into_iter().enumerate().map(|(index, entry)| {
                match entry {
                    None => div()
                        .my_1()
                        .mx_2()
                        .h(px(1.))
                        .bg(content(0.1))
                        .into_any_element(),
                    Some((label, icon, action)) => theme::row_slot(("row-menu", index))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.row_menu = None;
                            window.focus(&this.focus, cx);
                            window.dispatch_action(action.boxed_clone(), cx);
                            cx.notify();
                        }))
                        .child(
                            theme::row(false)
                                .child(theme::icon(icon, 14.).text_color(theme::row_muted(false)))
                                .child(label),
                        )
                        .into_any_element(),
                }
            }));
        Some(
            deferred(
                div()
                    .id("row-menu-catcher")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.row_menu = None;
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            this.row_menu = None;
                            cx.notify();
                        }),
                    )
                    .child(anchored().position(at).snap_to_window().child(menu)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}
