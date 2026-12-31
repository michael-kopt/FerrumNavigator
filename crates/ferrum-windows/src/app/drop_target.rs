//! Dropping files into the panels, from the other panel, Explorer or any
//! program that offers files (`CF_HDROP`).
//!
//! A drop copies; with Shift held it moves. On a folder row it goes into
//! that folder, elsewhere into the panel's folder. The drop itself only
//! hands the paths to the main window (`WM_APP_DROPPED`), which asks before
//! anything is written and runs the job. For a move the source is told that
//! nothing happened, so that it never deletes the originals itself.
//!
//! Threading contract: OLE calls the target on the UI thread.

use std::cell::RefCell;
use std::ffi::OsString;
use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::thread::{self, ThreadId};

use ferrum_core::jobs::plan::Operation;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, POINTL, RPC_E_WRONG_THREAD, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget,
    IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, DragQueryFileW, HDROP, IDropTargetHelper};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{Ref, Result, implement};

/// To the main window: lParam is a `Box<Dropped>`.
pub const WM_APP_DROPPED: u32 = WM_APP + 50;

#[derive(Debug)]
pub struct Dropped {
    pub operation: Operation,
    pub paths: Vec<PathBuf>,
    pub target: PathBuf,
}

/// Finds the folder a drop at a screen point would go to.
type FolderAt = Box<dyn Fn(POINT) -> Option<PathBuf>>;

/// Keeps `T` to the thread that made it: other threads get nothing, and
/// dropping it on one leaks it.
struct UiOnly<T> {
    thread: ThreadId,
    value: ManuallyDrop<T>,
}

impl<T> UiOnly<T> {
    fn new(value: T) -> Self {
        Self {
            thread: thread::current().id(),
            value: ManuallyDrop::new(value),
        }
    }

    fn get(&self) -> Result<&T> {
        if self.thread == thread::current().id() {
            Ok(&self.value)
        } else {
            Err(RPC_E_WRONG_THREAD.into())
        }
    }
}

impl<T> Drop for UiOnly<T> {
    fn drop(&mut self) {
        if self.thread == thread::current().id() {
            // SAFETY: dropped once, here, on its own thread.
            unsafe { ManuallyDrop::drop(&mut self.value) };
        }
    }
}

// SAFETY: `get` and `drop` touch the value on its own thread only.
unsafe impl<T> Send for UiOnly<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for UiOnly<T> {}

#[implement(IDropTarget, Agile = false)]
struct Target(UiOnly<State>);

struct State {
    list: HWND,
    main: HWND,
    folder_at: FolderAt,
    /// The files of the drag now over the list.
    paths: RefCell<Vec<PathBuf>>,
    /// Draws the source's drag image.
    helper: Option<IDropTargetHelper>,
}

/// Makes `list` accept files. Undone with `RevokeDragDrop`.
pub fn register(list: HWND, main: HWND, folder_at: FolderAt) -> Result<()> {
    // SAFETY: this thread is initialised for OLE; `list` is its window.
    unsafe {
        let helper = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
        let target: IDropTarget = Target(UiOnly::new(State {
            list,
            main,
            folder_at,
            paths: RefCell::default(),
            helper,
        }))
        .into();
        RegisterDragDrop(list, &target)
    }
}

/// The files in a data object; empty when it offers none.
pub fn files(data: &IDataObject) -> Vec<PathBuf> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    };
    // SAFETY: the medium is an HGLOBAL holding a drop list, as asked for;
    // it stays valid until released here.
    unsafe {
        let Ok(mut medium) = data.GetData(&format) else {
            return Vec::new();
        };
        let drop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        let paths = (0..count)
            .map(|index| {
                let length = DragQueryFileW(drop, index, None) as usize;
                let mut buffer = vec![0u16; length + 1];
                let copied = DragQueryFileW(drop, index, Some(&mut buffer)) as usize;
                PathBuf::from(OsString::from_wide(&buffer[..copied]))
            })
            .collect();
        ReleaseStgMedium(&mut medium);
        paths
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// What a drop of `paths` on `target` would do, given what the source allows.
fn decide(paths: &[PathBuf], target: &Path, shift: bool, allowed: DROPEFFECT) -> Option<Operation> {
    // Into the folder they are in, or a folder onto itself: nothing to do.
    let pointless = paths.is_empty()
        || paths
            .iter()
            .any(|path| same(path, target) || path.parent().is_some_and(|p| same(p, target)));
    if pointless {
        None
    } else if shift && allowed.contains(DROPEFFECT_MOVE) {
        Some(Operation::Move)
    } else if allowed.contains(DROPEFFECT_COPY) {
        Some(Operation::Copy)
    } else {
        None
    }
}

impl State {
    fn plan(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        allowed: DROPEFFECT,
    ) -> Option<(Operation, PathBuf)> {
        // SAFETY: reads the state of the live main window; it is disabled
        // while a dialog is open.
        if !unsafe { IsWindowEnabled(self.main) }.as_bool() {
            return None;
        }
        let folder = (self.folder_at)(POINT { x: at.x, y: at.y })?;
        let shift = keys.contains(MK_SHIFT);
        decide(&self.paths.borrow(), &folder, shift, allowed).map(|op| (op, folder))
    }
}

fn effect_of(operation: Option<Operation>) -> DROPEFFECT {
    match operation {
        Some(Operation::Copy) => DROPEFFECT_COPY,
        Some(Operation::Move) => DROPEFFECT_MOVE,
        None => DROPEFFECT_NONE,
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let this = self.0.get()?;
        let data = data.ok()?;
        *this.paths.borrow_mut() = files(data);
        // SAFETY: OLE passes a valid effect pointer; the helper is given
        // live arguments.
        unsafe {
            *effect = effect_of(this.plan(keys, at, *effect).map(|(op, _)| op));
            if let Some(helper) = &this.helper {
                let _ = helper.DragEnter(this.list, data, &POINT { x: at.x, y: at.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let this = self.0.get()?;
        // SAFETY: as in DragEnter.
        unsafe {
            *effect = effect_of(this.plan(keys, at, *effect).map(|(op, _)| op));
            if let Some(helper) = &this.helper {
                let _ = helper.DragOver(&POINT { x: at.x, y: at.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        let this = self.0.get()?;
        this.paths.borrow_mut().clear();
        if let Some(helper) = &this.helper {
            // SAFETY: a live interface of this thread.
            let _ = unsafe { helper.DragLeave() };
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let this = self.0.get()?;
        // SAFETY: as in DragEnter.
        let planned = unsafe { this.plan(keys, at, *effect) };
        let paths = this.paths.take();
        let shown = effect_of(planned.as_ref().map(|(op, _)| *op));
        // SAFETY: as in DragEnter. The box is taken by the main window, or
        // reclaimed here when posting fails.
        unsafe {
            if let (Some(helper), Ok(data)) = (&this.helper, data.ok()) {
                let _ = helper.Drop(data, &POINT { x: at.x, y: at.y }, shown);
            }
            // A move reports "nothing": some sources delete on "moved".
            *effect = if shown == DROPEFFECT_COPY {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
            if let Some((operation, target)) = planned {
                let raw = Box::into_raw(Box::new(Dropped {
                    operation,
                    paths,
                    target,
                }));
                let sent = PostMessageW(
                    Some(this.main),
                    WM_APP_DROPPED,
                    WPARAM(0),
                    LPARAM(raw as isize),
                );
                if sent.is_err() {
                    drop(Box::from_raw(raw));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_copy_unless_shift_asks_to_move() {
        let both = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        let paths = [PathBuf::from(r"D:\a\one.txt"), PathBuf::from(r"D:\a\sub")];
        let to = |target: &str, shift, allowed| decide(&paths, Path::new(target), shift, allowed);
        assert_eq!(to(r"D:\b", false, both), Some(Operation::Copy));
        assert_eq!(to(r"D:\b", true, both), Some(Operation::Move));
        assert_eq!(to(r"D:\b", true, DROPEFFECT_COPY), Some(Operation::Copy));
        assert_eq!(to(r"D:\b", false, DROPEFFECT_MOVE), None);
        assert_eq!(to(r"d:\A", false, both), None, "where they are");
        assert_eq!(to(r"D:\a\SUB", false, both), None, "onto itself");
        assert_eq!(decide(&[], Path::new(r"D:\b"), false, both), None);
    }
}
