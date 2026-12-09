//! Native views drawn above GPUI's layer: the preview's players, web page and
//! Quick Look view on macOS. Linux hosts none, so there's nothing for
//! floating cards to cut holes in.

#[cfg_attr(target_os = "macos", path = "native_view/macos.rs")]
#[cfg_attr(target_os = "linux", path = "native_view/linux.rs")]
mod platform;
pub use platform::*;
