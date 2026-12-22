//! Hands files to the Windows shell without blocking the UI thread.

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::thread;

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

/// Opens `path` with its default verb on a short-lived STA thread. Shell
/// handlers may load DLLs or touch the network, so this never runs on the UI
/// thread. `on_error` runs on that thread with a readable message.
pub fn open(path: PathBuf, on_error: impl FnOnce(String) + Send + 'static) {
    let spawned = thread::Builder::new()
        .name("shell-open".into())
        .spawn(move || {
            if let Err(error) = execute(&path, None, None) {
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

fn execute(
    path: &std::path::Path,
    params: Option<&str>,
    directory: Option<&std::path::Path>,
) -> windows::core::Result<()> {
    let wide = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain([0]).collect() };
    let file = wide(path.as_os_str());
    let params = params.map(|p| wide(p.as_ref()));
    let directory = directory.map(|d| wide(d.as_os_str()));
    let ptr = |v: &Option<Vec<u16>>| v.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    // SAFETY: initialises COM for this new thread only; balanced below.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // The thread exits right after the call, so wait for DDE to finish.
        // For a program, report failures ourselves instead of the shell.
        fMask: if params.is_some() {
            SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI
        } else {
            SEE_MASK_NOASYNC
        },
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: ptr(&params),
        lpDirectory: ptr(&directory),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is fully initialised and the strings outlive the call.
    let result = unsafe { ShellExecuteExW(&mut info) };
    if com.is_ok() {
        // SAFETY: matches the successful CoInitializeEx above on this thread.
        unsafe { CoUninitialize() };
    }
    result
}

/// Starts `program` with `params` in `directory` on a short-lived thread, as
/// [`open`] does. Used for the external editor.
pub fn launch(
    program: String,
    params: String,
    directory: Option<PathBuf>,
    on_error: impl FnOnce(String) + Send + 'static,
) {
    let spawned = thread::Builder::new()
        .name("shell-launch".into())
        .spawn(move || {
            if let Err(error) = execute(
                std::path::Path::new(&program),
                Some(&params),
                directory.as_deref(),
            ) {
                on_error(format!("Cannot start {program}:\n{}", error.message()));
            }
        });
    if let Err(error) = spawned {
        eprintln!("could not start shell thread: {error}");
    }
}
