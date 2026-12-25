// Keep a console for debug logs. Release builds run without a console.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod bangs;
mod calc;
mod channel;
mod commands;
mod config;
mod config_write;
#[path = "dock/status_options.rs"]
mod status_options;

mod deferred;
mod dock;
mod download;
mod drag;
mod draw_guard;
mod editor;
mod files;
mod flicker_log;
mod frame;
mod history;
mod hotkey;
mod image_decode;
mod indexer;
mod install;
mod launch;
mod messages;
mod migration;
mod minimize;
mod morph;
mod motion;
mod native_settings;
mod panic_log;
mod plugins;
mod render;
mod screens;
mod search;
mod settings_config;
mod settings_system;
mod surface;
mod system;
mod taskbar;
mod theme;
mod tray;
mod tray_host;
mod update;
mod update_notice;
mod util;
mod whats_new_seen;
mod win_key;

fn main() {
    // A copy outside an install folder, say in Downloads, loads DLLs by name
    // from System32 only, never from the folder beside it. Installed copies
    // keep Windows' usual search so shell extensions find their own DLLs.
    if !install::standalone::installed_location() {
        unsafe {
            use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
            let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
        }
    }
    let args: Vec<String> = std::env::args().collect();
    if !install::standalone::isolated() {
        panic_log::install();
    }
    match install::standalone::dispatch(&args) {
        Ok(true) => return,
        Err(error) => {
            install::standalone::report_error(&args, &error);
            std::process::exit(1);
        }
        Ok(false) => {}
    }
    match migration::dispatch(&args) {
        Ok(true) => return,
        Err(error) => {
            util::error_box(&error);
            return;
        }
        Ok(false) => {}
    }
    if args.iter().any(|a| a == "--settings-native-preview")
        || (args.iter().any(|a| a == "--settings") && args.iter().any(|a| a == "--config"))
    {
        if let Err(e) = native_settings::preview(&args) {
            #[cfg(debug_assertions)]
            if args.iter().any(|arg| arg == "--shot") {
                eprintln!("{}", e.message());
                std::process::exit(1);
            }
            util::error_box(&e.message());
        }
        return;
    }
    if args.iter().any(|a| a == "--check-updates") {
        std::process::exit(update::check_hidden(args.iter().any(|a| a == "--manual")));
    }
    update::remove_old_files();
    if taskbar::dispatch_watchdog() {
        return;
    }
    if let Err(e) = app::run() {
        util::error_box(&format!("Wisp could not start:\n{}", e.message()));
    }
    update::finish_restart();
}
