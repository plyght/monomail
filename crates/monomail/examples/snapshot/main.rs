//! Draws the mail window to PNGs through GPUI's headless renderer, over a
//! made-up mailbox, so agents and people can look at a UI change without
//! anyone's mail on screen.
//!
//! `cargo run -p monomail --example snapshot` writes, in `target/snapshots`:
//! `inbox.png`, the unified inbox; `thread.png`, a conversation of three;
//! `html.png`, an HTML message with its remote images blocked;
//! `attachment.png`; `invite.png`, a calendar invitation; `newsletter.png`,
//! with its unsubscribe offer; `several.png`, three selected; `compose.png`;
//! `settings.png`; `appearance.png`; `search.png`, the list searched; `menu.png`, a right click's menu; `no-sidebar.png`;
//! and `toast.png`, an archive with its undo. Then all of it again, light,
//! in `target/snapshots/light`.

mod made_up;

use gpui::{Action, AppContext, HeadlessAppContext as Cx, WindowHandle, px, size};
use monomail::commands::{
    Archive, Compose, ExtendNext, OpenAppearance, OpenSettings, SelectNext, SelectPrevious,
    ToggleSidebar,
};
use monomail::preferences::{Preferences, Theme};
use monomail::window::MailWindow;
use monomail::{Hub, Shared};
use monomail_core::service::Mail;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn main() -> gpui::Result<()> {
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/snapshots");
    for (theme, folder) in [
        (Theme::Dark, out.clone()),
        (Theme::Light, out.join("light")),
    ] {
        std::fs::create_dir_all(&folder)?;
        shoot(&folder, theme)?;
    }
    Ok(())
}

fn shoot(out: &Path, theme: Theme) -> gpui::Result<()> {
    let scratch = tempfile::tempdir()?;
    let store = made_up::fill(scratch.path())?;
    let mail = Arc::new(Mail::offline(scratch.path(), store));
    let mut cx = Cx::with_platform(
        gpui_platform::bench_text_system(),
        Arc::new(monomail::assets::Assets),
        gpui_platform::current_headless_renderer,
    );
    let base = Preferences {
        theme,
        ..Preferences::default()
    };
    cx.update(|cx| {
        cx.set_global(base.clone());
        cx.set_global(Shared {
            mail,
            hub: Hub::default(),
        });
        monomail::commands::apply(cx);
    });

    let window = open(&mut cx)?;
    save(&mut cx, window, out, "inbox")?;
    act(&mut cx, window, &SelectNext)?;
    save(&mut cx, window, out, "thread")?;
    steps(&mut cx, window, 3)?;
    save(&mut cx, window, out, "html")?;
    steps(&mut cx, window, 1)?;
    save(&mut cx, window, out, "attachment")?;
    steps(&mut cx, window, 3)?;
    save(&mut cx, window, out, "newsletter")?;
    steps(&mut cx, window, 2)?;
    save(&mut cx, window, out, "invite")?;
    act(&mut cx, window, &SelectPrevious)?;
    act(&mut cx, window, &ExtendNext)?;
    act(&mut cx, window, &ExtendNext)?;
    save(&mut cx, window, out, "several")?;
    act(&mut cx, window, &SelectPrevious)?;
    act(&mut cx, window, &Archive)?;
    save(&mut cx, window, out, "toast")?;

    let window = open(&mut cx)?;
    act(&mut cx, window, &Compose)?;
    save(&mut cx, window, out, "compose")?;

    let window = open(&mut cx)?;
    act(&mut cx, window, &OpenSettings)?;
    save(&mut cx, window, out, "settings")?;

    let window = open(&mut cx)?;
    act(&mut cx, window, &OpenAppearance)?;
    save(&mut cx, window, out, "appearance")?;

    let window = open(&mut cx)?;
    cx.update_window(window.into(), |root, _, cx| {
        let root = root.downcast::<MailWindow>().expect("a mail window");
        root.update(cx, |this, cx| this.search_for("Kyoto", cx));
    })?;
    save(&mut cx, window, out, "search")?;

    let window = open(&mut cx)?;
    cx.update_window(window.into(), |root, window, cx| {
        let root = root.downcast::<MailWindow>().expect("a mail window");
        root.update(cx, |this, cx| {
            this.open_row_menu(1, gpui::point(px(700.), px(260.)), window, cx)
        });
    })?;
    save(&mut cx, window, out, "menu")?;

    let window = open(&mut cx)?;
    act(&mut cx, window, &ToggleSidebar)?;
    save(&mut cx, window, out, "no-sidebar")?;
    Ok(())
}

fn open(cx: &mut Cx) -> gpui::Result<WindowHandle<MailWindow>> {
    let window = cx.open_window(size(px(1280.), px(820.)), |window, cx| {
        cx.new(|cx| MailWindow::new(window, cx))
    })?;
    cx.run_until_parked();
    Ok(window)
}

fn steps(cx: &mut Cx, window: WindowHandle<MailWindow>, count: usize) -> gpui::Result<()> {
    for _ in 0..count {
        act(cx, window, &SelectNext)?;
    }
    Ok(())
}

fn act(cx: &mut Cx, window: WindowHandle<MailWindow>, action: &dyn Action) -> gpui::Result<()> {
    cx.update_window(window.into(), |_, window, cx| {
        window.dispatch_action(action.boxed_clone(), cx);
        window.refresh();
    })?;
    cx.run_until_parked();
    Ok(())
}

fn save(cx: &mut Cx, window: WindowHandle<MailWindow>, out: &Path, name: &str) -> gpui::Result<()> {
    // Entrances run on the executor's clock, which only moves when told to.
    cx.advance_clock(Duration::from_millis(400));
    cx.update_window(window.into(), |_, window, _| window.refresh())?;
    cx.run_until_parked();
    let path = out.join(format!("{name}.png"));
    cx.capture_screenshot(window.into())?.save(&path)?;
    println!("{}", path.display());
    Ok(())
}
