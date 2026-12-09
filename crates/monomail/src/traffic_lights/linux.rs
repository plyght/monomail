//! Linux's window frame. Compositors that draw it, such as KDE's and
//! Hyprland, also draw the buttons. GNOME leaves the frame to the app, so
//! there Monomail draws the buttons GNOME's button layout names, rounded
//! corners and edges that resize the window.

use crate::theme::{self, content};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Corners, CursorStyle, Decorations, Div, MouseButton, ResizeEdge, Stateful,
    Tiling, Window, WindowButton, WindowButtonLayout, div, px,
};
use std::sync::OnceLock;

/// Nothing sits at the title bar's left on its own: buttons GNOME puts there
/// are part of the title bar's row.
pub const REACH: f32 = 0.;

pub fn pin(_window: &Window, _title_bar_height: f32) {}

/// How far in from the window's edge a press resizes it.
const GRIP: f32 = 4.;
const BUTTON: f32 = 24.;
const GLYPH: f32 = 10.;

/// The frame is the app's to draw.
fn drawn_here(window: &Window) -> Option<Tiling> {
    match window.window_decorations() {
        Decorations::Client { tiling } => Some(tiling),
        Decorations::Server => None,
    }
}

/// Whether the compositor blurs what shows through the window. Hyprland
/// does, and KDE's KWin when the app asks, as GPUI does on Wayland. X11 and
/// compositors that leave the frame to the app, such as GNOME's, blur nothing.
pub fn blurs(window: &Window) -> bool {
    static DESKTOP_BLURS: OnceLock<bool> = OnceLock::new();
    let desktop_blurs = *DESKTOP_BLURS.get_or_init(|| {
        std::env::var_os("WAYLAND_DISPLAY").is_some()
            && std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktops| {
                desktops
                    .split(':')
                    .any(|desktop| matches!(desktop, "Hyprland" | "KDE"))
            })
    });
    drawn_here(window).is_none() && desktop_blurs
}

/// Whether the window's corners are round: where the app draws its frame and
/// the window isn't tiled against any edge, as GNOME's own windows are. A
/// fill that reaches a corner rounds to match, since GPUI clips children to
/// rectangles.
pub fn rounds(window: &Window) -> bool {
    drawn_here(window).is_some_and(|tiling| tiling == Tiling::default())
}

/// The window's root, given the frame when the app draws it: rounded, with a
/// hairline, and edges just inside it that resize the window. The root keeps
/// the whole window, so positions in it stay the window's.
pub fn frame(root: Div, window: &mut Window) -> AnyElement {
    let Some(tiling) = drawn_here(window) else {
        return root.into_any_element();
    };
    let round = rounds(window);
    window.set_client_corner_radii(if round {
        Corners::all(px(theme::RADIUS_CARD * window.content_zoom()))
    } else {
        Corners::default()
    });
    let grips = window
        .is_resizable()
        .then(|| grips(tiling))
        .into_iter()
        .flatten();
    root.relative()
        .when(round, |d| d.rounded(px(theme::RADIUS_CARD)))
        .children(grips)
        .child(
            div()
                .absolute()
                .inset_0()
                .when(round, |d| d.rounded(px(theme::RADIUS_CARD)))
                .border_1()
                .border_color(content(0.12)),
        )
        .into_any_element()
}

/// The strips along the window's untiled edges, and its corners, that resize it.
fn grips(tiling: Tiling) -> Vec<Stateful<Div>> {
    let grip = px(GRIP);
    let corner = px(GRIP * 3.);
    let edge = |id: &'static str, edge: ResizeEdge, cursor: CursorStyle| {
        div().id(id).absolute().cursor(cursor).on_mouse_down(
            MouseButton::Left,
            move |_, window, cx| {
                cx.stop_propagation();
                window.start_window_resize(edge);
            },
        )
    };
    let (top, bottom, left, right) = (!tiling.top, !tiling.bottom, !tiling.left, !tiling.right);
    [
        (
            top,
            edge("resize-top", ResizeEdge::Top, CursorStyle::ResizeUpDown)
                .top_0()
                .left_0()
                .right_0()
                .h(grip),
        ),
        (
            bottom,
            edge(
                "resize-bottom",
                ResizeEdge::Bottom,
                CursorStyle::ResizeUpDown,
            )
            .bottom_0()
            .left_0()
            .right_0()
            .h(grip),
        ),
        (
            left,
            edge(
                "resize-left",
                ResizeEdge::Left,
                CursorStyle::ResizeLeftRight,
            )
            .left_0()
            .top_0()
            .bottom_0()
            .w(grip),
        ),
        (
            right,
            edge(
                "resize-right",
                ResizeEdge::Right,
                CursorStyle::ResizeLeftRight,
            )
            .right_0()
            .top_0()
            .bottom_0()
            .w(grip),
        ),
        (
            top && left,
            edge(
                "resize-top-left",
                ResizeEdge::TopLeft,
                CursorStyle::ResizeUpLeftDownRight,
            )
            .top_0()
            .left_0()
            .size(corner),
        ),
        (
            top && right,
            edge(
                "resize-top-right",
                ResizeEdge::TopRight,
                CursorStyle::ResizeUpRightDownLeft,
            )
            .top_0()
            .right_0()
            .size(corner),
        ),
        (
            bottom && left,
            edge(
                "resize-bottom-left",
                ResizeEdge::BottomLeft,
                CursorStyle::ResizeUpRightDownLeft,
            )
            .bottom_0()
            .left_0()
            .size(corner),
        ),
        (
            bottom && right,
            edge(
                "resize-bottom-right",
                ResizeEdge::BottomRight,
                CursorStyle::ResizeUpLeftDownRight,
            )
            .bottom_0()
            .right_0()
            .size(corner),
        ),
    ]
    .into_iter()
    .filter_map(|(open, grip)| open.then_some(grip))
    .collect()
}

/// Where the title bar puts the window's buttons.
#[derive(Clone, Copy)]
pub enum Side {
    Left,
    Right,
}

/// The buttons GNOME's layout puts on `side`, when the app draws them.
pub fn buttons(side: Side, window: &Window, cx: &App) -> Option<Div> {
    drawn_here(window)?;
    let layout = cx
        .button_layout()
        .unwrap_or_else(WindowButtonLayout::linux_default);
    let controls = window.window_controls();
    let maximized = window.is_maximized();
    let row = match side {
        Side::Left => layout.left,
        Side::Right => layout.right,
    };
    let buttons: Vec<_> = row
        .into_iter()
        .flatten()
        .filter(|button| match button {
            WindowButton::Minimize => controls.minimize,
            WindowButton::Maximize => controls.maximize && window.is_resizable(),
            WindowButton::Close => true,
        })
        .map(|button| window_button(button, maximized))
        .collect();
    (!buttons.is_empty()).then(|| {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .children(buttons)
    })
}

fn window_button(button: WindowButton, maximized: bool) -> impl IntoElement {
    let label = match button {
        WindowButton::Minimize => "Minimize",
        WindowButton::Maximize if maximized => "Restore",
        WindowButton::Maximize => "Maximize",
        WindowButton::Close => "Close",
    };
    let ink = content(0.65);
    let glyph = match button {
        WindowButton::Minimize => div()
            .mt(px(GLYPH - 2.))
            .w(px(GLYPH))
            .h(px(1.5))
            .bg(ink)
            .into_any_element(),
        WindowButton::Maximize if maximized => div()
            .relative()
            .size(px(GLYPH))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .size(px(GLYPH - 3.))
                    .border(px(1.5))
                    .border_color(ink),
            )
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .size(px(GLYPH - 3.))
                    .border(px(1.5))
                    .border_color(ink)
                    .bg(theme::shell_fill()),
            )
            .into_any_element(),
        WindowButton::Maximize => div()
            .size(px(GLYPH))
            .border(px(1.5))
            .border_color(ink)
            .into_any_element(),
        WindowButton::Close => theme::icon("cancel-01", 12.)
            .text_color(ink)
            .into_any_element(),
    };
    theme::tip_below(theme::circle_button(button.id(), label, BUTTON), label)
        .debug_selector(move || format!("window-{}", button.id()))
        .cursor_pointer()
        .bg(content(0.08))
        .hover(|s| s.bg(content(0.14)))
        .active(|s| s.bg(content(0.2)))
        // A press here mustn't drag the window from the title bar under it.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, _| match button {
            WindowButton::Minimize => window.minimize_window(),
            WindowButton::Maximize => window.zoom_window(),
            WindowButton::Close => window.remove_window(),
        })
        .child(glyph)
}
