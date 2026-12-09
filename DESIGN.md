# Design

Monomail looks like Monodrive, and takes its toolkit whole: `theme.rs`,
`palettes.rs`, `motion.rs`, `text_field.rs`, `native_view.rs` and
`traffic_lights.rs`. Change those only to keep them in step with Monodrive,
and follow Monodrive's `DESIGN.md` for anything this file doesn't cover.

## Tokens

- **Ink.** Text and lines are `theme::content(alpha)`, the content color at
  an opacity, never a fixed grey. Body text is full ink, secondary text 0.5
  to 0.6, hints and empty states 0.4.
- **Accent.** `theme::accent()` marks the selection, primary buttons, unread
  dots and links. Text on it is `theme::on_accent()`.
- **Shapes.** Rows are rounded `RADIUS_ROW` (8 pt). Cards, the reader, the
  composer and sheets are rounded `RADIUS_CARD` (14 pt).
- **Sizes.** The title bar is 40 pt, sidebar rows 32 pt and chrome buttons
  24 pt.
- **Color by account.** Each account has a color: the sidebar's dot, and a
  dot beside each row's date in unified views.

## The window

Three columns, each resizable from its edge:

1. **The sidebar** (228 pt; Toggle Sidebar hides it). Unified mailboxes
   come first, then one foldable section per account, with folders indented
   by depth. Unread counts sit right-aligned in secondary ink. The footer
   holds Settings and the sync status.
2. **The list** (380 pt). It has a title with a count, a pill search field,
   then rows. A mail row has the sender, then the subject, then up to two
   lines of preview, as Settings sets. Unread rows have a leading accent dot
   and a heavier sender. Attachment, star and thread-count marks sit before
   the date.
3. **The reader.** It sits on a darker card, with the toolbar on top:
   Archive, Trash, Junk, Read, Star and Snooze on the left; Reply, Reply All
   and Forward on the right. A conversation is a column of message cards:
   the newest and unread ones open, the rest folded to one line. Banners for
   remote content, invitations and unsubscribing sit between a card's header
   and its body.

The composer floats at the bottom right of the reader, and expands to fill
it. Settings is a sheet over the window, with its pages listed on the left.
Toasts sit centered at the bottom, with Undo where it applies.

## States

Every state has a picture in `cargo run -p monomail --example snapshot`.
Add one when you add a state, and look at it in both dark and light before
calling the work done.
