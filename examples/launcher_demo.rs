#![allow(dead_code)]
#[path = "../src/app.rs"]
mod app;
#[path = "../src/bangs.rs"]
mod bangs;
#[path = "../src/calc.rs"]
mod calc;
#[path = "../src/commands/mod.rs"]
mod commands;
#[path = "../src/config.rs"]
mod config;
#[path = "../src/config_write.rs"]
mod config_write;
#[path = "../src/image_decode.rs"]
mod image_decode;
#[path = "../src/native_settings.rs"]
mod native_settings;
#[path = "../src/settings_config.rs"]
mod settings_config;
#[path = "../src/settings_system.rs"]
mod settings_system;
#[path = "../src/dock/status_options.rs"]
mod status_options;

#[path = "../src/deferred.rs"]
mod deferred;
#[path = "../src/dock.rs"]
mod dock;
#[path = "../src/download.rs"]
mod download;
#[path = "../src/drag.rs"]
mod drag;
#[path = "../src/draw_guard.rs"]
mod draw_guard;
#[path = "../src/editor.rs"]
mod editor;
#[path = "../src/files.rs"]
mod files;
#[path = "../src/flicker_log.rs"]
mod flicker_log;
#[path = "../src/frame.rs"]
mod frame;
#[path = "../src/history.rs"]
mod history;
#[path = "../src/hotkey.rs"]
mod hotkey;
#[path = "../src/indexer.rs"]
mod indexer;
#[path = "../src/install.rs"]
mod install;
#[path = "../src/launch.rs"]
mod launch;
#[path = "../src/messages.rs"]
mod messages;
#[path = "../src/migration.rs"]
mod migration;
#[path = "../src/minimize.rs"]
mod minimize;
#[path = "../src/morph.rs"]
mod morph;
#[path = "../src/motion.rs"]
mod motion;
#[path = "../src/panic_log.rs"]
#[allow(dead_code)]
mod panic_log;
#[path = "../src/plugins/mod.rs"]
mod plugins;
#[path = "../src/render.rs"]
mod render;
#[path = "../src/screens.rs"]
mod screens;
#[path = "../src/search.rs"]
mod search;
#[path = "../src/surface/mod.rs"]
mod surface;
#[path = "../src/system.rs"]
mod system;
#[path = "../src/taskbar.rs"]
mod taskbar;
#[path = "../src/theme.rs"]
mod theme;
#[path = "../src/tray.rs"]
mod tray;
#[path = "../src/tray_host.rs"]
mod tray_host;
#[path = "../src/update.rs"]
mod update;
#[path = "../src/update_notice.rs"]
mod update_notice;
#[path = "../src/util.rs"]
mod util;
#[path = "../src/whats_new_seen.rs"]
mod whats_new_seen;
#[path = "../src/win_key.rs"]
mod win_key;
mod channel {
    use windows::core::{PCWSTR, w};
    pub const NATIVE_SETTINGS_MESSAGE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 10;
    pub const SETTINGS_CLASS: PCWSTR = w!("Wisp.Capture.Settings.Native");
    pub const NIGHTLY: bool = true;
    pub const NAME: &str = "Wisp capture";
    pub const DATA_DIR: &str = "wisp-demo";
    pub const LAUNCHER_CLASS: PCWSTR = w!("Wisp.Capture.Launcher");
    pub const INSTANCE_MUTEX: PCWSTR = w!("Local\\Wisp.Capture.SingleInstance");
    pub const RUN_VALUE: PCWSTR = w!("Wisp capture");
}
fn main() {
    if let Err(e) = app::run() {
        eprintln!("{e}");
    }
}
