/// A shortcut on the platform's main modifier: Cmd on macOS, Ctrl elsewhere.
macro_rules! shortcut {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

pub mod button;
pub mod controls;
pub mod file_drop;
pub mod format;
pub mod icon;
pub mod image_client;
pub mod input;
pub mod log_panel;
pub mod markdown;
pub mod mod_card;
pub mod overlay;
pub mod profile_icon;
pub mod scroll;
pub mod select;
pub mod stars_background;
pub mod tooltip;
pub mod window_frame;

/// Key bindings and state the components need.
pub fn init(cx: &mut gpui::App) {
    input::init(cx);
    select::init(cx);
    log_panel::init(cx);
    overlay::init(cx);
}
