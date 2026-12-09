//! Shortcuts are written as macOS has them. Linux's desktops keep Super for
//! the compositor and use Control where macOS uses ⌘, so there ⌘ becomes
//! Control, and macOS's own Control beside ⌘ becomes Alt and Shift, which no
//! ⌘ shortcut uses together. A Control shortcut on a letter, an editing key
//! on macOS, would take a Linux ⌘ shortcut's place, so it's left out there.

use gpui::{App, KeyBinding};

/// Binds `bindings`, written as macOS has them, as this platform's keys.
pub fn bind(cx: &mut App, bindings: impl IntoIterator<Item = KeyBinding>) {
    #[cfg(any(target_os = "macos", test))]
    cx.bind_keys(bindings);
    #[cfg(not(any(target_os = "macos", test)))]
    {
        let native: Vec<KeyBinding> = bindings
            .into_iter()
            .filter_map(|binding| native_binding(&binding, cx))
            .collect();
        cx.bind_keys(native);
    }
}

#[cfg(not(any(target_os = "macos", test)))]
fn native_binding(binding: &KeyBinding, cx: &App) -> Option<KeyBinding> {
    let strokes: Option<Vec<String>> = binding
        .keystrokes()
        .iter()
        .map(|stroke| Some(native(stroke.inner())?.unparse(gpui::OperatingSystem::Linux)))
        .collect();
    KeyBinding::load(
        &strokes?.join(" "),
        binding.action().boxed_clone(),
        binding.predicate(),
        false,
        None,
        cx,
    )
    .ok()
}

/// What a macOS shortcut's modifiers are on Linux, or `None` for one left out.
pub fn modifiers(mac: gpui::Modifiers, key: &str) -> Option<gpui::Modifiers> {
    if cfg!(target_os = "macos") {
        return Some(mac);
    }
    if mac.platform {
        return Some(gpui::Modifiers {
            control: true,
            alt: mac.alt || mac.control,
            shift: mac.shift || mac.control,
            platform: false,
            function: mac.function,
        });
    }
    let letter = key.len() == 1 && key.chars().all(|c| c.is_ascii_alphabetic());
    (!(mac.control && letter)).then_some(mac)
}

/// A shortcut written as macOS has it, as `bind` binds it here, or `None`
/// where it's left out.
pub fn native(mac: &gpui::Keystroke) -> Option<gpui::Keystroke> {
    if cfg!(any(target_os = "macos", test)) {
        return Some(mac.clone());
    }
    Some(gpui::Keystroke {
        modifiers: modifiers(mac.modifiers, &mac.key)?,
        ..mac.clone()
    })
}

/// A keystroke pressed here, written as macOS has it, as shortcuts are kept:
/// on Linux Control is ⌘. Super, which the compositor keeps, has no place.
pub fn mac_form(pressed: &gpui::Keystroke) -> gpui::Keystroke {
    if cfg!(target_os = "macos") {
        return pressed.clone();
    }
    gpui::Keystroke {
        modifiers: gpui::Modifiers {
            platform: pressed.modifiers.control,
            control: false,
            ..pressed.modifiers
        },
        ..pressed.clone()
    }
}

/// The key that adds to a selection, opens in place of moving and zooms: ⌘
/// on macOS, Control on Linux. Tests press macOS's keys everywhere, as
/// `bind` leaves their shortcuts as macOS has them.
pub fn primary(modifiers: &gpui::Modifiers) -> bool {
    if cfg!(any(target_os = "macos", test)) {
        modifiers.platform
    } else {
        modifiers.control
    }
}

/// Whether the primary key is the only one held, as while it shows the
/// sidebar's numbers.
pub fn primary_alone(modifiers: &gpui::Modifiers) -> bool {
    let alone = if cfg!(any(target_os = "macos", test)) {
        gpui::Modifiers::command()
    } else {
        gpui::Modifiers::control()
    };
    *modifiers == alone
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gpui::Modifiers;

    #[test]
    fn command_becomes_control_and_control_beside_it_becomes_alt_and_shift() {
        let mac = |control, alt, shift, platform| Modifiers {
            control,
            alt,
            shift,
            platform,
            function: false,
        };
        assert_eq!(
            modifiers(mac(false, false, false, true), "c"),
            Some(mac(true, false, false, false))
        );
        // ⌃⌘O and ⌥⌘O stay apart.
        assert_eq!(
            modifiers(mac(true, false, false, true), "o"),
            Some(mac(true, true, true, false))
        );
        assert_eq!(
            modifiers(mac(false, true, false, true), "o"),
            Some(mac(true, true, false, false))
        );
        assert_eq!(modifiers(mac(true, false, false, false), "a"), None);
        assert_eq!(
            modifiers(mac(true, false, false, false), "tab"),
            Some(mac(true, false, false, false))
        );
    }

    #[test]
    fn a_shortcut_recorded_here_keeps_its_keys() {
        let pressed = gpui::Keystroke::parse("ctrl-shift-j").unwrap();
        let kept = mac_form(&pressed);
        assert!(kept.modifiers.platform && !kept.modifiers.control);
        assert_eq!(
            modifiers(kept.modifiers, &kept.key),
            Some(pressed.modifiers)
        );
    }
}
