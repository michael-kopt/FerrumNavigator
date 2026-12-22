//! Deleting through the shell's `IFileOperation`, on a thread of its own so
//! the panels stay responsive.
//!
//! Recycling uses `FOFX_RECYCLEONDELETE` with `FOF_WANTNUKEWARNING`: when an
//! item cannot go to the Recycle Bin (too large for its quota, or on a share
//! or a drive without one) the shell stops and asks before deleting it for
//! good. Without that flag it would delete permanently without a word.
//! `FOF_NOCONFIRMATION` only skips the shell's own "are you sure", which
//! the app has already asked.

use std::path::PathBuf;
use std::thread;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING,
    FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName,
};
use windows::core::HSTRING;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMode {
    Recycle,
    Permanent,
}

/// How a delete ended.
#[derive(Debug)]
pub enum Outcome {
    Done,
    /// The user cancelled, or declined a permanent delete the shell asked
    /// about; some items may be left.
    Stopped,
    Failed(String),
}

/// Deletes `paths` on a new thread; `done` runs on that thread afterwards.
/// The shell's own dialogs (progress, errors, the permanent-delete warning)
/// are owned by `owner`.
pub fn delete(
    owner: HWND,
    paths: Vec<PathBuf>,
    mode: DeleteMode,
    done: impl FnOnce(Outcome) + Send + 'static,
) {
    let owner = owner.0 as usize;
    let spawned = thread::Builder::new()
        .name("shell-delete".to_owned())
        .spawn(move || done(run(HWND(owner as *mut _), &paths, mode)));
    // A thread that cannot start deletes nothing; there is no one to tell
    // but the user, who sees the items stay.
    drop(spawned);
}

fn run(owner: HWND, paths: &[PathBuf], mode: DeleteMode) -> Outcome {
    // SAFETY: COM is initialised for this new thread and balanced below;
    // every interface is released before CoUninitialize.
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_err() {
            return Outcome::Failed("Could not start the shell.".to_owned());
        }
        let outcome = perform(owner, paths, mode);
        CoUninitialize();
        outcome
    }
}

/// # Safety
/// COM must be initialised (STA) on this thread.
unsafe fn perform(owner: HWND, paths: &[PathBuf], mode: DeleteMode) -> Outcome {
    let flags = match mode {
        DeleteMode::Recycle => {
            FOF_NOCONFIRMATION.0 | FOF_ALLOWUNDO.0 | FOFX_RECYCLEONDELETE.0 | FOF_WANTNUKEWARNING.0
        }
        DeleteMode::Permanent => FOF_NOCONFIRMATION.0,
    };
    let result = (|| -> windows::core::Result<bool> {
        // SAFETY: plain COM calls on interfaces owned by this function.
        unsafe {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            operation.SetOwnerWindow(owner)?;
            operation.SetOperationFlags(FILEOPERATION_FLAGS(flags))?;
            for path in paths {
                let item: IShellItem =
                    SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
                operation.DeleteItem(&item, None)?;
            }
            let performed = operation.PerformOperations();
            let aborted = operation.GetAnyOperationsAborted()?.as_bool();
            match performed {
                Ok(()) => Ok(aborted),
                // Cancelled by the user: report it as stopped, not failed.
                Err(_) if aborted => Ok(true),
                Err(error) => Err(error),
            }
        }
    })();
    match result {
        Ok(false) => Outcome::Done,
        Ok(true) => Outcome::Stopped,
        Err(error) => Outcome::Failed(format!("Could not delete:\n{}", error.message())),
    }
}
