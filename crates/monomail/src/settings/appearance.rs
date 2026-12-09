//! Settings' Appearance page, as Monodrive has it: the theme and its colors,
//! the window's translucency, and how the mail window is laid out.

use super::{Settings, Tip, segments, setting};
use crate::palettes;
use crate::preferences::{self, Preferences, Preview, ReaderPane, Theme, WorkspaceStyle};
use crate::theme::{self, content};
use gpui::{
    AnyElement, Bounds, Context, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, SharedString,
    Window, canvas, div, prelude::*, px, relative,
};

/// A slider knob's size.
const KNOB: f32 = 16.;

/// Accent colors on offer besides the preset's own, as Monodrive's.
const ACCENTS: [(u32, &str); 6] = [
    (0x4da3f5, "Blue"),
    (0x8b5cf6, "Violet"),
    (0xec4899, "Pink"),
    (0xef4444, "Red"),
    (0xf59e0b, "Orange"),
    (0x10b981, "Green"),
];

/// Interface sizes on offer, in percent.
const SCALES: [(u32, &str); 6] = [
    (85, "85%"),
    (100, "100%"),
    (115, "115%"),
    (125, "125%"),
    (150, "150%"),
    (175, "175%"),
];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Slider {
    Hue,
    Saturation,
    DarkLightness,
    WindowOpacity,
}

impl Slider {
    fn id(self) -> &'static str {
        match self {
            Slider::Hue => "hue",
            Slider::Saturation => "saturation",
            Slider::DarkLightness => "dark-lightness",
            Slider::WindowOpacity => "window-opacity",
        }
    }

    fn range(self) -> (u32, u32) {
        match self {
            Slider::Hue => (0, 360),
            Slider::Saturation => (0, 100),
            Slider::DarkLightness => (0, 30),
            Slider::WindowOpacity => (15, 100),
        }
    }

    fn get(self, p: &Preferences) -> u32 {
        match self {
            Slider::Hue => p.hue,
            Slider::Saturation => p.saturation,
            Slider::DarkLightness => p.dark_lightness,
            Slider::WindowOpacity => p.sidebar_opacity,
        }
    }

    fn set(self, p: &mut Preferences, value: u32) {
        match self {
            Slider::Hue => p.hue = value,
            Slider::Saturation => p.saturation = value,
            Slider::DarkLightness => p.dark_lightness = value,
            Slider::WindowOpacity => p.sidebar_opacity = value,
        }
    }

    fn display(self, value: u32) -> String {
        match self {
            Slider::Hue => format!("{value}°"),
            _ => format!("{value}%"),
        }
    }
}

/// The value at `offset` along a track `width` wide, the knob's middle
/// reaching each end.
fn slider_value((min, max): (u32, u32), offset: f32, width: f32) -> u32 {
    let travel = (width - KNOB).max(1.);
    let fraction = ((offset - KNOB / 2.) / travel).clamp(0., 1.);
    min + ((max - min) as f32 * fraction).round() as u32
}

/// A titled section of settings.
fn group(title: &'static str, rows: Vec<AnyElement>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .mb_4()
        .child(theme::section_label(title))
        .child(
            div()
                .px_3()
                .rounded(px(theme::RADIUS_ROW))
                .bg(content(0.04))
                .flex()
                .flex_col()
                .children(rows),
        )
}

/// A preset's colors: its surface with its accent in the middle.
fn swatch(surface: u32, accent: u32) -> impl IntoElement {
    div()
        .size(px(14.))
        .flex_shrink_0()
        .rounded(px(3.))
        .border_1()
        .border_color(content(0.2))
        // design: a swatch shows the preset's own colors.
        .bg(gpui::rgb(surface))
        .flex()
        .items_center()
        .justify_center()
        // design: a swatch shows the preset's own colors.
        .child(div().size(px(6.)).rounded_full().bg(gpui::rgb(accent)))
}

impl Settings {
    /// Moves a dragged slider's knob to `x`.
    pub(super) fn slide(&mut self, kind: Slider, x: Pixels, cx: &mut Context<Self>) {
        let Some(track) = self.tracks.borrow().get(&kind).copied() else {
            return;
        };
        let value = slider_value(
            kind.range(),
            (x - track.left()).as_f32(),
            track.size.width.as_f32(),
        );
        preferences::update(cx, |p| kind.set(p, value));
    }

    /// A slider with an accent fill up to its knob, then its value.
    fn slider(&self, kind: Slider, p: &Preferences, cx: &mut Context<Self>) -> AnyElement {
        let (min, max) = kind.range();
        let value = kind.get(p).clamp(min, max);
        let fraction = (value - min) as f32 / (max - min) as f32;
        let tracks = self.tracks.clone();
        div()
            .w(px(220.))
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .id(kind.id())
                    .flex_1()
                    .h(px(KNOB))
                    .relative()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    // The arrows nudge it by one, or by ten with Shift.
                    .on_key_down(move |event: &KeyDownEvent, _, cx| {
                        let step: i64 = match event.keystroke.key.as_str() {
                            "left" | "down" => -1,
                            "right" | "up" => 1,
                            _ => return,
                        };
                        let step = if event.keystroke.modifiers.shift {
                            step * 10
                        } else {
                            step
                        };
                        let next = (value as i64 + step).clamp(min as i64, max as i64);
                        preferences::update(cx, |p| kind.set(p, next as u32));
                        cx.stop_propagation();
                    })
                    .child(
                        canvas(
                            move |bounds: Bounds<Pixels>, _, _| {
                                tracks.borrow_mut().insert(kind, bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(theme::progress_track().w_full())
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top(px((KNOB - 4.) / 2.))
                            .h(px(4.))
                            .w(relative(fraction))
                            .rounded_full()
                            .bg(theme::accent()),
                    )
                    .child(
                        // The knob travels the track less its own width.
                        div()
                            .absolute()
                            .top_0()
                            .left(relative(fraction))
                            .ml(px(-KNOB * fraction))
                            .size(px(KNOB))
                            .rounded_full()
                            .bg(theme::knob())
                            .map(|d| theme::knob_depth(d, false)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.dragging = Some(kind);
                            this.slide(kind, event.position.x, cx);
                            cx.stop_propagation();
                        }),
                    ),
            )
            .child(
                div()
                    .w(px(36.))
                    .flex_shrink_0()
                    .text_right()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(content(0.6))
                    .child(kind.display(value)),
            )
            .into_any_element()
    }

    pub(super) fn appearance_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.global::<Preferences>().clone();
        let light = theme::is_light();
        let blurs = crate::traffic_lights::blurs(window);

        let presets = div().flex().flex_wrap().gap_1().max_w(px(300.)).children(
            palettes::PALETTES
                .iter()
                .enumerate()
                .map(|(index, (key, name, dark, bright))| {
                    let colors = if light { bright } else { dark };
                    let key = key.to_string();
                    let on = p.palette == key;
                    div()
                        .id(("palette", index))
                        .h(px(24.))
                        .px_2()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(theme::TEXT_SMALL))
                        .cursor_pointer()
                        .when(on, |d| d.bg(theme::raised()).shadow(theme::raised_shadow()))
                        .when(!on, |d| {
                            d.text_color(content(0.7)).hover(|d| d.bg(content(0.06)))
                        })
                        .child(swatch(colors.surface, colors.accent))
                        .child(*name)
                        .on_click(move |_, _, cx| {
                            let key = key.clone();
                            preferences::update(cx, |p| p.apply_palette(&key))
                        })
                }),
        );

        let theme_accent = palettes::palette(&p.palette, light).accent;
        let accents = div().flex().items_center().gap(px(8.)).children(
            std::iter::once((None, theme_accent, "Theme's own"))
                .chain(ACCENTS.iter().map(|&(c, label)| (Some(c), c, label)))
                .enumerate()
                .map(|(index, (value, color, label))| {
                    let on = p.accent == value;
                    div()
                        .id(("accent", index))
                        .size(px(18.))
                        .rounded_full()
                        // design: a swatch shows the color it offers.
                        .bg(gpui::rgb(color))
                        .border_1()
                        .border_color(content(0.2))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .when(on, |d| {
                            d.child(div().size(px(6.)).rounded_full().bg(theme::knob()))
                        })
                        .tooltip(move |_, cx| cx.new(|_| Tip(SharedString::from(label))).into())
                        .on_click(move |_, _, cx| preferences::update(cx, |p| p.accent = value))
                }),
        );

        let mut theme_rows = vec![
            setting(
                "Appearance",
                "Follows the system, or stays dark or light.",
                segments(
                    "theme",
                    &[
                        (Theme::System, "System"),
                        (Theme::Dark, "Dark"),
                        (Theme::Light, "Light"),
                    ],
                    p.theme,
                    |value, cx| preferences::update(cx, |p| p.theme = value),
                ),
            )
            .into_any_element(),
        ];
        theme_rows
            .push(setting("Color preset", "Monocode's palettes.", presets).into_any_element());
        theme_rows.push(
            setting(
                "Accent color",
                "Buttons, selection and unread dots.",
                accents,
            )
            .into_any_element(),
        );

        let color_rows = vec![
            setting(
                "Hue",
                "The tint of the window's surfaces.",
                self.slider(Slider::Hue, &p, cx),
            )
            .into_any_element(),
            setting(
                "Saturation",
                "How strongly the surfaces take the hue.",
                self.slider(Slider::Saturation, &p, cx),
            )
            .into_any_element(),
            setting(
                "Dark-mode lightness",
                "How light the surfaces are in dark mode.",
                self.slider(Slider::DarkLightness, &p, cx),
            )
            .into_any_element(),
        ];

        let translucency = blurs.then(|| {
            group(
                "Translucency",
                vec![
                    setting(
                        "Window opacity",
                        "How much of the desktop shows through, in dark mode.",
                        self.slider(Slider::WindowOpacity, &p, cx),
                    )
                    .into_any_element(),
                    setting(
                        "Main pane glass",
                        "Lets the list and reader show the blur too.",
                        super::switch("main-pane-glass", p.main_pane_glass, |cx| {
                            preferences::update(cx, |p| p.main_pane_glass = !p.main_pane_glass)
                        }),
                    )
                    .into_any_element(),
                ],
            )
        });

        let layout_rows = vec![
            setting(
                "Workspace style",
                "Panes on rounded cards, or edge to edge.",
                segments(
                    "workspace-style",
                    &[
                        (WorkspaceStyle::Rounded, "Rounded"),
                        (WorkspaceStyle::Boxy, "Boxy"),
                    ],
                    p.workspace_style,
                    |value, cx| preferences::update(cx, |p| p.workspace_style = value),
                ),
            )
            .into_any_element(),
            setting(
                "Reader pane",
                "Shown only with a message open, or always.",
                segments(
                    "reader-pane",
                    &[
                        (ReaderPane::WhenReading, "When reading"),
                        (ReaderPane::Always, "Always"),
                    ],
                    p.reader_pane,
                    |value, cx| preferences::update(cx, |p| p.reader_pane = value),
                ),
            )
            .into_any_element(),
            setting(
                "Preview",
                "Lines of each message the list shows.",
                segments(
                    "preview",
                    &[
                        (Preview::None, "None"),
                        (Preview::One, "1 line"),
                        (Preview::Two, "2 lines"),
                    ],
                    p.preview,
                    |value, cx| {
                        preferences::update(cx, |p| p.preview = value);
                        cx.refresh_windows();
                    },
                ),
            )
            .into_any_element(),
            setting(
                "Interface size",
                "Also ⌘+ and ⌘− in the mail window.",
                segments(
                    "ui-scale",
                    &SCALES,
                    SCALES
                        .iter()
                        .map(|(s, _)| *s)
                        .min_by_key(|s| s.abs_diff(p.ui_scale))
                        .unwrap_or(100),
                    |value, cx| preferences::update(cx, |p| p.ui_scale = value),
                ),
            )
            .into_any_element(),
        ];

        div()
            .flex()
            .flex_col()
            .child(group("Theme", theme_rows))
            .child(group("Color", color_rows))
            .children(translucency)
            .child(group("Layout", layout_rows))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_ends_reach_the_range_ends_and_clamp_beyond() {
        let range = (15, 100);
        assert_eq!(slider_value(range, KNOB / 2., 200.), 15);
        assert_eq!(slider_value(range, 200. - KNOB / 2., 200.), 100);
        assert_eq!(slider_value(range, -50., 200.), 15);
        assert_eq!(slider_value(range, 500., 200.), 100);
    }
}
