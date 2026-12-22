//! Deleting through the shell's `IFileOperation`, on a thread of its own so
//! the panels stay responsive.
//!
//! Recycling uses `FOFX_RECYCLEONDELETE` with `FOF_WANTNUKEWARNING`: when an
//! item cannot go to the Recycle Bin (too large for its quota, or on a share
//! or a drive without one) the shell stops and asks before deleting it for
//! good. That warning does not cover everything: files on a network share
//! would go for good without a word. So a [`Guard`] looks at each item just
//! before it is deleted, and stops when the shell does not mean to recycle it.
//! `FOF_NOCONFIRMATION` only skips the shell's own "are you sure", which
//! the app has already asked.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use windows::Win32::Foundation::{E_ABORT, HWND};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING,
    FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY,
    TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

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
    let refused = Arc::new(Mutex::new(None));
    let result = (|| -> windows::core::Result<bool> {
        // SAFETY: plain COM calls on interfaces owned by this function.
        unsafe {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            operation.SetOwnerWindow(owner)?;
            operation.SetOperationFlags(FILEOPERATION_FLAGS(flags))?;
            if mode == DeleteMode::Recycle {
                let sink: IFileOperationProgressSink = Guard(refused.clone()).into();
                operation.Advise(&sink)?;
            }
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
    let refused = refused.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(name) = refused {
        return Outcome::Failed(format!(
            "This cannot go to the Recycle Bin, so it was not deleted:\n{name}\n\n\
             Use Delete permanently (Shift+F8) if you do not need it any more."
        ));
    }
    match result {
        Ok(false) => Outcome::Done,
        Ok(true) => Outcome::Stopped,
        Err(error) => Outcome::Failed(format!("Could not delete:\n{}", error.message())),
    }
}

/// Watches a recycle operation and aborts it at the first item that would
/// be deleted for good, whose name it leaves here.
#[implement(IFileOperationProgressSink)]
struct Guard(Arc<Mutex<Option<String>>>);

impl IFileOperationProgressSink_Impl for Guard_Impl {
    fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0 {
            return Ok(());
        }
        // SAFETY: the item is live for the call; the string it returns is
        // ours to free.
        let name = item.as_ref().and_then(|item| unsafe {
            let text = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
            let name = text.to_string().ok();
            CoTaskMemFree(Some(text.0.cast_const().cast()));
            name
        });
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.unwrap_or_default());
        Err(E_ABORT.into())
    }

    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}
