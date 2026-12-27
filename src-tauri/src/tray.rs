//! The tray icon, close-to-tray, start with Windows and system
//! notifications. The window hides instead of closing when the user asks
//! for it, so the watcher keeps running in the background.

use crate::schedule;
use crate::AppState;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Window, WindowEvent};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_notification::NotificationExt;

static QUITTING: AtomicBool = AtomicBool::new(false);

/// The tray menu, with one Eject line per connected drive.
fn menu(app: &AppHandle, drives: &[(String, String)]) -> tauri::Result<Menu<tauri::Wry>> {
    let m = Menu::new(app)?;
    m.append(&MenuItem::with_id(app, "open", "Open Vault Backup", true, None::<&str>)?)?;
    m.append(&MenuItem::with_id(app, "pending", "What waits", true, None::<&str>)?)?;
    m.append(&MenuItem::with_id(app, "activity", "What's running", true, None::<&str>)?)?;
    if !drives.is_empty() {
        m.append(&PredefinedMenuItem::separator(app)?)?;
        for (id, name) in drives {
            // "&" marks a shortcut letter in a Windows menu.
            m.append(&MenuItem::with_id(app, format!("eject:{id}"), format!("Eject {}", name.replace('&', "&&")), true, None::<&str>)?)?;
        }
        m.append(&PredefinedMenuItem::separator(app)?)?;
    }
    m.append(&MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?)?;
    Ok(m)
}

/// Drives came or went: bring the Eject lines up to date.
pub fn sync_drives(app: &AppHandle, locs: &[crate::models::Location]) {
    let drives: Vec<(String, String)> = locs.iter().filter(|l| l.online && !matches!(l.kind.as_str(), "cloud" | "ignored" | "computer") && !crate::watch::is_system_drive(&l.root_path.chars().take(2).collect::<String>())).map(|l| (l.id.clone(), l.name.clone())).collect();
    let done = menu(app, &drives).and_then(|m| app.tray_by_id("main").map_or(Ok(()), |t| t.set_menu(Some(m))));
    if let Err(e) = done {
        eprintln!("tray menu: {e}");
    }
}

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    let menu = menu(app, &[])?;
    let mut builder = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip("Vault Backup")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main(app),
            "pending" => {
                show_main(app);
                let _ = app.emit("navigate", "scheduled");
            }
            "activity" => {
                show_main(app);
                let _ = app.emit("navigate", "activity");
            }
            "quit" => {
                QUITTING.store(true, Ordering::Relaxed);
                app.exit(0);
            }
            other => {
                if let Some(id) = other.strip_prefix("eject:") {
                    show_main(app);
                    let _ = app.emit("eject-request", id);
                }
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;

    // Started by Windows at login: stay in the tray.
    if std::env::args().any(|a| a == "--minimized") {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.hide();
        }
    }
    // Keep the login entry in step with the saved preference (a reinstall
    // or a moved executable would otherwise leave it stale).
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(conn) = state.db.conn() {
            if let Ok(s) = schedule::settings(&conn) {
                sync_autostart(app, s.start_with_windows);
            }
        }
    }
    Ok(())
}

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Closing the window hides it when "close to tray" is on.
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = event {
        if QUITTING.load(Ordering::Relaxed) {
            return;
        }
        let app = window.app_handle();
        let to_tray = app
            .try_state::<AppState>()
            .and_then(|s| s.db.conn().ok())
            .and_then(|c| schedule::settings(&c).ok())
            .map(|s| s.close_to_tray)
            .unwrap_or(true);
        if to_tray {
            api.prevent_close();
            let _ = window.hide();
        }
    }
}

pub fn sync_autostart(app: &AppHandle, wanted: bool) {
    let launcher = app.autolaunch();
    let enabled = launcher.is_enabled().unwrap_or(false);
    let result = match (wanted, enabled) {
        (true, false) => launcher.enable(),
        (false, true) => launcher.disable(),
        _ => Ok(()),
    };
    if let Err(e) = result {
        eprintln!("autostart: {e}");
    }
}

pub fn notify(app: &AppHandle, title: &str, body: &str) {
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        eprintln!("notification: {e}");
    }
}
