//! The windows, the menu-bar icon and the commands the interface may call.
//! The interface never passes file paths except those dropped on it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod system;
mod tray;
#[cfg(target_os = "macos")]
mod update;

use foomp_core::{Node, Options, ReceivePhase, Snapshot};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::utils::config::BackgroundThrottlingPolicy;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, RunEvent, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

const PANEL_WIDTH: f64 = 350.0;
/// Until the page has measured itself.
const PANEL_HEIGHT: f64 = 200.0;

#[tauri::command]
fn state(node: State<Node>) -> Snapshot {
    node.snapshot()
}

#[tauri::command]
fn add_files(node: State<Node>, paths: Vec<PathBuf>) {
    node.add_files(paths);
}

#[tauri::command]
fn pick_files(app: AppHandle, window: WebviewWindow) {
    app.clone().dialog().file().set_parent(&window).pick_files(move |files| {
        let paths = files.unwrap_or_default().into_iter().filter_map(|f| f.into_path().ok()).collect();
        app.state::<Node>().add_files(paths);
    });
}

#[tauri::command]
fn pick_folder(app: AppHandle, window: WebviewWindow) {
    app.clone().dialog().file().set_parent(&window).pick_folders(move |folders| {
        let paths = folders.unwrap_or_default().into_iter().filter_map(|f| f.into_path().ok()).collect();
        app.state::<Node>().add_files(paths);
    });
}

#[tauri::command]
fn add_text(node: State<Node>, text: String) -> Result<(), String> {
    node.add_text(&text)
}

#[tauri::command]
async fn share(node: State<'_, Node>) -> Result<(), String> {
    node.share().await
}

#[tauri::command]
fn stop_share(node: State<Node>) {
    node.stop_share();
}

#[tauri::command]
async fn add_address(node: State<'_, Node>, address: String) -> Result<(), String> {
    node.add_address(&address).await
}

#[tauri::command]
fn remove_address(node: State<Node>, address: String) {
    node.remove_address(&address);
}

/// What the interface shows but the core does not know.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct System {
    version: String,
    starts_at_login: bool,
    firewall_open: bool,
    /// Whether the app updates itself.
    updates: bool,
    /// The version that is ready to install.
    update: Option<String>,
}

#[tauri::command]
async fn system_state(app: AppHandle) -> System {
    System {
        version: app.package_info().version.to_string(),
        starts_at_login: system::starts_at_login(&app),
        firewall_open: system::firewall_open(),
        updates: cfg!(target_os = "macos"),
        #[cfg(target_os = "macos")]
        update: app.state::<update::Ready>().version(),
        #[cfg(not(target_os = "macos"))]
        update: None,
    }
}

#[tauri::command]
async fn open_firewall() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(system::open_firewall).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn change_system(app: AppHandle, node: State<'_, Node>, start_at_login: bool, check_updates: bool) -> Result<(), String> {
    node.change_check_updates(check_updates);
    system::start_at_login(&app, start_at_login)
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return update::install(&app).await;
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("There is no update.".into())
    }
}

#[tauri::command]
fn remove_file(node: State<Node>, index: usize) {
    node.remove_file(index);
}

#[tauri::command]
fn finish_send(node: State<Node>, keep_files: bool) {
    node.finish_send(keep_files);
}

#[tauri::command]
async fn send(node: State<'_, Node>, id: String) -> Result<(), String> {
    node.send(&id)
}

#[tauri::command]
fn enter_pin(node: State<Node>, pin: String) {
    node.enter_pin(pin);
}

#[tauri::command]
fn cancel_send(node: State<Node>) {
    node.cancel_send();
}

#[tauri::command]
async fn search(node: State<'_, Node>) -> Result<(), String> {
    node.search();
    Ok(())
}

#[tauri::command]
async fn answer(app: AppHandle, node: State<'_, Node>, id: String, accept: bool, always: bool) -> Result<(), String> {
    if accept && always {
        // Files from this device will arrive unasked, so notifications matter now.
        system::notify(&app, "", "");
    }
    node.answer(&id, accept, always);
    Ok(())
}

#[tauri::command]
async fn close_incoming(node: State<'_, Node>, id: String) -> Result<(), String> {
    node.close_incoming(&id);
    Ok(())
}

#[tauri::command]
async fn change_settings(node: State<'_, Node>, name: String, pin: Option<String>) -> Result<(), String> {
    node.change_settings(name, pin).await
}

#[tauri::command]
fn pick_save_dir(app: AppHandle, window: WebviewWindow) {
    app.clone().dialog().file().set_parent(&window).pick_folder(move |folder| {
        if let Some(dir) = folder.and_then(|f| f.into_path().ok()) {
            app.state::<Node>().change_save_dir(dir);
        }
    });
}

#[tauri::command]
fn stop_trusting(node: State<Node>, id: String) {
    node.stop_trusting(&id);
}

fn reveal(app: &AppHandle, path: Option<PathBuf>) -> Result<(), String> {
    let path = path.filter(|p| p.exists()).ok_or("It has been moved or deleted.")?;
    app.opener().reveal_item_in_dir(path).map_err(|e| e.to_string())
}

#[tauri::command]
fn show_received(app: AppHandle, node: State<Node>) -> Result<(), String> {
    reveal(&app, node.snapshot().incoming.and_then(|i| i.path))
}

/// The address comes from the message itself, which the core has checked, and
/// not from the page.
#[tauri::command]
fn open_link(app: AppHandle, node: State<Node>, id: String) -> Result<(), String> {
    let link = node.snapshot().incoming.filter(|i| i.id == id).and_then(|i| i.link).ok_or("There is no link.")?;
    app.opener().open_url(link, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn show_recent(app: AppHandle, node: State<Node>, index: usize) -> Result<(), String> {
    reveal(&app, node.snapshot().recent.into_iter().nth(index).and_then(|r| r.path))
}

#[tauri::command]
fn show_licenses(app: AppHandle) -> Result<(), String> {
    let path = app.path().resource_dir().map_err(|e| e.to_string())?.join("LICENSES.txt");
    app.opener().open_path(path.to_string_lossy(), None::<&str>).map_err(|e| e.to_string())
}

/// The panel tells how tall its content is.
#[tauri::command]
fn fit_panel(app: AppHandle, node: State<Node>, height: f64) -> Result<(), String> {
    if node.snapshot().incoming.is_none() {
        return Ok(());
    }
    let panel = app.get_webview_window("incoming").ok_or("no panel")?;
    place_panel(&panel, height.clamp(80.0, 600.0)).map_err(|e| e.to_string())
}

/// Shows the panel for a new request. This cannot be left to the page in it:
/// macOS suspends the pages of hidden windows.
fn update_panel(app: &AppHandle, incoming: Option<&str>, shown: &mut Option<String>) {
    let Some(panel) = app.get_webview_window("incoming") else { return };
    if incoming == shown.as_deref() {
        return;
    }
    *shown = incoming.map(str::to_owned);
    let result = if incoming.is_some() { place_panel(&panel, PANEL_HEIGHT) } else { panel.hide() };
    if let Err(e) = result {
        eprintln!("incoming panel: {e}");
    }
}

/// Files from a trusted device arrive unasked, maybe while nobody is looking,
/// and their panel closes by itself. The notification stays.
fn notify_received(app: &AppHandle, snapshot: &Snapshot, told: &mut Option<String>) {
    let Some(incoming) = snapshot.incoming.as_ref().filter(|i| i.trusted && i.phase == ReceivePhase::Done) else { return };
    if told.as_ref() == Some(&incoming.id) {
        return;
    }
    *told = Some(incoming.id.clone());
    let text = format!("{} saved, from {}", incoming.what, incoming.name);
    system::notify(app, "Files received", &text);
}

/// Puts the panel near the menu-bar or taskbar icon.
fn place_panel(panel: &WebviewWindow, height: f64) -> tauri::Result<()> {
    panel.set_size(LogicalSize::new(PANEL_WIDTH, height))?;
    if panel.is_visible()? && !cfg!(windows) {
        return Ok(());
    }
    if let Some(monitor) = panel.primary_monitor()? {
        let scale = monitor.scale_factor();
        let area = monitor.work_area();
        let (at, size) = (area.position.to_logical::<f64>(scale), area.size.to_logical::<f64>(scale));
        let y = if cfg!(windows) { at.y + size.height - height - 12.0 } else { at.y + 8.0 };
        panel.set_position(LogicalPosition::new(at.x + size.width - PANEL_WIDTH - 12.0, y))?;
    }
    panel.show()
}

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Files the app was opened with: dropped on its Dock icon, or named on the
/// command line. They can arrive before the node has started.
fn open_files(app: &AppHandle, paths: Vec<PathBuf>) {
    static EARLY: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    EARLY.lock().unwrap().extend(paths);
    if let Some(node) = app.try_state::<Node>() {
        let paths = std::mem::take(&mut *EARLY.lock().unwrap());
        if !paths.is_empty() {
            node.add_files(paths);
            show_main(app);
        }
    }
}

fn open_text(app: &AppHandle, text: &str) {
    if let Some(node) = app.try_state::<Node>() {
        // Too long, or a transfer is running: the window shows which.
        let _ = node.add_text(text);
        show_main(app);
    }
}

fn argument_files(args: impl Iterator<Item = String>, dir: &Path) -> Vec<PathBuf> {
    args.skip(1).filter(|arg| !arg.starts_with("--")).map(|arg| dir.join(arg)).filter(|path| path.exists()).collect()
}

fn computer_name() -> String {
    #[cfg(target_os = "macos")]
    let name = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok());
    #[cfg(not(target_os = "macos"))]
    let name = std::env::var("COMPUTERNAME").ok();
    name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| "My computer".into())
}

fn create_windows(app: &tauri::App) -> tauri::Result<()> {
    let main = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
        .title("Foomp")
        .visible(!system::started_at_login())
        .inner_size(860.0, 548.0)
        .min_inner_size(640.0, 500.0)
        .center();
    #[cfg(target_os = "macos")]
    let main = main
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(LogicalPosition::new(20.0, 26.0));
    let main = main.build()?;
    // Closing keeps the app running, so that files can still arrive.
    let window = main.clone();
    main.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = window.hide();
        }
    });

    let panel = WebviewWindowBuilder::new(app, "incoming", WebviewUrl::App("incoming.html".into()))
        .title("Incoming files")
        .inner_size(PANEL_WIDTH, 180.0)
        .decorations(false)
        .resizable(false)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .skip_taskbar(true)
        .focused(false)
        .accept_first_mouse(true)
        .disable_drag_drop_handler()
        .background_throttling(BackgroundThrottlingPolicy::Disabled)
        .visible(false);
    #[cfg(target_os = "macos")]
    let panel = panel.transparent(true);
    let panel = panel.build()?;
    let window = panel.clone();
    panel.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let node = window.state::<Node>();
            if let Some(incoming) = node.snapshot().incoming {
                node.close_incoming(&incoming.id);
            }
        }
    });
    Ok(())
}

fn main() {
    #[cfg(windows)]
    if let Some(code) = system::firewall_command() {
        std::process::exit(code);
    }
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, dir| {
            if !args.iter().any(|arg| arg == system::HIDDEN) {
                show_main(app);
            }
            open_files(app, argument_files(args.into_iter(), Path::new(&dir)));
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec![system::HIDDEN])));
    #[cfg(target_os = "macos")]
    let app = app.plugin(tauri_plugin_updater::Builder::new().build()).manage(update::Ready::default());
    let app = app
        .setup(|app| {
            let data = app.path().app_data_dir()?;
            foomp_core::store::adopt(&data.with_file_name("app.passalong.desktop"), &data);
            let options = Options::new(data, computer_name(), app.path().download_dir()?);
            app.manage(tray::TrayState::default());
            let handle = app.handle().clone();
            let (shown, told) = (Mutex::new(None), Mutex::new(None));
            let node = tauri::async_runtime::block_on(Node::start(options, move |snapshot| {
                update_panel(&handle, snapshot.incoming.as_ref().map(|i| i.id.as_str()), &mut shown.lock().unwrap());
                notify_received(&handle, &snapshot, &mut told.lock().unwrap());
                tray::update(&handle, &snapshot);
                let _ = handle.emit("state", snapshot);
            }))?;
            app.manage(node);
            create_windows(app)?;
            tray::create(app.handle())?;
            #[cfg(target_os = "macos")]
            {
                system::offer_services(app.handle());
                update::watch(app.handle().clone());
            }
            open_files(app.handle(), argument_files(std::env::args(), &std::env::current_dir()?));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            state, add_files, pick_files, remove_file, finish_send, send, enter_pin, cancel_send, search, answer, close_incoming,
            pick_folder, add_text, share, stop_share, add_address, remove_address, system_state, open_firewall, change_system, install_update,
            open_link, change_settings, pick_save_dir, stop_trusting, show_received, show_recent, show_licenses, fit_panel
        ])
        .build(tauri::generate_context!())
        .expect("the app could not start");
    app.run(|app, event| match event {
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_main(app),
        #[cfg(target_os = "macos")]
        RunEvent::Opened { urls } => open_files(app, urls.iter().filter_map(|url| url.to_file_path().ok()).collect()),
        RunEvent::Exit => {
            if let Some(node) = app.try_state::<Node>() {
                tauri::async_runtime::block_on(node.shutdown());
            }
        }
        _ => {}
    });
}
