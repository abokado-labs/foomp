//! "Send with Foomp" in File Explorer's right-click menu, for the Store
//! package. Windows only takes such items from a component like this one; the
//! ordinary installer writes registry entries instead. Explorer loads it in a
//! process of its own, and all it does is start the app with the chosen files.
#![cfg(windows)]

use std::ffi::c_void;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicPtr, Ordering};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOTIMPL, E_POINTER, HINSTANCE, HMODULE, MAX_PATH, S_FALSE};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECS_ENABLED, IEnumExplorerCommand, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray, SHStrDupW, SIGDN_FILESYSPATH,
};
use windows::core::{BOOL, GUID, HRESULT, HSTRING, IUnknown, Interface, PWSTR, Ref, Result, implement};

/// Also in the package's manifest.
const CLASS: GUID = GUID::from_u128(0xC4A70B9A52D44CA5A7C6AC6D3D226A69);

static MODULE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// The app, which is in the same folder.
fn app() -> Result<PathBuf> {
    let mut buffer = [0u16; MAX_PATH as usize * 4];
    let length = unsafe { GetModuleFileNameW(Some(HMODULE(MODULE.load(Ordering::Relaxed))), &mut buffer) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(E_FAIL.into());
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buffer[..length])).with_file_name("foomp.exe"))
}

#[implement(IExplorerCommand)]
struct Send;

impl IExplorerCommand_Impl for Send_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        unsafe { SHStrDupW(&HSTRING::from("Send with Foomp")) }
    }
    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        unsafe { SHStrDupW(&HSTRING::from(app()?.as_os_str())) }
    }
    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLASS)
    }
    fn GetState(&self, _items: Ref<IShellItemArray>, _slow: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }
    fn Invoke(&self, items: Ref<IShellItemArray>, _context: Ref<IBindCtx>) -> Result<()> {
        let Some(items) = items.as_ref() else { return Ok(()) };
        let app = app()?;
        // Windows takes some 32,000 characters at once. The app adds up what it
        // gets from several starts.
        const MOST: usize = 24_000;
        let (mut command, mut length) = (Command::new(&app), 0);
        unsafe {
            for index in 0..items.GetCount()? {
                // Things that are not files, such as a phone, have no path.
                let Ok(path) = items.GetItemAt(index)?.GetDisplayName(SIGDN_FILESYSPATH) else { continue };
                let file = HSTRING::from_wide(path.as_wide());
                CoTaskMemFree(Some(path.0 as *const c_void));
                if length > 0 && length + file.len() + 3 > MOST {
                    command.spawn()?;
                    (command, length) = (Command::new(&app), 0);
                }
                length += file.len() + 3;
                command.arg(file.to_os_string());
            }
        }
        if length > 0 {
            command.spawn()?;
        }
        Ok(())
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, id: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let command: IExplorerCommand = Send.into();
        unsafe { command.query(id, object).ok() }
    }
    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// # Safety
/// Called by Windows, with pointers it keeps valid.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(class: *const GUID, id: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if class.is_null() || id.is_null() || object.is_null() {
        return E_POINTER;
    }
    unsafe {
        *object = std::ptr::null_mut();
        if *class != CLASS {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = Factory.into();
        factory.query(id, object)
    }
}

/// Never unloaded early; its process ends soon after the menu closes.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0, Ordering::Relaxed);
    }
    true.into()
}
