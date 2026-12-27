//! What Windows and macOS each do their own way: the firewall, starting at
//! login and the "Send with Foomp" menu items.

use tauri::AppHandle;

/// Started with this, the app shows no window: it was not the user who
/// started it.
pub const HIDDEN: &str = "--hidden";

/// Whether the computer started the app, at login.
pub fn started_at_login() -> bool {
    #[cfg(windows)]
    if windows_only::startup_task() {
        return true;
    }
    std::env::args().any(|arg| arg == HIDDEN)
}

#[cfg(windows)]
pub use windows_only::*;

#[cfg(not(windows))]
mod other {
    use super::*;
    use tauri_plugin_autostart::ManagerExt;

    pub fn packaged() -> bool {
        false
    }
    /// macOS asks the user by itself.
    pub fn firewall_open() -> bool {
        true
    }
    pub fn open_firewall() -> Result<(), String> {
        Ok(())
    }
    pub fn starts_at_login(app: &AppHandle) -> bool {
        app.autolaunch().is_enabled().unwrap_or(false)
    }
    pub fn start_at_login(app: &AppHandle, start: bool) -> Result<(), String> {
        if start == starts_at_login(app) {
            return Ok(());
        }
        let result = if start { app.autolaunch().enable() } else { app.autolaunch().disable() };
        result.map_err(|e| format!("Couldn't change starting at login: {e}"))
    }
}
#[cfg(not(windows))]
pub use other::*;

#[cfg(windows)]
mod windows_only {
    use super::*;
    use std::path::PathBuf;
    use tauri_plugin_autostart::ManagerExt;
    use windows::ApplicationModel::Activation::ActivationKind;
    use windows::ApplicationModel::{AppInstance, Package, StartupTask, StartupTaskState};
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager, ToastTemplateType};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::NetworkManagement::WindowsFirewall::{INetFwPolicy2, NET_FW_PROFILE2_DOMAIN, NET_FW_PROFILE2_PRIVATE, NET_FW_PROFILE2_PUBLIC, NetFwPolicy2};
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, PCWSTR, w};
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;

    const RULE: &str = "Foomp";
    const POLICY: &str = r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy";
    /// The task's name in the Store package's manifest.
    const TASK: &str = "FoompStartup";
    /// The local network, and Tailscale's own addresses.
    const FROM: &str = "remoteip=localsubnet,100.64.0.0/10,fd7a:115c:a1e0::/48";

    /// Installed from the Microsoft Store: its manifest has the firewall rule,
    /// and starting at login goes through Windows.
    pub fn packaged() -> bool {
        Package::Current().is_ok()
    }

    /// The Store package cannot pass an argument, but Windows says why the app
    /// was started.
    pub fn startup_task() -> bool {
        packaged() && AppInstance::GetActivatedEventArgs().and_then(|a| a.Kind()).is_ok_and(|kind| kind == ActivationKind::StartupTask)
    }

    /// Whether other computers can reach this app. When that cannot be told,
    /// says yes rather than worry the user.
    pub fn firewall_open() -> bool {
        if packaged() {
            return true;
        }
        let Ok(exe) = std::env::current_exe() else { return true };
        let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
        let Ok(active) = active_profiles() else { return true };
        let on = |key: &str| {
            machine.open_subkey(format!(r"{POLICY}\{key}")).and_then(|key| key.get_value::<u32, _>("EnableFirewall")).map_or(true, |on| on != 0)
        };
        // Which kinds of network this computer is on now, where the firewall is on.
        let active: Vec<&str> = [(NET_FW_PROFILE2_DOMAIN, "Domain", "DomainProfile"), (NET_FW_PROFILE2_PRIVATE, "Private", "StandardProfile"), (NET_FW_PROFILE2_PUBLIC, "Public", "PublicProfile")]
            .into_iter()
            .filter(|(bit, _, key)| active & bit.0 != 0 && on(key))
            .map(|(_, name, _)| name)
            .collect();
        let Ok(rules) = machine.open_subkey(format!(r"{POLICY}\FirewallRules")) else { return true };
        let rules: Vec<String> = rules.enum_values().filter_map(|v| Some(v.ok()?.1.to_string())).collect();
        super::allowed_by(&rules, &exe.to_string_lossy(), &active)
    }

    fn active_profiles() -> windows::core::Result<i32> {
        unsafe {
            // Already done on some threads, which is fine.
            let started = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let profiles = CoCreateInstance::<_, INetFwPolicy2>(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER).and_then(|policy| policy.CurrentProfileTypes());
            if started {
                CoUninitialize();
            }
            profiles
        }
    }

    pub fn open_firewall() -> Result<(), String> {
        change_firewall(true)
    }

    /// Has Windows' own tool change the firewall, as administrator. Not this
    /// app: it is in a folder where any program could have replaced it, and the
    /// user's yes would then go to that.
    fn change_firewall(allow: bool) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let system = system_folder().ok_or("Windows' own folder was not found.")?;
        let netsh = format!("\"{}\" advfirewall firewall", system.join("netsh.exe").display());
        let program = format!("program=\"{}\"", exe.display());
        // Also removes the blocking rules Windows makes when its own question
        // was dismissed. Those would win.
        let mut run = format!("{netsh} delete rule name=all {program}");
        if allow {
            run += &format!(" & {netsh} add rule name={RULE} dir=in action=allow {program} enable=yes profile=any {FROM}");
        }
        // Without /d, cmd would first run whatever the user's registry says.
        let (file, arguments) = (HSTRING::from(system.join("cmd.exe").as_os_str()), HSTRING::from(format!("/d /s /c \"{run}\"")));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(arguments.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        let mut code = 1;
        unsafe {
            ShellExecuteExW(&mut info).map_err(|_| "Windows didn't allow the change.".to_owned())?;
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
        }
        // Deleting fails when there was nothing to delete.
        if code == 0 || !allow { Ok(()) } else { Err("The firewall could not be changed.".into()) }
    }

    /// For the installer, which starts the app with one of these. Returns the
    /// exit code, or None when the app should start as usual.
    pub fn firewall_command() -> Option<i32> {
        let allow = match std::env::args().nth(1)?.as_str() {
            "--allow-firewall" => true,
            "--forget-firewall" => false,
            _ => return None,
        };
        Some(change_firewall(allow).is_err() as i32)
    }

    /// Asked from Windows itself: the environment could say anything.
    fn system_folder() -> Option<PathBuf> {
        let mut buffer = [0u16; 260];
        let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        (length > 0 && length < buffer.len()).then(|| String::from_utf16_lossy(&buffer[..length]).into())
    }

    pub fn notify(app: &AppHandle, title: &str, text: &str) {
        let show = || -> windows::core::Result<()> {
            let xml = ToastNotificationManager::GetTemplateContent(ToastTemplateType::ToastText02)?;
            let lines = xml.GetElementsByTagName(&HSTRING::from("text"))?;
            for (line, text) in [title, text].into_iter().enumerate() {
                // A text node, so a file name cannot add anything of its own.
                lines.Item(line as u32)?.AppendChild(&xml.CreateTextNode(&HSTRING::from(text))?)?;
            }
            let notifier = if packaged() {
                ToastNotificationManager::CreateToastNotifier()?
            } else {
                // The installer gives this name to the shortcut in the Start menu.
                ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(&app.config().identifier))?
            };
            notifier.Show(&ToastNotification::CreateToastNotification(&xml)?)
        };
        if text.is_empty() {
            return;
        }
        if let Err(e) = show() {
            eprintln!("notification: {e}");
        }
    }

    fn task() -> windows::core::Result<StartupTask> {
        StartupTask::GetAsync(&HSTRING::from(TASK))?.join()
    }

    pub fn starts_at_login(app: &AppHandle) -> bool {
        if packaged() {
            return task().and_then(|t| t.State()).is_ok_and(|s| s == StartupTaskState::Enabled || s == StartupTaskState::EnabledByPolicy);
        }
        app.autolaunch().is_enabled().unwrap_or(false)
    }

    pub fn start_at_login(app: &AppHandle, start: bool) -> Result<(), String> {
        if start == starts_at_login(app) {
            return Ok(());
        }
        let failed = |e: String| format!("Couldn't change starting at login: {e}");
        if packaged() {
            let task = task().map_err(|e| failed(e.message()))?;
            if !start {
                return task.Disable().map_err(|e| failed(e.message()));
            }
            let state = task.RequestEnableAsync().and_then(|r| r.join()).map_err(|e| failed(e.message()))?;
            return match state {
                StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy => Ok(()),
                _ => Err("Windows has turned this off. Turn Foomp on in Settings, Apps, Startup.".into()),
            };
        }
        let result = if start { app.autolaunch().enable() } else { app.autolaunch().disable() };
        result.map_err(|e| failed(e.to_string()))
    }
}

/// Reads Windows' own list of firewall rules, such as
/// `v2.31|Action=Allow|Active=TRUE|Dir=In|Profile=Private|App=C:\...\foomp.exe|Name=Foomp|`,
/// for the kinds of network in use. A rule without a profile is for all.
#[cfg_attr(not(windows), allow(dead_code))]
fn allowed_by(rules: &[String], exe: &str, active: &[&str]) -> bool {
    let has = |rule: &str, field: &str, value: &str| rule.split('|').any(|part| part.split_once('=').is_some_and(|(f, v)| f == field && v.eq_ignore_ascii_case(value)));
    active.iter().all(|profile| {
        let ours = |action: &str| {
            rules.iter().any(|rule| {
                has(rule, "App", exe) && has(rule, "Dir", "In") && has(rule, "Active", "TRUE") && has(rule, "Action", action) && (!rule.contains("|Profile=") || has(rule, "Profile", profile))
            })
        };
        ours("Allow") && !ours("Block")
    })
}

/// Shows a notification. macOS asks the user first, so this is also called
/// with no text when they start trusting a device, where the reason is clear.
#[cfg(target_os = "macos")]
pub fn notify(_app: &AppHandle, title: &str, text: &str) {
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::{UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest, UNUserNotificationCenter};

    // Outside an app bundle, asking for the center ends the program.
    if NSBundle::mainBundle().bundleIdentifier().is_none() {
        return;
    }
    let (title, text) = (title.to_owned(), text.to_owned());
    let show = RcBlock::new(move |allowed: Bool, _error: *mut NSError| {
        if !allowed.as_bool() || text.is_empty() {
            return;
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&title));
        content.setBody(&NSString::from_str(&text));
        // The same news twice replaces the first.
        let id = NSString::from_str(&text);
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
        UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, None);
    });
    UNUserNotificationCenter::currentNotificationCenter().requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert, &show);
}

/// The files on a pasteboard, from a drag or a service.
#[cfg(target_os = "macos")]
pub fn dropped_files(pasteboard: &objc2_app_kit::NSPasteboard) -> Vec<std::path::PathBuf> {
    use objc2::{ClassType, runtime::AnyClass};
    use objc2_foundation::{NSArray, NSURL};
    let classes = NSArray::<AnyClass>::from_slice(&[NSURL::class()]);
    let found = unsafe { pasteboard.readObjectsForClasses_options(&classes, None) };
    found.into_iter().flat_map(|list| list.to_vec()).filter_map(|item| item.downcast::<NSURL>().ok()?.to_file_path()).collect()
}

/// "Send with Foomp" in Finder's right-click menu and in every app's Services
/// menu. The items themselves are declared in Info.plist.
#[cfg(target_os = "macos")]
pub fn offer_services(app: &AppHandle) {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{NSApplication, NSPasteboard, NSPasteboardTypeString};
    use objc2_foundation::NSString;

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = AppHandle]
        struct Services;

        impl Services {
            #[unsafe(method(sendFiles:userData:error:))]
            fn send_files(&self, pasteboard: &NSPasteboard, _data: Option<&NSString>, _error: *mut *mut NSString) {
                crate::open_files(self.ivars(), dropped_files(pasteboard));
            }

            #[unsafe(method(sendText:userData:error:))]
            fn send_text(&self, pasteboard: &NSPasteboard, _data: Option<&NSString>, _error: *mut *mut NSString) {
                if let Some(text) = pasteboard.stringForType(unsafe { NSPasteboardTypeString }) {
                    crate::open_text(self.ivars(), &text.to_string());
                }
            }
        }
    );

    let Some(main) = MainThreadMarker::new() else { return };
    let services = Services::alloc(main).set_ivars(app.clone());
    let services: Retained<Services> = unsafe { msg_send![super(services), init] };
    let provider: &AnyObject = &services;
    unsafe { NSApplication::sharedApplication(main).setServicesProvider(Some(provider)) };
    // Needed for as long as the app runs.
    std::mem::forget(services);
}

#[cfg(test)]
mod tests {
    use super::allowed_by;

    #[test]
    fn a_blocking_rule_wins() {
        let exe = r"C:\Users\A\AppData\Local\Foomp\foomp.exe";
        let allow = r"v2.31|Action=Allow|Active=TRUE|Dir=In|App=c:\users\a\appdata\local\foomp\FOOMP.exe|Name=Foomp|".to_owned();
        let block = allow.replace("Allow", "Block");
        let off = allow.replace("TRUE", "FALSE");
        let other = allow.replace("FOOMP.exe", "localsend.exe");
        let private = allow.replace("|App", "|Profile=Domain|Profile=Private|App");
        let check = |rules: &[&String], active: &[&str]| allowed_by(&rules.iter().map(|r| r.to_string()).collect::<Vec<_>>(), exe, active);
        assert!(check(&[&other, &allow], &["Public"]));
        assert!(!check(&[&allow, &block], &["Public"]));
        assert!(!check(&[&off, &other], &["Private"]));
        assert!(!check(&[], &["Private"]));
        assert!(check(&[&private], &["Private"]));
        assert!(!check(&[&private], &["Private", "Public"]));
        assert!(check(&[], &[]));
    }
}
