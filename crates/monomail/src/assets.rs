use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

/// Icons compiled into the binary, named by file stem: `svg().path("inbox")`.
pub struct Assets;

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $(($name, include_bytes!(concat!("../assets/icons/", $name, ".svg")))),*
        ];
    };
}

icons!(
    "add-01",
    "app-window",
    "archive",
    "at-sign",
    "bell-off",
    "bell",
    "bot",
    "calendar",
    "cancel-01",
    "check-hi",
    "chevron-down-hi",
    "chevron-left",
    "chevron-right",
    "clock",
    "cloud-alert",
    "compose",
    "copy",
    "download",
    "drafts",
    "external-link",
    "eye-off",
    "eye",
    "file",
    "filter",
    "folder-01",
    "forward",
    "globe",
    "image",
    "inbox",
    "junk",
    "keyboard",
    "link",
    "lock",
    "mail-open",
    "mail",
    "more",
    "palette",
    "paperclip",
    "pencil",
    "reply-all",
    "reply",
    "rotate-ccw",
    "rotate-cw",
    "search",
    "send",
    "sent",
    "server",
    "settings",
    "shield",
    "sidebar-left",
    "sliders",
    "snooze",
    "stack",
    "star-filled",
    "star",
    "tag",
    "trash",
    "unread",
    "user",
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}
