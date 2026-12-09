//! Runs the real app in a real window over made-up mail, steps through its
//! states and screenshots each with `screencapture`: what the headless
//! snapshot can't draw, such as the WebKit view HTML mail sits in.
//!
//! `cargo run -p monomail --example tour -- <folder>` writes PNGs to
//! `<folder>`, dark and then light. macOS only; set `MONOMAIL_SUPPORT_DIR` to
//! a temp folder so preferences land there.

#[cfg(target_os = "macos")]
#[path = "../snapshot/made_up.rs"]
mod made_up;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("The tour runs on macOS; use the snapshot example elsewhere.");
}

#[cfg(target_os = "macos")]
fn main() {
    mac::run();
}

#[cfg(target_os = "macos")]
mod mac {
    use super::made_up;
    use gpui::{Action, AnyWindowHandle, App, AppContext, AsyncApp, WindowHandle};
    use monomail::commands::{
        Archive, CloseComposer, Compose, ExtendNext, OpenInNewWindow, OpenSettings, SelectNext,
        SelectPrevious,
    };
    use monomail::preferences::{Preferences, Theme};
    use monomail::window::MailWindow;
    use monomail::{Hub, Shared};
    use monomail_core::service::Mail;
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    pub fn run() {
        let out = PathBuf::from(
            std::env::args()
                .nth(1)
                .unwrap_or_else(|| "target/tour".into()),
        );
        std::fs::create_dir_all(&out).expect("the output folder");
        let scratch = tempfile::tempdir().expect("a temp folder");
        let store = made_up::fill(scratch.path()).expect("made-up mail");
        let mail = Arc::new(Mail::offline(scratch.path(), store));
        let platform = gpui_platform::current_platform(false);
        gpui::Application::with_platform(platform)
            .with_assets(monomail::assets::Assets)
            .run(move |cx: &mut App| {
                cx.set_global(Preferences {
                    theme: Theme::Dark,
                    ..Preferences::default()
                });
                cx.set_global(Shared {
                    mail,
                    hub: Hub::default(),
                });
                monomail::commands::apply(cx);
                monomail::open_window(cx);
                cx.activate(true);
                let window = cx.windows()[0]
                    .downcast::<MailWindow>()
                    .expect("a mail window");
                cx.spawn(async move |cx| {
                    for (theme, folder) in [
                        (Theme::Dark, out.clone()),
                        (Theme::Light, out.join("light")),
                    ] {
                        std::fs::create_dir_all(&folder).expect("the output folder");
                        let _ = cx.update(|cx| {
                            cx.set_global(Preferences {
                                theme,
                                ..Preferences::default()
                            });
                            cx.refresh_windows();
                        });
                        tour(cx, window, &folder).await;
                    }
                    let _ = cx.update(|cx| cx.quit());
                    drop(scratch);
                })
                .detach();
            });
    }

    async fn tour(cx: &mut AsyncApp, window: WindowHandle<MailWindow>, out: &std::path::Path) {
        // From the top of the list, whatever the last pass left selected.
        for _ in 0..12 {
            act(cx, window, &SelectPrevious);
        }
        shot(cx, window, out, "thread").await;
        for _ in 0..3 {
            act(cx, window, &SelectNext);
        }
        shot(cx, window, out, "html").await;
        // The web view draws in its own process; a second look tells a slow
        // first paint from one that never comes.
        shot(cx, window, out, "html-later").await;
        act(cx, window, &SelectNext);
        shot(cx, window, out, "attachment").await;
        for _ in 0..3 {
            act(cx, window, &SelectNext);
        }
        shot(cx, window, out, "newsletter").await;
        for _ in 0..2 {
            act(cx, window, &SelectNext);
        }
        shot(cx, window, out, "invite").await;
        act(cx, window, &SelectPrevious);
        act(cx, window, &ExtendNext);
        act(cx, window, &ExtendNext);
        shot(cx, window, out, "several").await;
        act(cx, window, &SelectPrevious);
        act(cx, window, &Archive);
        shot(cx, window, out, "toast").await;
        act(cx, window, &monomail::commands::Undo);
        act(cx, window, &Compose);
        shot(cx, window, out, "compose").await;
        act(cx, window, &CloseComposer);
        act(cx, window, &OpenSettings);
        shot(cx, window, out, "settings").await;
        act(cx, window, &monomail::commands::Cancel);
        let _ = window.update(cx, |this, _, cx| this.search_for("Kyoto", cx));
        shot(cx, window, out, "search").await;
        let _ = window.update(cx, |this, _, cx| this.search_for("", cx));
        // A conversation in a window of its own, beside the list.
        act(cx, window, &SelectNext);
        act(cx, window, &OpenInNewWindow);
        let popped = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .filter_map(|w| w.downcast::<MailWindow>())
                .find(|w| *w != window)
        });
        if let Some(popped) = popped {
            shot(cx, popped, out, "pop-out").await;
            let _ = popped.update(cx, |_, window, _| window.remove_window());
        }
    }

    fn act(cx: &mut AsyncApp, window: WindowHandle<MailWindow>, action: &dyn Action) {
        let _ = window.update(cx, |_, window, cx| {
            window.dispatch_action(action.boxed_clone(), cx);
            window.refresh();
        });
    }

    /// Lets the step settle, then captures the window alone, shadow and all.
    async fn shot(
        cx: &mut AsyncApp,
        window: WindowHandle<MailWindow>,
        out: &std::path::Path,
        name: &str,
    ) {
        cx.background_executor()
            .timer(Duration::from_millis(1500))
            .await;
        let handle: AnyWindowHandle = window.into();
        let Ok(number) = cx.update_window(handle, |_, window, _| window_number(window)) else {
            return;
        };
        let path = out.join(format!("{name}.png"));
        let status = std::process::Command::new("screencapture")
            .args(["-x", "-o", "-l", &number.to_string()])
            .arg(&path)
            .status();
        println!("{} {:?}", path.display(), status.map(|s| s.success()));
    }

    fn window_number(window: &gpui::Window) -> isize {
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return 0;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return 0;
        };
        // SAFETY: GPUI's AppKit handle points at its live content view.
        let view = unsafe { &*appkit.ns_view.as_ptr().cast::<NSView>() };
        view.window().map_or(0, |w| w.windowNumber())
    }
}
