//! The Monomail app. `main.rs` decodes the command line; the snapshot
//! example builds windows from here.

pub mod assets;
mod bridge;
mod cache;
pub mod commands;
mod composer;
mod format;
#[allow(dead_code, reason = "copied whole from Monodrive's toolkit")]
mod keys;
mod list;
#[allow(dead_code, reason = "copied whole from Monodrive's toolkit")]
mod motion;
#[allow(dead_code, reason = "copied whole from Monodrive's toolkit")]
mod native_view;
#[allow(dead_code, reason = "copied whole from Monodrive's toolkit")]
mod palettes;
pub mod preferences;
mod reader;
mod session;
mod settings;
mod sidebar;
#[allow(dead_code, reason = "copied whole from Monodrive's toolkit")]
mod text_field;
#[allow(dead_code, reason = "copied whole from Monodrive's toolkit")]
mod theme;
#[allow(dead_code, reason = "copied whole from Monodrive's toolkit")]
mod traffic_lights;
#[cfg(target_os = "macos")]
mod web;
pub mod window;

use commands::{CloseWindow, Hide, HideOthers, Minimize, NewWindow, Quit, ShowAll};
use gpui::{
    App, Entity, Focusable, Global, Pixels, Render, TitlebarOptions, Window,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, point, prelude::*, px, size,
};
use monomail_core::service::Mail;
use monomail_core::sync::{Event, Options};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// What every window shares: the mail, and who hears what syncing says.
#[derive(Clone)]
pub struct Shared {
    pub mail: Arc<Mail>,
    pub hub: Hub,
}

impl Global for Shared {}

/// Passes sync's events, which arrive on its threads, to each window.
#[derive(Clone, Default)]
pub struct Hub(Arc<Mutex<Vec<async_channel::Sender<Event>>>>);

impl Hub {
    pub fn say(&self, event: Event) {
        let mut heard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        heard.retain(|window| window.try_send(event.clone()).is_ok());
    }

    pub fn listen(&self) -> async_channel::Receiver<Event> {
        let (send, receive) = async_channel::unbounded();
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(send);
        receive
    }
}

/// What Wayland and X11 know the windows by.
pub(crate) const APP_ID: &str = if monomail_core::DEV {
    "monomail-dev"
} else {
    "monomail"
};

/// How often mail is fetched when the server can't push.
const EVERY: Duration = Duration::from_secs(5 * 60);

/// Opens the app.
pub fn run() {
    let platform = gpui_platform::current_platform(false);
    let app = gpui::Application::with_platform(platform).with_assets(assets::Assets);
    // The Dock icon brings back the window that closed last.
    app.on_reopen(|cx| {
        if cx.windows().is_empty() && cx.has_global::<Shared>() {
            open_window_with(session::last_closed(cx), cx);
        }
    });
    app.run(move |cx: &mut App| {
        preferences::init(cx);
        cx.set_reduce_motion(motion::system_reduces());
        let hub = Hub::default();
        let heard = hub.clone();
        let Some(dir) = monomail_core::support_dir() else {
            eprintln!("monomail: no home folder");
            cx.quit();
            return;
        };
        let mail = match Mail::open(
            &dir,
            Options {
                watch: true,
                every: Some(EVERY),
            },
            Arc::new(move |event| heard.say(event)),
        ) {
            Ok(mail) => Arc::new(mail),
            Err(e) => {
                eprintln!("monomail: {}", e.message);
                cx.quit();
                return;
            }
        };
        bridge::ensure(mail.clone(), cx);
        cx.set_global(Shared { mail, hub });
        commands::apply(cx);
        commands::menus(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        cx.on_action(|_: &NewWindow, cx| open_window_with(None, cx));
        cx.on_action(|_: &CloseWindow, cx| on_front_window(cx, Window::remove_window));
        cx.on_action(|_: &Minimize, cx| on_front_window(cx, |window| window.minimize_window()));
        cx.on_window_closed(|cx, window| {
            session::forget(window.as_u64(), cx);
            // On macOS mail keeps syncing with no window open, as Finder
            // keeps running; the Dock brings one back. Elsewhere nothing
            // would, so the app ends with its last window.
            if cx.windows().is_empty() && !cfg!(target_os = "macos") {
                cx.quit();
            }
        })
        .detach();
        let saved = session::path().and_then(|path| {
            let saved = session::load(&path);
            session::init(path, cx);
            saved
        });
        match saved {
            Some(saved) => {
                for state in saved.windows {
                    open_window_with(Some(state), cx);
                }
            }
            None => open_window_with(None, cx),
        }
    });
}

/// Runs `act` on the window in front once the command that asked returns.
fn on_front_window(cx: &mut App, act: impl FnOnce(&mut Window) + 'static) {
    if let Some(front) = cx.active_window() {
        cx.defer(move |cx| {
            let _ = front.update(cx, |_, window, _| act(window));
        });
    }
}

/// Opens a mail window, moved along from the ones already showing.
pub fn open_window(cx: &mut App) {
    open_window_with(None, cx);
}

/// Opens a mail window on `state`, where it was if that's still on a
/// screen, or else moved along from the ones already showing.
fn open_window_with(state: Option<session::WindowState>, cx: &mut App) {
    let saved = state.as_ref().and_then(|s| s.frame).and_then(|f| {
        let bounds = gpui::Bounds::new(point(px(f.x), px(f.y)), size(px(f.width), px(f.height)));
        // At least a corner of it on a screen still connected.
        cx.displays()
            .iter()
            .any(|d| d.bounds().intersects(&bounds))
            .then_some(WindowBounds::Windowed(bounds))
    });
    let bounds = saved.or_else(|| cascaded(px(1280.), px(820.), cx));
    let opened = cx.open_window(options(bounds, size(px(720.), px(440.))), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = window::MailWindow::new(window, cx);
            if let Some(state) = &state {
                view.restore(state, cx);
            }
            view
        });
        dress(&view, window, cx);
        view
    });
    if let Err(e) = opened {
        eprintln!("monomail: couldn't open a window: {e}");
    }
}

/// Opens one conversation in a window of its own, to read beside the list.
pub(crate) fn open_message_window(message: monomail_core::model::MessageId, cx: &mut App) {
    let bounds = cascaded(px(760.), px(820.), cx);
    let opened = cx.open_window(options(bounds, size(px(440.), px(320.))), |window, cx| {
        let view = cx.new(|cx| {
            let mut view = window::MailWindow::new(window, cx);
            view.solo(message, cx);
            view
        });
        dress(&view, window, cx);
        view
    });
    if let Err(e) = opened {
        eprintln!("monomail: couldn't open a window: {e}");
    }
}

/// Opens `draft` in a window of its own, to write beside the list.
pub(crate) fn open_composer_window(draft: monomail_core::compose::Draft, cx: &mut App) {
    let shared = cx.global::<Shared>().clone();
    let accounts = shared.mail.accounts();
    let bounds = cascaded(px(680.), px(720.), cx);
    let opened = cx.open_window(options(bounds, size(px(420.), px(360.))), |window, cx| {
        let composer = cx.new(|cx| {
            let mut composer =
                composer::Composer::new(shared.mail.clone(), accounts, draft, window, cx);
            composer.popped = true;
            composer
        });
        let view = cx.new(|cx| ComposerWindow::new(composer, window, cx));
        dress(&view, window, cx);
        view
    });
    if let Err(e) = opened {
        eprintln!("monomail: couldn't open a window: {e}");
    }
}

/// Shows a toast in a window with the list, for what a popped-out window
/// did as it closed.
pub(crate) fn toast_in_main_window(
    text: String,
    undo: Option<monomail_core::actions::Undo>,
    outbox: Option<i64>,
    error: bool,
    cx: &mut App,
) {
    let front = cx
        .active_window()
        .and_then(|w| w.downcast::<window::MailWindow>());
    let windows = front.into_iter().chain(
        cx.windows()
            .into_iter()
            .filter_map(|w| w.downcast::<window::MailWindow>()),
    );
    for handle in windows.collect::<Vec<_>>() {
        let shown = handle.update(cx, |this, _, cx| {
            if this.solo {
                return false;
            }
            this.show_toast(text.clone(), undo.clone(), outbox, error, cx);
            true
        });
        if matches!(shown, Ok(true)) {
            return;
        }
    }
}

/// A window's frame, `width` by `height` at most, moved along from the
/// windows already showing.
fn cascaded(width: Pixels, height: Pixels, cx: &App) -> Option<WindowBounds> {
    let others = cx.windows().len() as f32;
    cx.primary_display()
        .or_else(|| cx.displays().into_iter().next())
        .map(|display| {
            let screen = display.visible_bounds();
            let width = width.min(screen.size.width * 0.9);
            let height = height.min(screen.size.height * 0.9);
            let mut bounds = gpui::Bounds::centered_at(screen.center(), size(width, height));
            bounds.origin.x += px(24. * others);
            bounds.origin.y += px(24. * others);
            WindowBounds::Windowed(bounds)
        })
}

/// Every Monomail window's look: a blurred backdrop and a title bar the app
/// draws itself.
fn options(bounds: Option<WindowBounds>, min: gpui::Size<Pixels>) -> WindowOptions {
    WindowOptions {
        window_bounds: bounds,
        window_min_size: Some(min),
        window_background: WindowBackgroundAppearance::Blurred,
        app_id: Some(APP_ID.into()),
        app_owns_titlebar_drag: true,
        titlebar: Some(TitlebarOptions {
            title: Some("Monomail".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.), px((theme::TITLE_BAR_HEIGHT - 14.) / 2.))),
        }),
        ..Default::default()
    }
}

/// Focuses a new window's view, keeps its traffic lights in place and
/// redraws it when the system appearance changes.
fn dress<V: Focusable + Render>(view: &Entity<V>, window: &mut Window, cx: &mut App) {
    window.focus(&view.focus_handle(cx), cx);
    traffic_lights::pin(window, theme::TITLE_BAR_HEIGHT * window.content_zoom());
    view.update(cx, |_, cx| {
        cx.observe_window_activation(window, |_, window, _| {
            traffic_lights::pin(window, theme::TITLE_BAR_HEIGHT * window.content_zoom());
        })
        .detach();
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
    });
    window.activate_window();
}

/// A draft in a window of its own. It closes once the message is on its
/// way or the draft is put away; what Undo Send needs shows in the list's
/// window.
struct ComposerWindow {
    composer: Entity<composer::Composer>,
    problem: Option<String>,
}

impl ComposerWindow {
    fn new(
        composer: Entity<composer::Composer>,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        cx.subscribe_in(
            &composer,
            window,
            |this, _, event: &composer::ComposerEvent, window, cx| match event {
                composer::ComposerEvent::Queued {
                    outbox,
                    subject,
                    delayed,
                } => {
                    let subject = window::short(subject);
                    let text = if *delayed {
                        format!("Sending “{subject}”…")
                    } else {
                        format!("Scheduled “{subject}”")
                    };
                    toast_in_main_window(text, None, Some(*outbox), false, cx);
                    window.remove_window();
                }
                composer::ComposerEvent::Closed => window.remove_window(),
                composer::ComposerEvent::Problem(text) => {
                    this.problem = Some(text.clone());
                    cx.notify();
                }
                // Already in a window of its own.
                composer::ComposerEvent::PopOut(_) => {}
            },
        )
        .detach();
        composer.update(cx, |composer, cx| composer.focus_first(window, cx));
        Self {
            composer,
            problem: None,
        }
    }
}

impl Focusable for ComposerWindow {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl Render for ComposerWindow {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        gpui::div()
            .relative()
            .size_full()
            .font_family(theme::UI_FONT)
            .text_color(theme::content(1.))
            .child(self.composer.clone())
            .when_some(self.problem.clone(), |d, problem| {
                d.child(
                    gpui::div()
                        .id("problem")
                        .absolute()
                        .bottom(px(64.))
                        .left(px(16.))
                        .right(px(16.))
                        .px_3()
                        .py_2()
                        .rounded(px(theme::RADIUS_ROW))
                        .bg(theme::danger().opacity(0.9))
                        .text_color(gpui::white())
                        .text_size(px(theme::TEXT_SMALL))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.problem = None;
                            cx.notify();
                        }))
                        .child(problem),
                )
            })
    }
}
