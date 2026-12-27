//! The menu-bar (Windows: taskbar) icon: what is going on, and a way to send
//! without opening the window first.

#[cfg(target_os = "macos")]
use crate::open_files;
use crate::{reveal, show_main, system};
use foomp_core::{Node, ReceivePhase, SendPhase, Snapshot};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Manager, Wry};

const ID: &str = "foomp";
/// One colour, for macOS to tint like the icons beside it.
#[cfg(target_os = "macos")]
const ICON: Image = tauri::include_image!("icons/tray.png");
#[cfg(not(target_os = "macos"))]
const ICON: Image = tauri::include_image!("icons/tray-color.png");
const MAX_RECENT: usize = 5;

/// All the menu shows, so it is only rebuilt when something in it changes.
#[derive(Clone, Default, PartialEq)]
struct Shown {
    status: String,
    /// Of the transfer that is running.
    percent: Option<u64>,
    /// Files are being sent, which can be cancelled here.
    sending: bool,
    devices: Vec<(String, String)>,
    recent: Vec<(String, PathBuf)>,
}

#[derive(Default)]
pub struct TrayState {
    shown: Mutex<Shown>,
    /// The device a transfer was started for from this menu. Its outcome is
    /// told, because the window may well be closed.
    sent_from_here: Mutex<Option<String>>,
}

fn percent(done: u64, total: u64) -> u64 {
    if total == 0 { 0 } else { (done.min(total) as u128 * 100 / total as u128) as u64 }
}

fn describe(snapshot: &Snapshot) -> Shown {
    let (mut status, mut running, mut sending) = (format!("Ready to receive as “{}”", snapshot.settings.name), None, false);
    if let Some(problem) = &snapshot.problem {
        status = problem.clone();
    }
    if let Some(incoming) = &snapshot.incoming {
        match incoming.phase {
            ReceivePhase::Asking => status = format!("{} wants to send {}", incoming.name, incoming.what),
            ReceivePhase::Receiving => {
                let n = percent(incoming.got, incoming.total);
                (status, running) = (format!("Receiving from {}: {n}%", incoming.name), Some(n));
            }
            _ => {}
        }
    }
    if let Some(send) = &snapshot.send {
        match send.phase {
            SendPhase::Asking => (status, sending) = (format!("Waiting for {} to accept", send.name), true),
            SendPhase::Pin => (status, sending) = (format!("{} asks for a PIN", send.name), true),
            SendPhase::Sending => {
                let n = percent(send.sent, send.total);
                (status, running, sending) = (format!("Sending to {}: {n}%", send.name), Some(n), true);
            }
            SendPhase::Sent | SendPhase::Failed => {}
        }
    }
    let recent = snapshot.recent.iter().filter(|r| !r.sent);
    Shown {
        status,
        percent: running,
        sending,
        devices: snapshot.devices.iter().map(|d| (d.id.clone(), d.name.clone())).collect(),
        recent: recent.filter_map(|r| Some((format!("{} from {}", r.what, r.device), r.path.clone()?))).take(MAX_RECENT).collect(),
    }
}

/// In a menu, Windows takes `&` for a shortcut key; muda does so everywhere.
fn label(text: &str) -> String {
    text.replace('&', "&&")
}

fn build(app: &AppHandle, shown: &Shown) -> tauri::Result<Menu<Wry>> {
    let item = |id: &str, text: &str, enabled: bool| MenuItem::with_id(app, id, label(text), enabled, None::<&str>);
    let line = || PredefinedMenuItem::separator(app);
    let menu = Menu::new(app)?;
    menu.append(&item("status", &shown.status, false)?)?;
    if shown.sending {
        menu.append(&item("cancel", "Cancel Sending", true)?)?;
    }
    menu.append(&line()?)?;
    if shown.devices.is_empty() {
        menu.append(&item("none", "No devices nearby", false)?)?;
    }
    for (id, name) in &shown.devices {
        let (files, folder) = (item(&format!("files:{id}"), "Files…", true)?, item(&format!("folder:{id}"), "Folder…", true)?);
        menu.append(&Submenu::with_items(app, label(&format!("Send to {name}")), !shown.sending, &[&files, &folder])?)?;
    }
    menu.append(&line()?)?;
    let received = Submenu::new(app, "Received", !shown.recent.is_empty())?;
    for (index, (text, _)) in shown.recent.iter().enumerate() {
        received.append(&item(&format!("recent:{index}"), text, true)?)?;
    }
    menu.append(&received)?;
    menu.append(&item("downloads", "Open Received Files Folder", true)?)?;
    menu.append(&line()?)?;
    menu.append(&item("open", "Open Foomp", true)?)?;
    menu.append(&item("quit", "Quit Foomp", true)?)?;
    Ok(menu)
}

/// Shows the new state. Called from the core's own thread, which must not wait
/// for the main one: that may be busy with an open menu.
pub fn update(app: &AppHandle, snapshot: &Snapshot) {
    tell_outcome(app);
    let now = describe(snapshot);
    if *app.state::<TrayState>().shown.lock().unwrap() == now {
        return;
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        #[cfg(target_os = "macos")]
        if menu_is_open() {
            return update_later(handle);
        }
        let Some(tray) = handle.tray_by_id(ID) else { return };
        if let Err(e) = show(&handle, &tray, now) {
            eprintln!("menu: {e}");
        }
    });
}

/// A change of the icon would close the menu under the user's hand.
#[cfg(target_os = "macos")]
fn menu_is_open() -> bool {
    let mode = objc2_foundation::NSRunLoop::currentRunLoop().currentMode();
    mode.is_some_and(|mode| *mode == *unsafe { objc2_app_kit::NSEventTrackingRunLoopMode })
}

/// The last change may come while the menu is open, so it is looked at again.
#[cfg(target_os = "macos")]
fn update_later(app: AppHandle) {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    static WAITING: AtomicBool = AtomicBool::new(false);
    if WAITING.swap(true, Relaxed) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        WAITING.store(false, Relaxed);
        if let Some(node) = app.try_state::<Node>() {
            update(&app, &node.snapshot());
        }
    });
}

fn show(app: &AppHandle, tray: &TrayIcon, now: Shown) -> tauri::Result<()> {
    let state = app.state::<TrayState>();
    let before = std::mem::replace(&mut *state.shown.lock().unwrap(), now.clone());
    tray.set_menu(Some(build(app, &now)?))?;
    if before.percent != now.percent {
        // No text beside the icon: in a full menu bar the extra width makes
        // macOS hide it altogether.
        let icon = match now.percent {
            Some(percent) => filled(ICON, percent),
            None => ICON,
        };
        tray.set_icon_templated(Some(icon))?;
        tray.set_tooltip(Some(if now.percent.is_some() { now.status.as_str() } else { "Foomp" }))?;
    }
    Ok(())
}

/// The icon, pale except for this much of it from the bottom up.
fn filled(icon: Image, percent: u64) -> Image<'static> {
    let (width, height) = (icon.width(), icon.height());
    let pale_rows = height as u64 * (100 - percent.min(100)) / 100;
    let mut pixels = icon.rgba().to_vec();
    for pixel in pixels.chunks_exact_mut(4).take((pale_rows * width as u64) as usize) {
        pixel[3] = (pixel[3] as u16 * 35 / 100) as u8;
    }
    Image::new_owned(pixels, width, height)
}

fn tell_outcome(app: &AppHandle) {
    let state = app.state::<TrayState>();
    let mut from_here = state.sent_from_here.lock().unwrap();
    let Some(target) = from_here.as_deref() else { return };
    // Not the state that is being shown: it can be from before the transfer.
    let send = app.state::<Node>().snapshot().send;
    let Some(send) = send.filter(|send| send.target == target) else {
        // Cancelled.
        *from_here = None;
        return;
    };
    match send.phase {
        SendPhase::Asking | SendPhase::Sending => return,
        SendPhase::Sent => system::notify(app, "Files sent", &format!("{} has them", send.name)),
        // The window has the field for the PIN, and says what went wrong.
        SendPhase::Pin | SendPhase::Failed => show_main(app),
    }
    *from_here = None;
}

/// Sends what the user just picked. With other things already waiting in the
/// window, it only adds to them: those must not leave unseen.
fn send(app: &AppHandle, device: String, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let node = app.state::<Node>();
    let before = node.snapshot();
    let nothing_waits = before.tray.is_empty() || before.send.is_some_and(|s| matches!(s.phase, SendPhase::Sent));
    node.add_files(paths);
    if !nothing_waits {
        return show_main(app);
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<TrayState>();
        // Held until the transfer exists, or its absence looks like a cancel.
        let mut from_here = state.sent_from_here.lock().unwrap();
        match app.state::<Node>().send(&device) {
            Ok(()) => *from_here = Some(device),
            Err(e) => {
                eprintln!("send from menu: {e}");
                show_main(&app);
            }
        }
    });
}

fn chosen(app: &AppHandle, id: &str) {
    let node = app.state::<Node>();
    match id.split_once(':') {
        Some((what @ ("files" | "folder"), device)) => pick(app, device.to_owned(), what == "folder"),
        Some(("recent", index)) => {
            let path = index.parse::<usize>().ok().and_then(|i| app.state::<TrayState>().shown.lock().unwrap().recent.get(i).map(|r| r.1.clone()));
            if reveal(app, path).is_err() {
                system::notify(app, "File not found", "It has been moved or deleted.");
            }
        }
        _ => match id {
            "cancel" => node.cancel_send(),
            "downloads" => {
                use tauri_plugin_opener::OpenerExt;
                let _ = app.opener().open_path(node.snapshot().settings.save_dir.to_string_lossy(), None::<&str>);
            }
            "open" => show_main(app),
            "quit" => app.exit(0),
            _ => {}
        },
    }
}

#[cfg(not(target_os = "macos"))]
fn pick(app: &AppHandle, device: String, folders: bool) {
    use tauri_plugin_dialog::{DialogExt, FilePath};
    let (handle, dialog) = (app.clone(), app.dialog().file());
    let done = move |found: Option<Vec<FilePath>>| {
        send(&handle, device, found.unwrap_or_default().into_iter().filter_map(|f| f.into_path().ok()).collect());
    };
    if folders { dialog.pick_folders(done) } else { dialog.pick_files(done) }
}

/// The dialog plugin would open the main window to hang its picker on. One
/// picker for both files and folders would send the whole folder it shows when
/// nothing is selected.
#[cfg(target_os = "macos")]
fn pick(app: &AppHandle, device: String, folders: bool) {
    use objc2_app_kit::{NSApplication, NSModalResponseOK, NSOpenPanel};
    let Some(main) = objc2::MainThreadMarker::new() else { return };
    let panel = NSOpenPanel::openPanel(main);
    panel.setCanChooseDirectories(folders);
    panel.setCanChooseFiles(!folders);
    panel.setAllowsMultipleSelection(true);
    panel.setPrompt(Some(&objc2_foundation::NSString::from_str("Send")));
    let (app, chosen) = (app.clone(), panel.clone());
    let done = block2::RcBlock::new(move |answer| {
        if answer == NSModalResponseOK {
            send(&app, device.clone(), chosen.URLs().iter().filter_map(|url| url.to_file_path()).collect());
        }
    });
    // Otherwise it opens behind the app in front.
    #[allow(deprecated)]
    NSApplication::sharedApplication(main).activateIgnoringOtherApps(true);
    panel.beginWithCompletionHandler(&done);
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let shown = describe(&app.state::<Node>().snapshot());
    let menu = build(app, &shown)?;
    *app.state::<TrayState>().shown.lock().unwrap() = shown;
    let tray = TrayIconBuilder::with_id(ID).tooltip("Foomp").menu(&menu).on_menu_event(|app, event| chosen(app, event.id().as_ref()));
    #[cfg(target_os = "macos")]
    let tray = tray.icon_templated(ICON).show_menu_on_left_click(true);
    // On Windows a click opens the program, and a right-click the menu.
    #[cfg(not(target_os = "macos"))]
    let tray = {
        use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
        tray.icon(ICON).show_menu_on_left_click(false).on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        })
    };
    let _tray = tray.build(app)?;
    #[cfg(target_os = "macos")]
    complete_button(app, &_tray)?;
    Ok(())
}

/// Files dropped on the icon go to the window, to choose who gets them.
/// Also makes the menu open without a mouse.
#[cfg(target_os = "macos")]
fn complete_button(app: &AppHandle, tray: &TrayIcon) -> tauri::Result<()> {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{NSAutoresizingMaskOptions, NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSPasteboardTypeFileURL, NSView};
    use objc2_foundation::{NSArray, NSPoint, NSRect, NSString};

    define_class!(
        /// Lies over the icon and lets clicks through.
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[ivars = AppHandle]
        struct DropArea;

        unsafe impl NSObjectProtocol for DropArea {}

        impl DropArea {
            #[unsafe(method_id(hitTest:))]
            fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
                None
            }

            /// The library opens the menu for a mouse only; VoiceOver presses
            /// the button.
            #[unsafe(method(press:))]
            fn press(&self, _sender: Option<&AnyObject>) {
                if let Some(tray) = self.ivars().tray_by_id(ID) {
                    let _ = tray.with_inner_tray_icon(|tray| tray.show_menu());
                }
            }
        }

        unsafe impl NSDraggingDestination for DropArea {
            #[unsafe(method(draggingEntered:))]
            fn dragging_entered(&self, _drag: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
                NSDragOperation::Copy
            }

            #[unsafe(method(performDragOperation:))]
            fn perform_drag_operation(&self, drag: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
                let paths = system::dropped_files(&drag.draggingPasteboard());
                let any = !paths.is_empty();
                open_files(self.ivars(), paths);
                any
            }
        }
    );

    let app = app.clone();
    tray.with_inner_tray_icon(move |tray| {
        let Some(main) = MainThreadMarker::new() else { return };
        let Some(button) = tray.ns_status_item().and_then(|item| item.button(main)) else { return };
        let area = DropArea::alloc(main).set_ivars(app);
        let bounds: NSRect = button.bounds();
        let area: Retained<DropArea> = unsafe { msg_send![super(area), initWithFrame: bounds] };
        area.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        area.registerForDraggedTypes(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]));
        button.addSubview(&area);
        let _: () = unsafe { msg_send![&button, setAccessibilityLabel: &*NSString::from_str("Foomp")] };
        let target: &AnyObject = &area;
        // The button keeps its subviews, so the target stays.
        unsafe {
            button.setTarget(Some(target));
            button.setAction(Some(sel!(press:)));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages_and_labels() {
        assert_eq!((percent(0, 0), percent(1, 3), percent(5, 3), percent(u64::MAX, u64::MAX)), (0, 33, 100, 100));
        assert_eq!(label("Tom & Ann"), "Tom && Ann");
    }

    #[test]
    fn the_icon_fills_from_the_bottom() {
        let alphas = |percent| filled(Image::new_owned(vec![100; 16], 1, 4), percent).rgba().chunks(4).map(|p| p[3]).collect::<Vec<_>>();
        assert_eq!((alphas(0), alphas(50), alphas(100)), (vec![35; 4], vec![35, 35, 100, 100], vec![100; 4]));
    }
}
