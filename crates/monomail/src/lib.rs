//! The Monomail app. `main.rs` decodes the command line; the snapshot
//! example builds windows from here.

pub mod assets;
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
    App, Focusable, Global, TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, point, prelude::*, px, size,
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
        cx.set_global(Shared { mail, hub });
        commands::apply(cx);
        commands::menus(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        cx.on_action(|_: &NewWindow, cx| open_window(cx));
        cx.on_action(|_: &CloseWindow, cx| on_front_window(cx, Window::remove_window));
        cx.on_action(|_: &Minimize, cx| on_front_window(cx, |window| window.minimize_window()));
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        open_window(cx);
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
    let others = cx.windows().len() as f32;
    let bounds = cx
        .primary_display()
        .or_else(|| cx.displays().into_iter().next())
        .map(|display| {
            let screen = display.visible_bounds();
            let width = px(1280.).min(screen.size.width * 0.9);
            let height = px(820.).min(screen.size.height * 0.9);
            let mut bounds = gpui::Bounds::centered_at(screen.center(), size(width, height));
            bounds.origin.x += px(24. * others);
            bounds.origin.y += px(24. * others);
            WindowBounds::Windowed(bounds)
        });
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: bounds,
            window_min_size: Some(size(px(720.), px(440.))),
            window_background: WindowBackgroundAppearance::Blurred,
            app_id: Some(APP_ID.into()),
            app_owns_titlebar_drag: true,
            titlebar: Some(TitlebarOptions {
                title: Some("Monomail".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(
                    px(12.),
                    px((theme::TITLE_BAR_HEIGHT - 14.) / 2.),
                )),
            }),
            ..Default::default()
        },
        |window, cx| {
            let view = cx.new(|cx| window::MailWindow::new(window, cx));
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
            view
        },
    );
    if let Err(e) = opened {
        eprintln!("monomail: couldn't open a window: {e}");
    }
}
