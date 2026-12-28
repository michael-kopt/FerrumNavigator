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

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use windows::Win32::Foundation::{E_ABORT, HWND};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::PropertiesSystem::{PDOPS_CANCELLED, PDOPS_RUNNING, PDOPSTATUS};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING,
    FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IOperationsProgressDialog, IOperationsProgressDialog_Impl,
    IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY, SPACTION,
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

/// The main window, which owns the shell's dialogs for `recycle`.
static OWNER: AtomicUsize = AtomicUsize::new(0);

pub fn set_owner(main: HWND) {
    OWNER.store(main.0 as usize, Ordering::Relaxed);
}

/// Moves one item to the Recycle Bin and waits for it. For worker threads
/// that do not use COM otherwise.
pub fn recycle(path: &Path) -> io::Result<()> {
    let owner = HWND(OWNER.load(Ordering::Relaxed) as *mut _);
    match run(
        owner,
        &[path.to_path_buf()],
        DeleteMode::Recycle,
        Watch::default(),
    ) {
        Outcome::Done => Ok(()),
        Outcome::Stopped => Err(io::Error::other("It was not deleted.")),
        Outcome::Failed(message) => Err(io::Error::other(message)),
    }
}

/// Deletes `paths` on a new thread; `done` runs on that thread afterwards.
/// The shell's own dialogs (errors, the permanent-delete warning) are owned by
/// `owner`. `watch` hears of the progress and can stop it.
pub fn delete(
    owner: HWND,
    paths: Vec<PathBuf>,
    mode: DeleteMode,
    watch: Watch,
    done: impl FnOnce(Outcome) + Send + 'static,
) {
    let owner = owner.0 as usize;
    let spawned = thread::Builder::new()
        .name("shell-delete".to_owned())
        .spawn(move || done(run(HWND(owner as *mut _), &paths, mode, watch)));
    // A thread that cannot start deletes nothing; there is no one to tell
    // but the user, who sees the items stay.
    drop(spawned);
}

fn run(owner: HWND, paths: &[PathBuf], mode: DeleteMode, watch: Watch) -> Outcome {
    // SAFETY: COM is initialised for this new thread and balanced below;
    // every interface is released before CoUninitialize.
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_err() {
            return Outcome::Failed("Could not start the shell.".to_owned());
        }
        let outcome = perform(owner, paths, mode, watch);
        CoUninitialize();
        outcome
    }
}

/// # Safety
/// COM must be initialised (STA) on this thread.
unsafe fn perform(owner: HWND, paths: &[PathBuf], mode: DeleteMode, watch: Watch) -> Outcome {
    let flags = match mode {
        DeleteMode::Recycle => {
            FOF_NOCONFIRMATION.0 | FOF_ALLOWUNDO.0 | FOFX_RECYCLEONDELETE.0 | FOF_WANTNUKEWARNING.0
        }
        DeleteMode::Permanent => FOF_NOCONFIRMATION.0,
    };
    let refused = Arc::new(Mutex::new(None));
    let stop = watch.stop.clone();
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
            let progress: IOperationsProgressDialog = NoProgress(watch).into();
            operation.SetProgressDialog(&progress)?;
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
                Err(_) if aborted || stop.load(Ordering::Relaxed) => Ok(true),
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
        // The shell then says that the file does not exist.
        Err(_) if paths.iter().any(|path| too_long_for_shell(path)) => Outcome::Failed(
            "Windows cannot delete this here, because its path on the network is longer than \
             260 characters.\n\nNothing was deleted. Give a folder above it a shorter name \
             first."
                .to_owned(),
        ),
        Err(error) => Outcome::Failed(format!("Could not delete:\n{}", error.message())),
    }
}

/// The shell takes long paths on a drive, but not on a share.
fn too_long_for_shell(path: &Path) -> bool {
    let text = path.as_os_str();
    text.len() >= 260 && text.to_string_lossy().starts_with(r"\\")
}

/// Hears how far a deletion is, and stops it.
#[derive(Default)]
pub struct Watch {
    pub stop: Arc<AtomicBool>,
    /// Gets the percentage, on the thread that deletes.
    pub tell: Option<Box<dyn Fn(u32) + Send + Sync>>,
}

/// Takes the place of the shell's progress window. That would come to the
/// front for every item, and it has crashed in dui70.dll, on a thread of the
/// shell, taking the program with it. Unlike `FOF_SILENT` it leaves everything else as it
/// is, the warning before deleting for good above all.
#[implement(IOperationsProgressDialog)]
struct NoProgress(Watch);

impl IOperationsProgressDialog_Impl for NoProgress_Impl {
    fn StartProgressDialog(&self, _: HWND, _: u32) -> Result<()> {
        Ok(())
    }
    fn StopProgressDialog(&self) -> Result<()> {
        Ok(())
    }
    fn SetOperation(&self, _: SPACTION) -> Result<()> {
        Ok(())
    }
    fn SetMode(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn UpdateProgress(
        &self,
        points: u64,
        all_points: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
    ) -> Result<()> {
        if let Some(tell) = &self.0.tell {
            let percent = (points.saturating_mul(100))
                .checked_div(all_points)
                .unwrap_or(0);
            tell(percent.min(100) as u32);
        }
        Ok(())
    }
    fn UpdateLocations(
        &self,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
    ) -> Result<()> {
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
    fn GetMilliseconds(&self, elapsed: *mut u64, remaining: *mut u64) -> Result<()> {
        for time in [elapsed, remaining] {
            if !time.is_null() {
                // SAFETY: the shell passes out-parameters that are valid for
                // the call.
                unsafe { *time = 0 };
            }
        }
        Ok(())
    }
    fn GetOperationStatus(&self) -> Result<PDOPSTATUS> {
        Ok(if self.0.stop.load(Ordering::Relaxed) {
            PDOPS_CANCELLED
        } else {
            PDOPS_RUNNING
        })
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
