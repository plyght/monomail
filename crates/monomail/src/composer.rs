//! Writing a message: a card over the window's corner, as Gmail has it,
//! saved as a draft while it's written and sent after the Undo Send delay.

use crate::commands::{AddAttachment, CloseComposer, Send, SendLater, ShowCc};
use crate::format;
use crate::text_field::{self, TextField};
use crate::theme::{self, ButtonLook, content};
use gpui::{
    Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, PathPromptOptions, Task,
    Window, div, prelude::*, px,
};
use monomail_core::accounts::Account;
use monomail_core::compose::{self, Draft, Kind};
use monomail_core::model::Address;
use monomail_core::service::{Mail, When};
use monomail_core::store::Contact;
use std::sync::Arc;
use std::time::Duration;

pub enum ComposerEvent {
    /// The message is in the outbox; `delayed` is Undo Send's wait rather
    /// than a time chosen.
    Queued {
        outbox: i64,
        subject: String,
        delayed: bool,
    },
    Closed,
    Problem(String),
    /// Asked to go on in a window of its own, with the draft as it stands,
    /// saved.
    PopOut(Box<Draft>),
}

impl EventEmitter<ComposerEvent> for Composer {}

pub struct Composer {
    focus: FocusHandle,
    mail: Arc<Mail>,
    accounts: Vec<Account>,
    draft: Draft,
    to: Entity<TextField>,
    cc: Entity<TextField>,
    bcc: Entity<TextField>,
    subject: Entity<TextField>,
    body: Entity<TextField>,
    show_cc: bool,
    /// People matching the address being typed, and which field it's in.
    suggestions: Vec<Contact>,
    suggesting_in: Option<Field>,
    choosing_time: bool,
    /// Asked once whether the attachment it mentions was forgotten.
    warned_attachment: bool,
    expanded: bool,
    /// In a window of its own, which it fills.
    pub popped: bool,
    saving: Option<Task<()>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    To,
    Cc,
    Bcc,
}

const SAVE_AFTER: Duration = Duration::from_millis(800);

fn join(addresses: &[Address]) -> String {
    addresses
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

impl Focusable for Composer {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Composer {
    pub fn new(
        mail: Arc<Mail>,
        accounts: Vec<Account>,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = |label: &'static str, text: String, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut field = TextField::new(label, "", cx).with_font_size(theme::TEXT_BODY);
                let end = text.len();
                field.set_text(&text, end..end, cx);
                field
            })
        };
        let to = field("To", join(&draft.to), cx);
        let cc = field("Cc", join(&draft.cc), cx);
        let bcc = field("Bcc", join(&draft.bcc), cx);
        let subject = field("Subject", draft.subject.clone(), cx);
        let body = cx.new(|cx| {
            let mut field = TextField::new("Message", "", cx)
                .with_rows(16)
                .with_font_size(theme::TEXT_BODY);
            field.set_text(&draft.body, 0..0, cx);
            field
        });
        for (entity, which) in [
            (&to, Some(Field::To)),
            (&cc, Some(Field::Cc)),
            (&bcc, Some(Field::Bcc)),
            (&subject, None),
            (&body, None),
        ] {
            cx.subscribe_in(
                entity,
                window,
                move |this, _, _: &text_field::Changed, _, cx| {
                    this.changed(which, cx);
                },
            )
            .detach();
        }
        let show_cc = !draft.cc.is_empty() || !draft.bcc.is_empty();
        Self {
            focus: cx.focus_handle(),
            mail,
            accounts,
            draft,
            to,
            cc,
            bcc,
            subject,
            body,
            show_cc,
            suggestions: Vec::new(),
            suggesting_in: None,
            choosing_time: false,
            warned_attachment: false,
            expanded: false,
            popped: false,
            saving: None,
        }
    }

    /// The keys go where writing starts: To when it's empty, else the body.
    pub fn focus_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = if self.draft.to.is_empty() {
            &self.to
        } else {
            &self.body
        };
        let handle = target.focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn field(&self, which: Field) -> &Entity<TextField> {
        match which {
            Field::To => &self.to,
            Field::Cc => &self.cc,
            Field::Bcc => &self.bcc,
        }
    }

    /// Reads the fields into the draft.
    fn gather(&mut self, cx: &mut Context<Self>) {
        self.draft.to = Address::parse_list(self.to.read(cx).text());
        self.draft.cc = Address::parse_list(self.cc.read(cx).text());
        self.draft.bcc = Address::parse_list(self.bcc.read(cx).text());
        self.draft.subject = self.subject.read(cx).text().to_string();
        self.draft.body = self.body.read(cx).text().to_string();
    }

    fn changed(&mut self, which: Option<Field>, cx: &mut Context<Self>) {
        self.gather(cx);
        // The address being typed is the text after the last comma.
        self.suggestions.clear();
        self.suggesting_in = None;
        if let Some(which) = which {
            let text = self.field(which).read(cx).text().to_string();
            let typing = text.rsplit(',').next().unwrap_or("").trim().to_string();
            if typing.len() >= 2 && !typing.contains('<') {
                let found = self.mail.contacts(&typing, 5).unwrap_or_default();
                let chosen: Vec<String> = Address::parse_list(&text)
                    .into_iter()
                    .map(|a| a.email)
                    .collect();
                self.suggestions = found
                    .into_iter()
                    .filter(|c| !chosen.contains(&c.email) || c.email.starts_with(&typing))
                    .collect();
                if !self.suggestions.is_empty() {
                    self.suggesting_in = Some(which);
                }
            }
        }
        self.save_soon(cx);
        cx.notify();
    }

    fn complete(&mut self, contact: Contact, window: &mut Window, cx: &mut Context<Self>) {
        let Some(which) = self.suggesting_in else {
            return;
        };
        let field = self.field(which).clone();
        let text = field.read(cx).text().to_string();
        let kept = match text.rfind(',') {
            Some(at) => format!("{}, ", text[..at].trim_end()),
            None => String::new(),
        };
        let address = Address::new(contact.name.as_deref(), &contact.email);
        let new = format!("{kept}{address}, ");
        let end = new.len();
        field.update(cx, |field, cx| field.set_text(&new, end..end, cx));
        self.suggestions.clear();
        self.suggesting_in = None;
        window.focus(&field.focus_handle(cx), cx);
        cx.notify();
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        let timer = cx.background_executor().timer(SAVE_AFTER);
        self.saving = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, _| this.save());
        }));
    }

    fn save(&mut self) {
        if let Ok(id) = self.mail.save_draft(&self.draft) {
            self.draft.id = Some(id);
        }
    }

    fn send(&mut self, when: When, cx: &mut Context<Self>) {
        self.gather(cx);
        if let Some(problem) = self.draft.problem() {
            cx.emit(ComposerEvent::Problem(problem));
            return;
        }
        if self.draft.forgot_attachment() && !self.warned_attachment {
            self.warned_attachment = true;
            cx.emit(ComposerEvent::Problem(
                "It mentions an attachment, but none is attached. Send again to send it anyway."
                    .into(),
            ));
            return;
        }
        self.saving = None;
        match self.mail.send(&self.draft, when) {
            Ok(outbox) => cx.emit(ComposerEvent::Queued {
                outbox,
                subject: self.draft.subject.clone(),
                delayed: when == When::Now,
            }),
            Err(e) => cx.emit(ComposerEvent::Problem(e.message)),
        }
    }

    /// Saves the draft and asks to go on in a window of its own.
    fn pop_out(&mut self, cx: &mut Context<Self>) {
        self.gather(cx);
        self.saving = None;
        self.save();
        cx.emit(ComposerEvent::PopOut(Box::new(self.draft.clone())));
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.gather(cx);
        self.saving = None;
        let empty = self.draft.to.is_empty()
            && self.draft.subject.trim().is_empty()
            && self.draft.attachments.is_empty()
            && self.draft.body.trim() == Draft::new(&self.account()).body.trim();
        if empty {
            if let Some(id) = self.draft.id {
                let _ = self.mail.discard_draft(id);
            }
        } else {
            self.save();
        }
        cx.emit(ComposerEvent::Closed);
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        self.saving = None;
        if let Some(id) = self.draft.id {
            let _ = self.mail.discard_draft(id);
        }
        cx.emit(ComposerEvent::Closed);
    }

    fn account(&self) -> Account {
        self.accounts
            .iter()
            .find(|a| a.id == self.draft.account)
            .cloned()
            .unwrap_or_else(|| {
                self.accounts
                    .first()
                    .cloned()
                    .expect("a composer has an account")
            })
    }

    /// Steps the From address through every account's identities.
    fn next_from(&mut self, cx: &mut Context<Self>) {
        let all: Vec<(Account, Address)> = self
            .accounts
            .iter()
            .flat_map(|a| a.identities().into_iter().map(move |i| (a.clone(), i)))
            .collect();
        if all.len() < 2 {
            return;
        }
        let at = all
            .iter()
            .position(|(a, i)| a.id == self.draft.account && i.email == self.draft.from.email)
            .unwrap_or(0);
        let (account, from) = all[(at + 1) % all.len()].clone();
        // Replying keeps the conversation's account; a new message may move.
        if self.draft.kind != Kind::New && account.id != self.draft.account {
            return;
        }
        self.draft.account = account.id;
        self.draft.from = from;
        self.save_soon(cx);
        cx.notify();
    }

    fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                for path in paths {
                    match compose::attach_file(path) {
                        Ok(attachment) => this.draft.attachments.push(attachment),
                        Err(e) => cx.emit(ComposerEvent::Problem(e.message)),
                    }
                }
                this.save_soon(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn title(&self) -> String {
        let subject = self.draft.subject.trim();
        if !subject.is_empty() {
            return subject.to_string();
        }
        match self.draft.kind {
            Kind::New => "New Message",
            Kind::Reply | Kind::ReplyAll => "Reply",
            Kind::Forward => "Forward",
        }
        .into()
    }
}

/// A labelled line of the header: To, Cc, Subject.
fn line(label: &'static str, field: Entity<TextField>) -> gpui::Div {
    div()
        .h(px(34.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(content(0.08))
        .child(
            div()
                .w(px(56.))
                .flex_shrink_0()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(content(0.5))
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(field))
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let (width, height) = if self.popped {
            (f32::from(viewport.width), f32::from(viewport.height))
        } else if self.expanded {
            (
                f32::from(viewport.width) - 120.,
                f32::from(viewport.height) - 80.,
            )
        } else {
            (
                560f32.min(f32::from(viewport.width) - 32.),
                600f32.min(f32::from(viewport.height) - 32.),
            )
        };
        let several_identities = self
            .accounts
            .iter()
            .map(|a| a.identities().len())
            .sum::<usize>()
            > 1;
        let from = self.draft.from.to_string();
        let attachments = self.draft.attachments.clone();
        let suggestions = self.suggestions.clone();
        let now = monomail_core::now();
        let popped = self.popped;
        let card = if popped {
            div().bg(theme::pane_fill())
        } else {
            theme::floating(theme::Elevation::Sheet)
        }
        .w(px(width))
        .h(px(height))
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            // In its own window the header is the title bar.
            if popped { theme::drag_area() } else { div() }
                .relative()
                .h(px(if popped { theme::TITLE_BAR_HEIGHT } else { 40. }))
                .flex_shrink_0()
                .px_4()
                .flex()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(content(0.08))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_TITLE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(self.title()),
                )
                .when(popped, |d| d.pl(px(78.)))
                .when(!popped, |d| {
                    d.child(
                        theme::icon_button("pop-out", "Open in New Window", "external-link", true)
                            .on_click(cx.listener(|this, _, _, cx| this.pop_out(cx))),
                    )
                    .child(
                        theme::icon_button(
                            "expand",
                            if self.expanded { "Smaller" } else { "Larger" },
                            "app-window",
                            true,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.expanded = !this.expanded;
                            cx.notify();
                        })),
                    )
                })
                .child(
                    theme::icon_button("close-composer", "Close", "cancel-01", true)
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                ),
        )
        .child(
            div()
                .relative()
                .px_4()
                .flex()
                .flex_col()
                .when(several_identities, |d| {
                    d.child(
                        div()
                            .id("from")
                            .h(px(34.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .border_b_1()
                            .border_color(content(0.08))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.next_from(cx)))
                            .child(
                                div()
                                    .w(px(56.))
                                    .text_size(px(theme::TEXT_SMALL))
                                    .text_color(content(0.5))
                                    .child("From"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .text_size(px(theme::TEXT_BODY))
                                    .child(from),
                            )
                            .child(theme::icon("chevron-down-hi", 12.)),
                    )
                })
                .child(line("To", self.to.clone()).when(!self.show_cc, |d| {
                    d.child(
                        theme::text_button("show-cc", "Cc Bcc", ButtonLook::Ghost).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.show_cc = true;
                                cx.notify();
                            }),
                        ),
                    )
                }))
                .when(self.show_cc, |d| {
                    d.child(line("Cc", self.cc.clone()))
                        .child(line("Bcc", self.bcc.clone()))
                })
                .child(line("Subject", self.subject.clone())),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .px_4()
                .py_2()
                .child(self.body.clone()),
        )
        .when(!attachments.is_empty(), |d| {
            d.child(
                div()
                    .relative()
                    .px_4()
                    .pb_2()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(
                        attachments
                            .into_iter()
                            .enumerate()
                            .map(|(index, attachment)| {
                                div()
                                    .h(px(26.))
                                    .pl_2()
                                    .pr_1()
                                    .rounded_full()
                                    .bg(content(0.08))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .text_size(px(theme::TEXT_SMALL))
                                    .child(theme::icon("paperclip", 12.))
                                    .child(div().max_w(px(180.)).truncate().child(attachment.name))
                                    .child(
                                        div()
                                            .text_color(content(0.5))
                                            .child(format::size(attachment.size)),
                                    )
                                    .child(
                                        theme::row_icon_button(
                                            ("remove-attachment", index),
                                            "Remove",
                                            "cancel-01",
                                            content(0.55),
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                if index < this.draft.attachments.len() {
                                                    this.draft.attachments.remove(index);
                                                }
                                                this.save_soon(cx);
                                                cx.notify();
                                            }),
                                        ),
                                    )
                            }),
                    ),
            )
        })
        .child(
            div()
                .relative()
                .h(px(52.))
                .flex_shrink_0()
                .px_4()
                .flex()
                .items_center()
                .gap_2()
                .border_t_1()
                .border_color(content(0.08))
                .child(
                    theme::text_button("send", "Send", ButtonLook::Primary)
                        .on_click(cx.listener(|this, _, _, cx| this.send(When::Now, cx))),
                )
                .child(theme::tip(
                    theme::icon_button("send-later", "Send Later", "clock", true).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.choosing_time = !this.choosing_time;
                            cx.notify();
                        }),
                    ),
                    "Send Later",
                ))
                .child(theme::tip(
                    theme::icon_button("attach", "Attach Files", "paperclip", true)
                        .on_click(cx.listener(|this, _, window, cx| this.attach(window, cx))),
                    "Attach Files",
                ))
                .child(div().flex_1())
                .child(theme::tip(
                    theme::icon_button("discard", "Discard Draft", "trash", true)
                        .on_click(cx.listener(|this, _, _, cx| this.discard(cx))),
                    "Discard Draft",
                )),
        );
        let picker = self.choosing_time.then(|| {
            let choices = [
                ("Tomorrow morning", format::tomorrow_morning(now)),
                ("In an hour", now + 3600),
                ("Monday morning", format::next_week(now)),
            ];
            theme::floating(theme::Elevation::Popover)
                .absolute()
                .bottom(px(56.))
                .left(px(60.))
                .w(px(260.))
                .child(
                    theme::inset_rows(div().relative().flex().flex_col()).children(
                        choices.into_iter().enumerate().map(|(index, (label, at))| {
                            theme::row_slot(("when", index))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.choosing_time = false;
                                    this.send(When::At { at }, cx);
                                }))
                                .child(
                                    theme::row(false).child(div().flex_1().child(label)).child(
                                        div()
                                            .text_color(content(0.5))
                                            .text_size(px(theme::TEXT_SMALL))
                                            .child(format::short_date(at, now - 86_400 * 7)),
                                    ),
                                )
                        }),
                    ),
                )
        });
        let suggestions_view = (!suggestions.is_empty()).then(|| {
            let top = 40.
                + if several_identities { 34. } else { 0. }
                + 34.
                    * match self.suggesting_in {
                        Some(Field::To) | None => 1.,
                        Some(Field::Cc) => 2.,
                        Some(Field::Bcc) => 3.,
                    };
            theme::floating(theme::Elevation::Popover)
                .absolute()
                .top(px(top))
                .left(px(72.))
                .w(px(340.))
                .child(
                    theme::inset_rows(div().relative().flex().flex_col()).children(
                        suggestions.into_iter().enumerate().map(|(index, contact)| {
                            let shown = contact.clone();
                            theme::row_slot(("suggestion", index))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.complete(contact.clone(), window, cx)
                                }))
                                .child(
                                    theme::row(index == 0)
                                        .child(
                                            div().flex_1().truncate().child(
                                                shown
                                                    .name
                                                    .clone()
                                                    .unwrap_or_else(|| shown.email.clone()),
                                            ),
                                        )
                                        .when(shown.name.is_some(), |d| {
                                            d.child(
                                                div()
                                                    .text_size(px(theme::TEXT_SMALL))
                                                    .text_color(theme::row_muted(index == 0))
                                                    .child(shown.email),
                                            )
                                        }),
                                )
                        }),
                    ),
                )
        });
        div()
            .id("composer")
            .key_context("Composer")
            .track_focus(&self.focus)
            .when(!popped, |d| {
                d.absolute()
                    .bottom(px(16.))
                    .right(px(16.))
                    .when(self.expanded, |d| {
                        d.top(px(40.)).left(px(60.)).right(px(60.))
                    })
            })
            .when(popped, |d| d.size_full())
            .on_action(cx.listener(|this, _: &Send, _, cx| this.send(When::Now, cx)))
            .on_action(cx.listener(|this, _: &SendLater, _, cx| {
                this.choosing_time = true;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CloseComposer, _, cx| {
                if this.choosing_time || !this.suggestions.is_empty() {
                    this.choosing_time = false;
                    this.suggestions.clear();
                    cx.notify();
                } else {
                    this.close(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &AddAttachment, window, cx| this.attach(window, cx)))
            .on_action(cx.listener(|this, _: &ShowCc, _, cx| {
                this.show_cc = true;
                cx.notify();
            }))
            .map(|d| {
                if popped {
                    d.child(card)
                } else {
                    d.child(crate::motion::rise_in(card, "composer-in"))
                }
            })
            .children(picker)
            .children(suggestions_view)
    }
}
