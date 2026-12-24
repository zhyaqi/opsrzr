#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod hotplug;
mod settings;

use opsrzr_core::{scan, Capability, Device, Dpi, DpiStages, Effect, HidApi, Kind, LiveEffect};
use serde::Serialize;
use settings::{Settings, SettingsView};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, RunEvent, State, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_autostart::ManagerExt;
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, ShowWindowAsync, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SW_HIDE,
};

const AUTOSTART_ARG: &str = "--autostart";
const TRAY_ID: &str = "main";
const TOAST_ID: &str = "dpi-toast";

struct Devices {
    api: HidApi,
    list: Vec<Device>,
    last_dpi: HashMap<String, Dpi>,
}

type Shared = Mutex<Devices>;

#[derive(Serialize, Clone)]
struct LedView {
    id: u8,
    name: String,
    brightness: Option<u8>,
    effect: Option<LiveEffect>,
    effects: Vec<u8>,
}

#[derive(Serialize, Clone)]
struct DeviceView {
    key: String,
    pid: String,
    name: String,
    kind: Kind,
    known: bool,
    firmware: Option<String>,
    dpi: Option<Dpi>,
    dpi_max: Option<u16>,
    stages: Option<DpiStages>,
    polling: Option<u32>,
    polling_rates: Vec<u32>,
    battery: Option<u8>,
    leds: Vec<LedView>,
    lighting: bool,
}

#[derive(Clone, Serialize)]
struct DpiChange {
    key: String,
    name: String,
    dpi: Dpi,
    stages: DpiStages,
}

#[derive(Default)]
struct ToastData {
    change: Option<DpiChange>,
    generation: u64,
}

type ToastState = Mutex<ToastData>;

fn view(d: &Device) -> DeviceView {
    let i = &d.info;
    let can = |c: Capability| !i.known || i.has(c);
    DeviceView {
        key: d.path.clone(),
        pid: format!("{:04X}", i.pid),
        name: i.name.strip_prefix("Razer ").unwrap_or(&i.name).to_owned(),
        kind: i.kind,
        known: i.known,
        firmware: d.firmware().ok(),
        dpi: if can(Capability::Dpi) { d.dpi().ok() } else { None },
        dpi_max: i.dpi_max,
        stages: if can(Capability::DpiStages) { d.dpi_stages().ok() } else { None },
        polling: if can(Capability::Polling) { d.polling_rate().ok() } else { None },
        polling_rates: if i.polling_rates.is_empty() { vec![125, 500, 1000] } else { i.polling_rates.clone() },
        battery: d.battery().ok(),
        leds: i
            .leds
            .iter()
            .map(|l| LedView {
                id: l.id,
                name: l.name.clone(),
                brightness: d.brightness(l.id).ok(),
                effect: d.effect(l.id).ok(),
                effects: d.supported_effects(l.id).unwrap_or_default(),
            })
            .collect(),
        lighting: i.has(Capability::Lighting),
    }
}

fn with_device<T>(state: &State<Shared>, key: &str, f: impl FnOnce(&Device) -> opsrzr_core::Result<T>) -> Result<T, String> {
    let guard = state.lock().map_err(|_| "device state poisoned".to_string())?;
    let dev = guard.list.iter().find(|d| d.path == key).ok_or("device disconnected")?;
    f(dev).map_err(|e| e.to_string())
}

fn with_dpi_device<T>(
    state: &State<Shared>,
    key: &str,
    f: impl FnOnce(&Device) -> opsrzr_core::Result<T>,
) -> Result<T, String> {
    let mut guard = state.lock().map_err(|_| "device state poisoned".to_string())?;
    let result = {
        let dev = guard.list.iter().find(|d| d.path == key).ok_or("device disconnected")?;
        f(dev).map_err(|e| e.to_string())?
    };
    if let Some(dpi) = guard.list.iter().find(|d| d.path == key).and_then(|d| d.dpi().ok()) {
        guard.last_dpi.insert(key.to_owned(), dpi);
    }
    Ok(result)
}

fn rescan_devices(devices: &mut Devices) -> Vec<DeviceView> {
    devices.list = scan(&mut devices.api);
    devices.last_dpi.clear();
    devices.list.iter().map(view).collect()
}

#[tauri::command]
fn list_devices(state: State<Shared>) -> Vec<DeviceView> {
    let guard = state.lock().unwrap();
    guard.list.iter().map(view).collect()
}

#[tauri::command]
fn rescan(state: State<Shared>) -> Vec<DeviceView> {
    let mut guard = state.lock().unwrap();
    rescan_devices(&mut guard)
}

#[tauri::command]
fn set_dpi(state: State<Shared>, key: String, x: u16, y: u16) -> Result<(), String> {
    with_dpi_device(&state, &key, |d| d.set_dpi(Dpi { x, y }))
}

#[tauri::command]
fn set_stages(state: State<Shared>, key: String, stages: Vec<u16>, active: u8) -> Result<(), String> {
    let s = DpiStages { active, stages: stages.into_iter().map(|v| Dpi { x: v, y: v }).collect() };
    with_dpi_device(&state, &key, |d| d.set_dpi_stages(&s))
}

#[tauri::command]
fn set_polling(state: State<Shared>, key: String, hz: u32) -> Result<(), String> {
    with_device(&state, &key, |d| d.set_polling_rate(hz))
}

#[tauri::command]
fn set_brightness(state: State<Shared>, key: String, led: u8, value: u8) -> Result<(), String> {
    with_device(&state, &key, |d| d.set_brightness(led, value))
}

#[tauri::command]
fn set_effect(state: State<Shared>, key: String, led: u8, effect: Effect) -> Result<(), String> {
    with_device(&state, &key, |d| d.set_effect(led, effect))
}

fn has_dpi_stages(device: &Device) -> bool {
    !device.info.known || device.info.has(Capability::DpiStages)
}

fn dpi_change(device: &Device, dpi: Dpi) -> Option<DpiChange> {
    let mut stages = device.dpi_stages().ok()?;
    let saved = (stages.active as usize)
        .checked_sub(1)
        .and_then(|index| stages.stages.get(index));
    let saved_matches = saved == Some(&dpi);
    if !saved_matches {
        if let Some(index) = stages.stages.iter().position(|stage| *stage == dpi) {
            stages.active = index as u8 + 1;
        }
    }
    Some(DpiChange {
        key: device.path.clone(),
        name: device.info.name.strip_prefix("Razer ").unwrap_or(&device.info.name).to_owned(),
        dpi,
        stages,
    })
}

#[tauri::command]
fn get_dpi_toast(state: State<ToastState>) -> Option<DpiChange> {
    state.lock().ok().and_then(|toast| toast.change.clone())
}

fn hide_toast_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(TOAST_ID) {
        let _ = window.hide();
        #[cfg(windows)]
        if let Ok(hwnd) = window.hwnd() {
            // Tauri hide plus an explicit Win32 hide prevents a transparent
            // WebView from lingering above the desktop after its animation.
            unsafe {
                ShowWindowAsync(hwnd.0 as _, SW_HIDE);
            }
        }
    }
}

#[tauri::command]
fn hide_dpi_toast(app: AppHandle) {
    hide_toast_window(&app);
}

fn position_toast(window: &WebviewWindow) -> tauri::Result<()> {
    if let Some(monitor) = window.primary_monitor()?.or(window.current_monitor()?) {
        let area = monitor.work_area();
        let size = window.outer_size()?;
        let scale = monitor.scale_factor();
        let left = area.position.x;
        let top = area.position.y;
        let width = area.size.width as i32;
        let height = area.size.height as i32;
        let margin = (16.0 * scale).round() as i32;
        let x = left + width - size.width as i32 - margin;
        let y = top + height - size.height as i32 - margin;
        window.set_position(PhysicalPosition::new(x, y))?;
    }
    Ok(())
}

fn show_dpi_toast(app: &AppHandle, change: DpiChange) {
    let generation = if let Ok(mut state) = app.state::<ToastState>().lock() {
        state.generation = state.generation.wrapping_add(1);
        state.change = Some(change.clone());
        state.generation
    } else {
        return;
    };
    let Some(window) = app.get_webview_window(TOAST_ID) else {
        return;
    };
    let _ = position_toast(&window);
    let _ = window.set_always_on_top(true);
    let _ = window.set_ignore_cursor_events(true);
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        // Notifications must never take focus away from a game or another app.
        unsafe {
            SetWindowPos(
                hwnd.0 as _,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window.show();
    }
    let _ = app.emit_to(TOAST_ID, "dpi-toast", change);

    // The page normally hides itself after fading out. Keep a backend fallback
    // so a stalled WebView can never leave an invisible click-blocking window.
    let hide_app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2800));
        let should_hide = hide_app
            .state::<ToastState>()
            .lock()
            .map(|mut state| {
                if state.generation == generation {
                    state.change = None;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if should_hide {
            hide_toast_window(&hide_app);
        }
    });
}

fn start_dpi_monitor(app: AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(120));

        let changes = {
            let state = app.state::<Shared>();
            let Ok(mut devices) = state.lock() else {
                continue;
            };
            let candidates: Vec<(usize, String)> = devices
                .list
                .iter()
                .enumerate()
                .filter(|(_, device)| has_dpi_stages(device))
                .map(|(index, device)| (index, device.path.clone()))
                .collect();
            let mut changes = Vec::new();
            let mut updates = Vec::new();

            for (index, key) in candidates {
                let Ok(dpi) = devices.list[index].dpi() else {
                    continue;
                };
                match devices.last_dpi.get(&key).copied() {
                    None => updates.push((key, dpi)),
                    Some(previous) if previous != dpi => {
                        if let Some(change) = dpi_change(&devices.list[index], dpi) {
                            updates.push((key, dpi));
                            changes.push(change);
                        }
                    }
                    Some(_) => {}
                }
            }

            for (key, dpi) in updates {
                devices.last_dpi.insert(key, dpi);
            }
            changes
        };

        for change in changes {
            show_dpi_toast(&app, change.clone());
            let _ = app.emit("dpi-changed", change);
        }
    });
}

type Prefs = Mutex<Settings>;

#[tauri::command]
fn get_settings(app: AppHandle, prefs: State<Prefs>) -> SettingsView {
    SettingsView {
        launch_at_startup: app.autolaunch().is_enabled().unwrap_or(false),
        prefs: prefs.lock().unwrap().clone(),
        version: app.package_info().version.to_string(),
    }
}

#[tauri::command]
fn set_settings(app: AppHandle, prefs: State<Prefs>, settings: SettingsView) -> Result<SettingsView, String> {
    let autostart = app.autolaunch();
    if autostart.is_enabled().unwrap_or(false) != settings.launch_at_startup {
        let changed = if settings.launch_at_startup { autostart.enable() } else { autostart.disable() };
        changed.map_err(|e| format!("Windows refused the sign-in entry: {e}"))?;
    }
    let next = settings.prefs.sanitized();
    next.save(&app)?;
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_theme(next.window_theme());
    }
    *prefs.lock().unwrap() = next;
    sync_tray(&app);
    Ok(get_settings(app.clone(), prefs))
}

fn sync_tray(app: &AppHandle) {
    let hidden = app.get_webview_window("main").map(|w| !w.is_visible().unwrap_or(true)).unwrap_or(true);
    let wanted = app.state::<Prefs>().lock().unwrap().close_to_tray || hidden;
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_visible(wanted);
    }
}

// the window is destroyed while in the tray so the webview doesn't sit on memory
fn show_window(app: &AppHandle) {
    let window = match app.get_webview_window("main") {
        Some(w) => Some(w),
        None => app
            .config()
            .app
            .windows
            .first()
            .and_then(|c| WebviewWindowBuilder::from_config(app, c).ok())
            .and_then(|b| b.build().ok()),
    };
    if let Some(w) = window {
        let _ = w.set_theme(app.state::<Prefs>().lock().unwrap().window_theme());
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    sync_tray(app);
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open opsrzr", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    let mut tray = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("opsrzr")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| match e.id().as_ref() {
            "open" => show_window(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

fn present_paths(api: &mut HidApi) -> Vec<String> {
    let _ = api.refresh_devices();
    let mut v: Vec<String> = api
        .device_list()
        .filter(|d| d.vendor_id() == opsrzr_core::catalog::RAZER_VID)
        .map(|d| d.path().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn main() {
    let mut api = HidApi::new().expect("HID subsystem unavailable");
    let list = scan(&mut api);
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_window(app)))
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec![AUTOSTART_ARG])))
        .manage::<Shared>(Mutex::new(Devices { api, list, last_dpi: HashMap::new() }))
        .manage::<ToastState>(Mutex::new(ToastData::default()))
        .setup(|app| {
            let handle = app.handle().clone();
            let prefs = Settings::load(&handle);
            let autostarted = std::env::args().any(|a| a == AUTOSTART_ARG);
            let stay_hidden = autostarted && prefs.start_in_tray;
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_theme(prefs.window_theme());
                if stay_hidden {
                    let _ = w.destroy();
                } else {
                    let _ = w.show();
                }
            }
            app.manage::<Prefs>(Mutex::new(prefs));
            build_tray(&handle)?;
            sync_tray(&handle);
            if let Some(toast) = app.get_webview_window(TOAST_ID) {
                let _ = toast.set_ignore_cursor_events(true);
            }
            let monitor_handle = handle.clone();
            std::thread::spawn(move || {
                let mut watcher = match HidApi::new() {
                    Ok(a) => a,
                    Err(_) => return,
                };
                let events = hotplug::watch();
                let mut last = present_paths(&mut watcher);
                while events.recv().is_ok() {
                    // one plug-in fires an event per interface, so wait for them all
                    std::thread::sleep(Duration::from_millis(700));
                    while events.try_recv().is_ok() {}
                    let now = present_paths(&mut watcher);
                    if now != last {
                        last = now;
                        let state = handle.state::<Shared>();
                        let views = {
                            let mut guard = state.lock().unwrap();
                            rescan_devices(&mut guard)
                        };
                        let _ = handle.emit("devices-changed", views);
                    }
                }
            });
            start_dpi_monitor(monitor_handle);
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { .. } => {
                let app = window.app_handle();
                if !app.state::<Prefs>().lock().unwrap().close_to_tray {
                    app.exit(0);
                }
            }
            WindowEvent::Destroyed => {
                if let Some(tray) = window.app_handle().tray_by_id(TRAY_ID) {
                    let _ = tray.set_visible(true);
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            list_devices,
            rescan,
            get_dpi_toast,
            hide_dpi_toast,
            set_dpi,
            set_stages,
            set_polling,
            set_brightness,
            set_effect,
            get_settings,
            set_settings
        ])
        .build(tauri::generate_context!())
        .expect("error while running opsrzr")
        .run(|_, event| {
            if let RunEvent::ExitRequested { code: None, api, .. } = event {
                api.prevent_exit();
            }
        });
}
