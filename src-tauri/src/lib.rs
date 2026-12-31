mod airplay;
mod capture;
mod classify;
mod companion;
mod credentials;
mod discovery;
mod local_audio;
mod mirror;
mod settings;
mod stream;
mod unicast;

use discovery::{CastDevice, Discovery, DiscoveryStatus};
use settings::Settings;
use stream::{Playback, PlaybackStatus};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, WindowEvent};
use tauri_plugin_window_state::StateFlags;

#[tauri::command]
fn list_cast_devices(discovery: tauri::State<'_, Discovery>) -> Vec<CastDevice> {
    discovery.list()
}

#[tauri::command]
fn discovery_status(discovery: tauri::State<'_, Discovery>) -> DiscoveryStatus {
    discovery.status()
}

#[tauri::command]
fn refresh_discovery(
    app: tauri::AppHandle,
    discovery: tauri::State<'_, Discovery>,
) -> Result<DiscoveryStatus, String> {
    discovery.ensure_running(&app)?;
    discovery.probe_unicast(&app);
    Ok(discovery.status())
}

#[tauri::command]
fn get_settings(app: tauri::AppHandle) -> Result<Settings, String> {
    settings::load(&app)
}

#[tauri::command]
fn save_settings(
    app: tauri::AppHandle,
    playback: tauri::State<'_, Playback>,
    settings: Settings,
) -> Result<(), String> {
    settings::save(&app, settings)?;
    playback.apply_local_playback(&app)
}

#[tauri::command]
fn start_playback(
    app: tauri::AppHandle,
    playback: tauri::State<'_, Playback>,
    device_id: String,
) -> Result<PlaybackStatus, String> {
    playback.start(&app, &device_id)
}

#[tauri::command]
fn stop_playback(app: tauri::AppHandle, playback: tauri::State<'_, Playback>) -> PlaybackStatus {
    playback.stop_playback(&app)
}

#[tauri::command]
fn submit_airplay_pin(
    playback: tauri::State<'_, Playback>,
    pin: String,
) -> Result<(), String> {
    playback.submit_pin(pin)
}

#[tauri::command]
fn playback_status(playback: tauri::State<'_, Playback>) -> PlaybackStatus {
    playback.status()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED)
                .build(),
        )
        .plugin(tauri_plugin_autostart::Builder::new().arg("--minimized").build())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            list_cast_devices,
            discovery_status,
            refresh_discovery,
            get_settings,
            save_settings,
            start_playback,
            stop_playback,
            submit_airplay_pin,
            playback_status
        ])
        .setup(|app| {
            if let Ok(dir) = settings::config_dir(app.handle()) {
                local_audio::recover(&dir);
            }
            discovery::start(app.handle());
            app.manage(Playback::new());
            setup_tray(app.handle())?;

            if let Some(window) = app.get_webview_window("main") {
                let hidden = window.clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = hidden.hide();
                    }
                });
            }

            let launch_minimized = std::env::args().any(|arg| arg == "--minimized")
                || settings::load(app.handle())
                    .map(|settings| settings.start_minimized)
                    .unwrap_or(false);
            if let Some(window) = app.get_webview_window("main") {
                if launch_minimized {
                    let _ = window.hide();
                } else {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while running NestCast")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(playback) = app.try_state::<Playback>() {
                    playback.shutdown(std::time::Duration::from_secs(3));
                }
            }
        });
}

fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    let start = MenuItem::with_id(app, "start", "Start streaming", true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", "Stop streaming", true, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", "Open NestCast", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&start, &stop, &separator, &open, &quit])?;

    let mut tray = TrayIconBuilder::with_id("nestcast-tray")
        .tooltip("NestCast")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "start" => {
                let _ = app.emit("tray-action", "start");
                show_main(app);
            }
            "stop" => {
                let _ = app.emit("tray-action", "stop");
            }
            "open" => show_main(app),
            "quit" => {
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }

    tray.build(app)?;
    Ok(())
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}
