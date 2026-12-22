//! Hands files to the Windows shell without blocking the UI thread.

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::thread;

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

/// Opens `path` with its default verb on a short-lived STA thread. Shell
/// handlers may load DLLs or touch the network, so this never runs on the UI
/// thread. `on_error` runs on that thread with a readable message.
pub fn open(path: PathBuf, on_error: impl FnOnce(String) + Send + 'static) {
    let spawned = thread::Builder::new()
        .name("shell-open".into())
        .spawn(move || {
            if let Err(error) = open_blocking(&path) {
                on_error(format!(
                    "Cannot open {}:\n{}",
                    path.display(),
                    error.message()
                ));
            }
        });
    if let Err(error) = spawned {
        eprintln!("could not start shell thread: {error}");
    }
}

fn open_blocking(path: &std::path::Path) -> windows::core::Result<()> {
    let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: initialises COM for this new thread only; balanced below.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // The thread exits right after the call, so wait for DDE to finish.
        fMask: SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is fully initialised and `file` outlives the call.
    let result = unsafe { ShellExecuteExW(&mut info) };
    if com.is_ok() {
        // SAFETY: matches the successful CoInitializeEx above on this thread.
        unsafe { CoUninitialize() };
    }
    result
}
