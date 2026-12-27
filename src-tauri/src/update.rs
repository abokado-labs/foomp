//! Newer versions of the app, from abokadolabs.com. A copy from the Microsoft
//! Store is updated by the Store instead.

use foomp_core::Node;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

#[derive(Default)]
pub struct Ready(Mutex<Option<Update>>);

impl Ready {
    pub fn version(&self) -> Option<String> {
        self.0.lock().unwrap().as_ref().map(|u| u.version.clone())
    }
}

/// Looks shortly after starting and then once a day, unless turned off.
pub fn watch(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut wait = Duration::from_secs(10);
        loop {
            tokio::time::sleep(wait).await;
            wait = Duration::from_secs(24 * 60 * 60);
            if !app.state::<Node>().snapshot().settings.check_updates {
                continue;
            }
            // Offline, or the site is down: tomorrow is soon enough.
            let builder = app.updater_builder();
            // The installer starts the new version, without the arguments of
            // this one: they may say to show no window.
            #[cfg(windows)]
            let builder = builder.restart_after_install(false).installer_arg("/R");
            let Ok(updater) = builder.build() else { continue };
            if let Ok(Some(update)) = updater.check().await {
                let version = update.version.clone();
                *app.state::<Ready>().0.lock().unwrap() = Some(update);
                let _ = app.emit("update", version);
            }
        }
    });
}

pub async fn install(app: &AppHandle) -> Result<(), String> {
    let node = app.state::<Node>().inner().clone();
    if node.is_busy() {
        return Err("Wait until the current transfer is finished.".into());
    }
    let update = app.state::<Ready>().0.lock().unwrap().clone().ok_or("There is no update.")?;
    // Checks the signature before anything is replaced.
    let bytes = update.download(|_, _| {}, || {}).await.map_err(|e| format!("The update could not be downloaded: {e}"))?;
    if node.is_busy() {
        return Err("Wait until the current transfer is finished.".into());
    }
    // On Windows this starts the installer and ends the app.
    update.install(bytes).map_err(|e| format!("The update could not be installed: {e}"))?;
    #[cfg(target_os = "macos")]
    unmark();
    node.shutdown().await;
    app.restart();
}

/// macOS marks all this app writes as downloaded (LSFileQuarantineEnabled),
/// which is meant for received files. On the new version of the app itself,
/// whose signature was just checked, it would keep it from starting.
#[cfg(target_os = "macos")]
fn unmark() {
    let bundle = std::env::current_exe().ok().and_then(|exe| Some(exe.ancestors().nth(3)?.to_owned()));
    if let Some(bundle) = bundle.filter(|b| b.extension().is_some_and(|e| e == "app")) {
        let _ = std::process::Command::new("/usr/bin/xattr").args(["-dr", "com.apple.quarantine"]).arg(bundle).status();
    }
}
