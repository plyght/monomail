//! How the app looks and is laid out, saved beside the mail as JSON.

use gpui::{App, Global, Task};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Dark,
    Light,
}

/// How much of a message the list shows under its subject.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Preview {
    None,
    One,
    Two,
}

/// When the reader pane takes its place beside the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReaderPane {
    /// Only while a conversation is open; the list has the room otherwise.
    #[default]
    WhenReading,
    Always,
}

/// The panes as rounded cards with space between, or edge to edge, as in
/// Monodrive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStyle {
    #[default]
    Rounded,
    Boxy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub theme: Theme,
    /// A preset from `palettes::PALETTES`.
    pub palette: String,
    /// `None` uses the palette's accent.
    pub accent: Option<u32>,
    pub hue: u32,
    pub saturation: u32,
    pub dark_lightness: u32,
    pub sidebar_opacity: u32,
    pub main_pane_glass: bool,
    /// Percent.
    pub ui_scale: u32,
    pub sidebar_width: f32,
    pub list_width: f32,
    pub show_sidebar: bool,
    pub preview: Preview,
    /// Opening a conversation marks it read.
    pub mark_read_on_open: bool,
    /// After archiving or deleting what's open, open the next older one.
    pub advance_to_older: bool,
    /// Ask before sending a message that mentions an attachment it hasn't.
    pub check_attachments: bool,
    pub reader_pane: ReaderPane,
    pub workspace_style: WorkspaceStyle,
}

impl Preferences {
    /// Picks a color preset, and tints the surfaces as it does.
    pub fn apply_palette(&mut self, id: &str) {
        // design: reads the preset's own color, not one the UI paints.
        let surface: gpui::Hsla = gpui::rgb(crate::palettes::palette(id, false).surface).into();
        self.hue = (surface.h * 360.).round() as u32;
        self.saturation = (surface.s * 100.).round() as u32;
        self.dark_lightness = ((surface.l * 100.).round() as u32).min(30);
        self.palette = id.into();
    }
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            palette: "default".into(),
            accent: None,
            hue: 240,
            saturation: 0,
            dark_lightness: 9,
            sidebar_opacity: 85,
            main_pane_glass: true,
            ui_scale: 100,
            sidebar_width: 228.,
            list_width: 380.,
            show_sidebar: true,
            preview: Preview::Two,
            mark_read_on_open: true,
            advance_to_older: true,
            check_attachments: true,
            reader_pane: ReaderPane::WhenReading,
            workspace_style: WorkspaceStyle::Rounded,
        }
    }
}

impl Global for Preferences {}

pub const SIDEBAR_WIDTHS: std::ops::RangeInclusive<f32> = 180.0..=360.0;
pub const LIST_WIDTHS: std::ops::RangeInclusive<f32> = 280.0..=640.0;

fn path() -> Option<PathBuf> {
    Some(monomail_core::support_dir()?.join("preferences.json"))
}

fn load() -> Preferences {
    path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(prefs: &Preferences) {
    let (Some(path), Ok(json)) = (path(), serde_json::to_vec_pretty(prefs)) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = monomail_core::write_atomically(&path, &json);
}

/// The save waiting out a burst of changes, such as a divider's drag.
struct PendingSave(#[allow(dead_code)] Task<()>);
impl Global for PendingSave {}

const SAVE_DELAY: Duration = Duration::from_millis(300);

pub fn init(cx: &mut App) {
    cx.set_global(load());
    cx.on_app_quit(|cx| {
        let prefs = cx.global::<Preferences>().clone();
        async move { save(&prefs) }
    })
    .detach();
}

/// Changes preferences, repaints whatever observes them, and saves shortly
/// after, off the UI thread.
pub fn update(cx: &mut App, change: impl FnOnce(&mut Preferences)) {
    let mut prefs = cx.global::<Preferences>().clone();
    change(&mut prefs);
    if prefs == *cx.global::<Preferences>() {
        return;
    }
    cx.set_global(prefs.clone());
    let timer = cx.background_executor().timer(SAVE_DELAY);
    let task = cx.background_executor().spawn(async move {
        timer.await;
        save(&prefs);
    });
    cx.set_global(PendingSave(task));
}
