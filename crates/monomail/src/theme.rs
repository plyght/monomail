//! Monocode's appearance tokens: a glass shell with content ink drawn at
//! varying alpha instead of fixed greys. [`configure`] sets them from the
//! preferences before each frame; views read them through these functions.

use crate::palettes::{self, Syntax};
use crate::preferences::{Preferences, Theme};
use gpui::{
    AbsoluteLength, BorderStyle, Bounds, BoxShadow, Context, Corners, Div, Edges, ElementId,
    FocusHandle, FontWeight, Hsla, MouseButton, PathBuilder, Pixels, Role, SharedString, Stateful,
    Svg, Window, WindowBackgroundAppearance, WindowControlArea, canvas, div, point, prelude::*, px,
    rgb, svg,
};
use std::cell::Cell;
use std::rc::Rc;

pub const UI_FONT: &str = ".SystemUIFont";
pub const MONO_FONT: &str = "Menlo";

// The scales DESIGN.md describes; scripts/check-design holds views to them.
pub const RADIUS_THUMB: f32 = 4.;
pub const RADIUS_ROW: f32 = 8.;
pub const RADIUS_CARD: f32 = 14.;
/// How far a card's rows sit inside its edge, on every side, so their
/// corners run parallel to its own.
pub const CARD_INSET: f32 = RADIUS_CARD - RADIUS_ROW;
/// The padding that puts rows `CARD_INSET` from a card's outer edge, inside
/// its 1 pt border.
pub const CARD_PADDING: f32 = CARD_INSET - 1.;
/// The padding that puts text that isn't in a row, such as a card's header
/// or footer, where its rows' text starts: past their own 8 pt padding.
pub const CARD_TEXT_PADDING: f32 = CARD_PADDING + 8.;

pub const TEXT_CAPTION: f32 = 11.;
pub const TEXT_SMALL: f32 = 12.;
pub const TEXT_BODY: f32 = 13.;
pub const TEXT_TITLE: f32 = 14.;
/// The Overview's one figure, the only text larger than a title.
pub const TEXT_DISPLAY: f32 = 22.;

pub const TITLE_BAR_HEIGHT: f32 = 40.;
pub const ROW_HEIGHT: f32 = 28.;
/// A row with a muted line under its title.
pub const TALL_ROW_HEIGHT: f32 = 40.;
pub const SIDEBAR_ROW_HEIGHT: f32 = 32.;
/// Under each stacked row, so highlights never touch.
pub const ROW_GAP: f32 = 2.;
/// The group a [`row_slot`] hovers its row through.
pub const ROW_GROUP: &str = "row";
pub const PATH_BAR_HEIGHT: f32 = 28.;
/// From a pane's edges to the text and controls in its bars and rows.
pub const PANE_INSET: f32 = 16.;
/// The side padding of a path crumb, so a crumb's text can sit on the inset.
pub const CRUMB_INSET: f32 = 4.;
pub const BUTTON_HEIGHT: f32 = 24.;
pub const FIELD_HEIGHT: f32 = 28.;

#[derive(Clone, Copy, PartialEq)]
struct Tokens {
    light: bool,
    ink: Hsla,
    accent: Hsla,
    shell: Hsla,
    pane: Hsla,
    syntax: [u32; 11],
}

thread_local! {
    static TOKENS: Cell<Option<Tokens>> = const { Cell::new(None) };
}

fn tokens() -> Tokens {
    TOKENS
        .get()
        .unwrap_or_else(|| derive(&Preferences::default(), false, true))
}

fn derive(p: &Preferences, system_light: bool, blurs: bool) -> Tokens {
    let light = match p.theme {
        Theme::Light => true,
        Theme::Dark => false,
        Theme::System => system_light,
    };
    let palette = palettes::palette(&p.palette, light);
    // Light themes paint opaque, as Monocode's do, and so does a window no
    // one blurs the background of.
    let glass = !light && blurs;
    let shell = gpui::hsla(
        p.hue.min(360) as f32 / 360.,
        p.saturation.min(100) as f32 / 100.,
        if light {
            0.97
        } else {
            p.dark_lightness.min(30) as f32 / 100.
        },
        if glass {
            p.sidebar_opacity.clamp(15, 100) as f32 / 100.
        } else {
            1.
        },
    );
    // A glass content pane shows the window's tint as it is; a solid one is
    // a deeper dark, or white in light themes.
    let mut pane = shell;
    pane.l = if light { 1. } else { shell.l * 0.45 };
    pane.a = if glass && p.main_pane_glass { 0. } else { 1. };
    Tokens {
        light,
        ink: rgb(palette.content).into(),
        accent: rgb(p.accent.unwrap_or(palette.accent)).into(),
        shell,
        pane,
        syntax: palette.syntax,
    }
}

/// Sets the tokens views paint with. Returns whether the window shows the
/// blurred desktop behind it.
pub fn configure(p: &Preferences, system_light: bool, blurs: bool) -> bool {
    let tokens = derive(p, system_light, blurs);
    TOKENS.set(Some(tokens));
    !tokens.light && blurs
}

pub fn backdrop(glass: bool) -> WindowBackgroundAppearance {
    if glass {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Opaque
    }
}

pub fn is_light() -> bool {
    tokens().light
}

/// The theme's content ink at `alpha`.
pub fn content(alpha: f32) -> Hsla {
    tokens().ink.opacity(alpha)
}

pub fn accent() -> Hsla {
    tokens().accent
}

/// The palette's color for code of this kind.
pub(crate) fn syntax(kind: Syntax) -> Hsla {
    rgb(tokens().syntax[kind as usize]).into()
}

/// Red ink for what failed or can't be undone, at 4.5:1 on the theme's panes.
pub fn danger() -> Hsla {
    rgb(if is_light() { 0xdc2626 } else { 0xff453a }).into()
}

/// What a highlighted destructive row and a Destructive button fill with. The
/// same red in both themes: white on the dark theme's `danger` is under 4.5:1.
pub fn danger_fill() -> Hsla {
    rgb(0xdc2626).into()
}

pub fn on_danger() -> Hsla {
    gpui::white()
}

/// Green ink for what's done.
pub fn success() -> Hsla {
    rgb(if is_light() { 0x059669 } else { 0x10b981 }).into()
}

/// What tints a kind of thing on the Overview, at 3:1 on the theme's panes:
/// its icon, its part of the disk's bar and its row's bar.
pub fn tint_blue() -> Hsla {
    rgb(if is_light() { 0x2563eb } else { 0x60a5fa }).into()
}

pub fn tint_cyan() -> Hsla {
    rgb(if is_light() { 0x0e7490 } else { 0x22d3ee }).into()
}

pub fn tint_green() -> Hsla {
    rgb(if is_light() { 0x15803d } else { 0x4ade80 }).into()
}

pub fn tint_orange() -> Hsla {
    rgb(if is_light() { 0xc2620e } else { 0xf0954f }).into()
}

pub fn tint_purple() -> Hsla {
    rgb(if is_light() { 0x8250df } else { 0xb18cf2 }).into()
}

pub fn tint_pink() -> Hsla {
    rgb(if is_light() { 0xc4307e } else { 0xf07ab0 }).into()
}

pub fn tint_indigo() -> Hsla {
    rgb(if is_light() { 0x4f46e5 } else { 0x818cf8 }).into()
}

pub fn tint_yellow() -> Hsla {
    rgb(if is_light() { 0xa16207 } else { 0xfacc15 }).into()
}

/// Black or white, whichever reads on the accent.
pub fn on_accent() -> Hsla {
    let rgba = accent().to_rgb();
    let linear = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * linear(rgba.r) + 0.7152 * linear(rgba.g) + 0.0722 * linear(rgba.b);
    if luminance > 0.179 {
        gpui::black()
    } else {
        gpui::white()
    }
}

/// The window's surface over the blurred desktop.
pub fn shell_fill() -> Hsla {
    tokens().shell
}

/// A card of content inside the pane, such as a repository on the Worktrees
/// page: opaque, so its text reads the same over any background image.
pub fn card_fill() -> Hsla {
    let Tokens { light, shell, .. } = tokens();
    if light {
        gpui::white()
    } else {
        Hsla {
            l: shell.l + 0.03,
            a: 1.,
            ..shell
        }
    }
}

/// The content pane: clear over the window's glass, or solid.
pub fn pane_fill() -> Hsla {
    tokens().pane
}

fn black(alpha: f32) -> Hsla {
    gpui::hsla(0., 0., 0., alpha)
}

/// What dims the window behind a sheet, at `strength` of its full depth while
/// it fades in.
pub fn scrim(strength: f32) -> Hsla {
    black(if is_light() { 0.15 } else { 0.3 } * strength)
}

/// The sunken fill behind code.
pub fn well() -> Hsla {
    black(if is_light() { 0.04 } else { 0.2 })
}

/// A switch's or a slider's knob, white in every theme.
pub fn knob() -> Hsla {
    gpui::white()
}

/// A selected segment's fill, raised off its track.
pub fn raised() -> Hsla {
    if is_light() { knob() } else { content(0.2) }
}

/// A letter blurred past reading: a soft blob of text ink.
pub fn blurred_letter() -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(0.), content(1.))
            .spread_radius(px(2.5))
            .blur_radius(px(4.)),
    ]
}

/// Shows the keyboard focus ring around `control` while `focus` has the
/// keyboard's focus: the accent, just outside the control's shape. A ring
/// rather than a shadow, which would show through a translucent fill.
pub fn focus_ring(mut control: Stateful<Div>, focus: &FocusHandle) -> Stateful<Div> {
    const WIDTH: Pixels = px(2.5);
    let radii = control.style().corner_radii.clone();
    let borders = control.style().border_widths.clone();
    if control.style().position.is_none() {
        control = control.relative();
    }
    let focus = focus.clone();
    control.child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if !focus.is_focused(window) || !window.last_input_was_keyboard() {
                    return;
                }
                let rem = window.rem_size();
                let length = |length: Option<AbsoluteLength>| {
                    length.map_or(Pixels::ZERO, |length| length.to_pixels(rem))
                };
                // The canvas fills the control inside its border.
                let ring = bounds
                    .extend(Edges {
                        top: length(borders.top),
                        right: length(borders.right),
                        bottom: length(borders.bottom),
                        left: length(borders.left),
                    })
                    .dilate(WIDTH);
                let radii = Corners {
                    top_left: length(radii.top_left) + WIDTH,
                    top_right: length(radii.top_right) + WIDTH,
                    bottom_right: length(radii.bottom_right) + WIDTH,
                    bottom_left: length(radii.bottom_left) + WIDTH,
                }
                .clamp_radii_for_quad_size(ring.size);
                window.paint_quad(
                    gpui::outline(ring, accent().opacity(0.8), BorderStyle::Solid)
                        .border_widths(WIDTH)
                        .corner_radii(radii),
                );
            },
        )
        .absolute()
        .inset_0(),
    )
}

/// A knob's shadow, or on a dimmed control only the shadow's outline, drawn
/// on top: a dimmed knob would show its shadow through.
pub fn knob_depth(knob: Div, dimmed: bool) -> Div {
    if dimmed {
        knob.border_1().border_color(black(0.25))
    } else {
        knob.shadow(knob_shadow())
    }
}

pub fn knob_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(1.), black(0.3)).blur_radius(px(3.)),
        BoxShadow::new(px(0.), px(0.), black(0.1)).spread_radius(px(0.5)),
    ]
}

pub fn raised_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(1.), black(0.15)).blur_radius(px(2.))]
}

/// How far a floating surface sits above the window.
#[derive(Clone, Copy)]
pub enum Elevation {
    /// Menus, popovers and toasts, near what opened them.
    Popover,
    /// Sheets over a scrim.
    Sheet,
}

/// A floating surface: the card radius, a hairline, a shadow and the frosted
/// fill. Its contents need `relative()` to draw over the fill.
pub fn floating(elevation: Elevation) -> Div {
    let shadow = match elevation {
        Elevation::Popover => BoxShadow::new(px(0.), px(8.), black(0.25))
            .blur_radius(px(24.))
            .spread_radius(px(-4.)),
        Elevation::Sheet => BoxShadow::new(px(0.), px(16.), black(0.3))
            .blur_radius(px(40.))
            .spread_radius(px(-8.)),
    };
    div()
        .relative()
        .rounded(px(RADIUS_CARD))
        .border_1()
        .border_color(content(0.12))
        .shadow(vec![shadow])
        .text_color(content(1.))
        .child(floating_surface())
}

/// A frosted fill, or an opaque one in light themes and where nothing blurs.
fn floating_surface() -> impl IntoElement {
    // Inside the surface's border.
    let radius = RADIUS_CARD - 1.;
    let Tokens {
        light, shell, pane, ..
    } = tokens();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            // The card's outer edge, past its border.
            crate::native_view::occlude(bounds.dilate(px(1.)), px(RADIUS_CARD), window);
            let quad = if light {
                gpui::fill(bounds, Hsla { a: 1., ..pane })
            } else if !cfg!(target_os = "macos") {
                // Only the Metal renderer blurs; elsewhere the card stays
                // opaque so what's behind can't show through.
                gpui::fill(bounds, Hsla { a: 1., ..shell })
            } else {
                // Monocode's renderer patch reads this border color as a
                // request to blur what is behind the quad.
                gpui::fill(bounds, Hsla { a: 0.6, ..shell })
                    .border_color(gpui::backdrop_blur_marker(24. * window.scale_factor()))
            };
            window.paint_quad(quad.corner_radii(px(radius)));
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// A shortcut in its cap, in a sheet's footer or at the end of a row.
pub fn key_cap(key: impl Into<SharedString>) -> Div {
    const HEIGHT: f32 = 16.;
    div()
        .h(px(HEIGHT))
        .min_w(px(HEIGHT))
        .flex_shrink_0()
        .px_1()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(content(0.08))
        .text_size(px(TEXT_CAPTION))
        .font_weight(FontWeight::NORMAL)
        .text_color(content(0.65))
        .child(key.into())
}

pub fn section_label(label: impl Into<SharedString>) -> Div {
    section_line().child(label.into())
}

/// A section label's line and type, for a heading that holds more than its
/// text.
pub fn section_line() -> Div {
    div()
        .h(px(28.))
        .px_2()
        .mt_2()
        .flex()
        .items_center()
        .text_size(px(TEXT_SMALL))
        .font_weight(FontWeight::MEDIUM)
        .text_color(content(0.65))
}

pub fn icon(path: &'static str, side: f32) -> Svg {
    svg()
        .path(path)
        .size(px(side))
        .text_color(content(0.5))
        .flex_shrink_0()
}

/// What a text button looks like.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonLook {
    Secondary,
    /// What ↩ does.
    Primary,
    /// What ↩ does, and it can't be undone.
    Destructive,
    /// Leads to something that can't be undone, or recovers from a failure.
    Caution,
    /// No fill until hovered, for a button among text.
    Ghost,
    /// It still says what it would do.
    Disabled,
}

/// A text button's frame without its label: a 24 pt pill in `look`. For a
/// button with an icon or a changing label; else use [`text_button`].
pub fn button(id: impl Into<ElementId>, look: ButtonLook) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .h(px(BUTTON_HEIGHT))
        .px(px(if look == ButtonLook::Ghost { 8. } else { 12. }))
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .text_size(px(TEXT_SMALL))
        .font_weight(match look {
            ButtonLook::Primary | ButtonLook::Destructive => FontWeight::MEDIUM,
            _ => FontWeight::NORMAL,
        })
        .when(look != ButtonLook::Disabled, |d| d.cursor_pointer())
        .map(|d| match look {
            ButtonLook::Secondary => d
                .bg(content(0.08))
                .text_color(content(1.))
                .hover(|s| s.bg(content(0.14)))
                .active(|s| s.bg(content(0.2))),
            ButtonLook::Primary => d
                .bg(accent())
                .text_color(on_accent())
                .hover(|s| s.opacity(0.9))
                .active(|s| s.opacity(0.8)),
            ButtonLook::Destructive => d
                .bg(danger_fill())
                .text_color(on_danger())
                .hover(|s| s.opacity(0.9))
                .active(|s| s.opacity(0.8)),
            ButtonLook::Caution => d
                .bg(danger().opacity(0.14))
                .text_color(danger())
                .hover(|s| s.bg(danger().opacity(0.22)))
                .active(|s| s.bg(danger().opacity(0.3))),
            ButtonLook::Ghost => d
                .text_color(content(0.65))
                .hover(|s| s.bg(content(0.08)).text_color(content(1.)))
                .active(|s| s.bg(content(0.14))),
            ButtonLook::Disabled => d.bg(content(0.08)).text_color(content(0.3)),
        })
}

pub fn text_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    look: ButtonLook,
) -> Stateful<Div> {
    let label = label.into();
    button(id, look).aria_label(label.clone()).child(label)
}

/// An icon button's frame without its icon: a circle `side` across.
pub fn circle_button(id: impl Into<ElementId>, label: &'static str, side: f32) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(side))
        .rounded_full()
}

/// A progress ring `side` across: a circle's track with `fraction` of it
/// drawn from the top, clockwise. It's painted once per frame drawn, so it
/// costs nothing while the progress stands still.
pub fn ring(fraction: f32, side: f32) -> impl IntoElement {
    let (track, ink) = (content(0.2), accent());
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let center = bounds.center();
            let radius = bounds.size.width.min(bounds.size.height) / 2. - px(1.5);
            let at = |turn: f32| {
                let angle = turn * std::f32::consts::TAU;
                point(
                    center.x + radius * angle.sin(),
                    center.y - radius * angle.cos(),
                )
            };
            let radii = point(radius, radius);
            let mut circle = PathBuilder::stroke(px(2.));
            circle.move_to(at(0.));
            circle.arc_to(radii, px(0.), false, true, at(0.5));
            circle.arc_to(radii, px(0.), false, true, at(0.));
            if let Ok(path) = circle.build() {
                window.paint_path(path, track);
            }
            if fraction > 0. {
                let end = fraction.min(0.999);
                let mut done = PathBuilder::stroke(px(2.));
                done.move_to(at(0.));
                done.arc_to(radii, px(0.), end > 0.5, true, at(end));
                if let Ok(path) = done.build() {
                    window.paint_path(path, ink);
                }
            }
        },
    )
    .size(px(side))
}

/// A 24 pt chrome button whose icon brightens on hover.
pub fn icon_button(
    id: &'static str,
    label: &'static str,
    path: &'static str,
    enabled: bool,
) -> Stateful<Div> {
    let ink = content(if enabled { 0.55 } else { 0.3 });
    circle_button(id, label, BUTTON_HEIGHT)
        .group(id)
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(content(0.08)))
                .active(|s| s.bg(content(0.14)))
        })
        .child(icon(path, 14.).text_color(ink).when(enabled, |i| {
            i.group_hover(id, |s| s.text_color(content(1.)))
        }))
}

/// A 20 pt button inside a row. `ink` is its icon's color, which a selected
/// row decides.
pub fn row_icon_button(
    id: impl Into<ElementId>,
    label: &'static str,
    path: &'static str,
    ink: Hsla,
) -> Stateful<Div> {
    circle_button(id, label, 20.)
        .cursor_pointer()
        .hover(|s| s.bg(content(0.14)))
        .active(|s| s.bg(content(0.2)))
        .child(icon(path, 12.).text_color(ink))
}

/// A checkbox's box: its handlers, role and label belong to whoever uses it.
pub fn checkbox(on: bool) -> Div {
    div()
        .flex_shrink_0()
        .size(px(14.))
        .rounded(px(RADIUS_THUMB))
        .flex()
        .items_center()
        .justify_center()
        .map(|d| {
            if on {
                d.bg(accent())
                    .child(icon("check-hi", 12.).text_color(on_accent()))
            } else {
                d.border_1().border_color(content(0.3))
            }
        })
}

/// A switch's look: its handlers and role belong to whoever uses it.
pub fn switch(on: bool, enabled: bool) -> Div {
    div()
        .relative()
        .flex_shrink_0()
        .w(px(34.))
        .h(px(20.))
        .rounded_full()
        .bg(if on { accent() } else { content(0.2) })
        .when(!enabled, |d| d.opacity(0.4))
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(if on { 16. } else { 2. }))
                .size(px(16.))
                .rounded_full()
                .bg(knob())
                .map(|d| knob_depth(d, !enabled)),
        )
}

/// A text field's outline: a pill with a 1 pt `border`. The accent when it has
/// the keys, `danger` when what's typed can't be used, else `content(0.12)`.
pub fn field(border: Hsla) -> Div {
    div()
        .rounded_full()
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
}

/// A menu row's first column, a check or an icon or nothing, so every
/// title in the menu starts on the same line.
pub fn lead(mark: Option<impl IntoElement>) -> Div {
    div()
        .w(px(16.))
        .flex_shrink_0()
        .flex()
        .justify_center()
        .children(mark)
}

/// A card's column of [`row_slot`]s, `CARD_INSET` from its outer edge on
/// every side: the last slot's gap counts toward the bottom.
pub fn inset_rows<E: Styled>(rows: E) -> E {
    rows.pt(px(CARD_PADDING))
        .px(px(CARD_PADDING))
        .pb(px(CARD_PADDING - ROW_GAP))
}

/// Where a stacked row lives: the row and the gap under it, so a press in the
/// gap still lands. Handlers, the role and the id go here; the highlight stays
/// on the row inside.
pub fn row_slot(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .group(ROW_GROUP)
        .flex_shrink_0()
        .pb(px(ROW_GAP))
        .cursor_pointer()
}

/// What says a drop would land here, over what it's on: 2 pt of accent inside
/// its edge, so nothing moves. The caller gives it the shape's radius.
pub fn drop_outline() -> Div {
    div().absolute().inset_0().border_2().border_color(accent())
}

/// Where a drop would land between two stacked rows: the accent, filling the
/// gap under the row above, whose slot needs `relative()`.
pub fn insertion_line() -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(ROW_GAP))
        .rounded_full()
        .bg(accent())
}

/// A row in a menu, a picker or a popover, inside a [`row_slot`]. `active` is
/// the row the keys or the pointer are on: the accent with its ink.
pub fn row(active: bool) -> Div {
    row_frame(active, accent(), on_accent(), content(1.))
}

/// A [`row`] for a command that trashes or erases files: the danger color at
/// rest, and filled with it under the keys.
pub fn destructive_row(active: bool) -> Div {
    row_frame(active, danger_fill(), on_danger(), danger())
}

fn row_frame(active: bool, fill: Hsla, on_fill: Hsla, ink: Hsla) -> Div {
    div()
        .h(px(ROW_HEIGHT))
        .px_2()
        .rounded(px(RADIUS_ROW))
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(TEXT_BODY))
        .map(|d| {
            if active {
                d.bg(fill).text_color(on_fill)
            } else {
                d.text_color(ink)
                    .group_hover(ROW_GROUP, |s| s.bg(content(0.08)))
            }
        })
}

/// Secondary ink in a [`row`]. On the accent it stays opaque: anything less
/// falls under 4.5:1 on some presets.
pub fn row_muted(active: bool) -> Hsla {
    if active { on_accent() } else { content(0.65) }
}

/// Secondary ink in a [`destructive_row`], which stays one color.
pub fn destructive_ink(active: bool) -> Hsla {
    if active { on_danger() } else { danger() }
}

/// A bar at a pane's top or bottom, `height` tall: its contents are centered
/// and sit `PANE_INSET` from the pane's edges.
pub fn pane_bar(height: f32) -> Div {
    div()
        .h(px(height))
        .flex_shrink_0()
        .px(px(PANE_INSET))
        .flex()
        .items_center()
}

/// A progress bar's 4 pt track. `h_full` fills belong inside it.
pub fn progress_track() -> Div {
    div().h(px(4.)).rounded_full().bg(content(0.14))
}

/// What's filled of a [`progress_track`], from 0 to 1, in the accent.
pub fn progress_fill(fraction: f32) -> Div {
    div()
        .h_full()
        .w(gpui::relative(fraction))
        .rounded_full()
        .bg(accent())
}

/// A button's name in a small card, centered above it or below it. GPUI puts
/// a tooltip under the pointer, which covers what's under a button.
struct Tip {
    label: &'static str,
    over: Bounds<Pixels>,
    below: bool,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let over = self.over;
        let (y, anchor) = if self.below {
            (over.bottom() + px(4.), gpui::Anchor::TopCenter)
        } else {
            (over.top() - px(4.), gpui::Anchor::BottomCenter)
        };
        gpui::anchored()
            .position(point(over.center().x, y))
            .anchor(anchor)
            .snap_to_window_with_margin(px(8.))
            .child(
                floating(Elevation::Popover)
                    .px_2()
                    .py_1()
                    .whitespace_nowrap()
                    .text_size(px(TEXT_SMALL))
                    .child(self.label),
            )
    }
}

/// `button`'s name, above it while the pointer rests on it.
pub fn tip(button: Stateful<Div>, label: &'static str) -> Stateful<Div> {
    tip_on(button, label, false)
}

/// `button`'s name, below it, for a button above something it mustn't cover.
pub fn tip_below(button: Stateful<Div>, label: &'static str) -> Stateful<Div> {
    tip_on(button, label, true)
}

fn tip_on(button: Stateful<Div>, label: &'static str, below: bool) -> Stateful<Div> {
    let over = Rc::new(Cell::new(Bounds::default()));
    let measured = over.clone();
    button
        .child(
            canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
        .tooltip(move |_, cx| {
            let over = over.get();
            cx.new(|_| Tip { label, over, below }).into()
        })
}

/// Blank title bar space that drags the window, and zooms it on double-click,
/// as AppKit's titlebar would. GPUI owns the titlebar, so buttons inside it
/// never start a drag.
pub(crate) fn drag_area() -> Div {
    div()
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, |event, window, cx| {
            cx.stop_propagation();
            if event.click_count == 2 {
                if cfg!(target_os = "macos") {
                    window.titlebar_double_click();
                } else if window.is_resizable() {
                    window.zoom_window();
                }
            } else {
                window.start_window_move();
            }
        })
        .when(!cfg!(target_os = "macos"), |d| {
            d.on_mouse_down(MouseButton::Right, |event, window, cx| {
                if window.window_controls().window_menu {
                    cx.stop_propagation();
                    window.show_window_menu(event.position);
                }
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contrast of `ink`, blended over the opaque `paper`.
    fn contrast(ink: Hsla, paper: Hsla) -> f32 {
        let (ink, paper) = (ink.to_rgb(), paper.to_rgb());
        let luminance = |rgb: [f32; 3]| {
            let [r, g, b] = rgb.map(|v| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let blend = |i: f32, p: f32| i * ink.a + p * (1. - ink.a);
        let over = [
            blend(ink.r, paper.r),
            blend(ink.g, paper.g),
            blend(ink.b, paper.b),
        ];
        let (a, b) = (luminance(over), luminance([paper.r, paper.g, paper.b]));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn a_destructive_row_reads_in_both_themes_at_rest_and_highlighted() {
        for theme in [Theme::Light, Theme::Dark] {
            let p = Preferences {
                theme,
                ..Preferences::default()
            };
            configure(&p, false, true);
            let highlighted = contrast(destructive_ink(true), danger_fill());
            assert!(highlighted >= 4.5, "highlighted: {highlighted}");
            let at_rest = contrast(
                destructive_ink(false),
                Hsla {
                    a: 1.,
                    ..pane_fill()
                },
            );
            assert!(at_rest >= 4.5, "at rest: {at_rest}");
        }
    }

    #[test]
    fn secondary_text_on_a_selected_row_reads_on_every_preset() {
        for row in palettes::PALETTES {
            for theme in [Theme::Light, Theme::Dark] {
                let p = Preferences {
                    palette: row.0.into(),
                    theme,
                    ..Preferences::default()
                };
                configure(&p, false, true);
                let ratio = contrast(row_muted(true), accent());
                assert!(ratio >= 4.5, "{}: {ratio}", row.0);
            }
        }
    }
}
