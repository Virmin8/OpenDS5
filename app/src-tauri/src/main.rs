// SPDX-License-Identifier: AGPL-3.0-only
//! OpenDS5: the window, tray and desktop around `app-core`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod computer;
mod core;
mod ipc;
mod notify;
mod tray;
mod window;

use std::io::Read;
use tauri::Manager;
use tauri::RunEvent;

pub const START_IN_TRAY: &str = "--start-in-tray";
/// The identifier in tauri.conf.json, which the installer gives the shortcut.
#[cfg(windows)]
pub const APP_ID: &str = "io.github.virmin8.opends5";

/// `--install-system` and `--uninstall-system` only run the installer.
fn installer_options(args: &[String]) -> Option<Vec<&str>> {
    let after = |option: &str| {
        let at = args.iter().position(|arg| arg == option)?;
        Some(args[at + 1..].iter().map(String::as_str))
    };
    after("--install-system").map(Iterator::collect)
        .or_else(|| after("--uninstall-system").map(|more| std::iter::once("--uninstall").chain(more).collect()))
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    if std::env::var_os(app::WAITS).is_some() {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
    }
    let context = tauri::generate_context!();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(options) = installer_options(&args) {
        let env = tauri::Env::default();
        let folder = tauri::utils::platform::resource_dir(context.package_info(), &env).unwrap_or_default();
        std::process::exit(app::installer(&app::resources(folder)).run_in_terminal(&options));
    }

    let mut builder = tauri::Builder::default();
    // Test copies with their own settings may run beside the user's app.
    if std::env::var_os("OPENDS5_USER_DATA").is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == START_IN_TRAY) {
                window::show_main(app);
            }
        }));
    }
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .invoke_handler(ipc::handle)
        .setup(|app| {
            computer::prepare_interface();
            app::start(app.handle()).map_err(|error| error as Box<dyn std::error::Error>)
        })
        .build(context)
        .expect("Tauri starts");
    app.run(|app, event| {
        if let RunEvent::ExitRequested { code: None, api, .. } = event {
            // Closing the window leaves the app in the tray.
            api.prevent_exit();
        } else if matches!(event, RunEvent::Exit) && let Some(shared) = app.try_state::<app::App>() {
            shared.backend.stop();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_calls() {
        let options = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            installer_options(&args).map(|options| options.join(" "))
        };
        assert_eq!(options(&["--start-in-tray"]), None);
        assert_eq!(options(&["--install-system", "--yes"]).as_deref(), Some("--yes"));
        assert_eq!(options(&["--uninstall-system", "--purge"]).as_deref(), Some("--uninstall --purge"));
    }
}
