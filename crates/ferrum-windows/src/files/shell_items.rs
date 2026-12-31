//! Explorer integration for panel items: the shell context menu and
//! dragging files out to Explorer or other programs. Both run on the UI
//! thread, which `app::run` initialises for OLE.
//!
//! Items are handed to the shell as ID lists below one folder. The
//! shell owns what happens next (its menu commands, or the drop target's
//! copy or move); dropping into Ferrum's panels waits for the job engine.

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{
    E_INVALIDARG, ERROR_CANCELLED, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize, IDataObject,
};
use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, IDropSource};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_CONTROL_DOWN, CMIC_MASK_PTINVOKE,
    CMIC_MASK_SHIFT_DOWN, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, IContextMenu, IContextMenu2,
    IContextMenu3, ILFindChild, ILFindLastID, ILFree, IShellFolder, SHBindToParent, SHDoDragDrop,
    SHGetDesktopFolder, SHMultiFileProperties, SHOpenFolderAndSelectItems, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
};
use windows::core::{Interface, PCSTR, PCWSTR, Result};

/// Ask the shell to report Unicode strings in the invoke structure.
const CMIC_MASK_UNICODE: u32 = 0x4000;
/// Shell menu command ids start here; 0 means no choice.
const FIRST_COMMAND: u32 = 1;
const LAST_COMMAND: u32 = 0x7FFF;

/// An absolute ID list, freed on drop.
struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    fn parse(path: &Path) -> Result<Pidl> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut pidl = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated and outlives the call; the
        // returned list is owned by the new `Pidl`.
        unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None)? };
        Ok(Pidl(pidl))
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: the list came from SHParseDisplayName and is freed once.
        unsafe { ILFree(Some(self.0)) };
    }
}

/// A UI object (`IContextMenu`, `IDataObject`) for `names` in `folder`.
fn ui_object<T: Interface>(hwnd: HWND, folder: &Path, names: &[OsString]) -> Result<T> {
    let items = names
        .iter()
        .map(|name| Pidl::parse(&folder.join(name)))
        .collect::<Result<Vec<_>>>()?;
    let first = items
        .first()
        .ok_or_else(|| windows::core::Error::from(ERROR_CANCELLED))?;
    let parent = |name: &OsString| folder.join(name).parent().map(Path::to_path_buf);
    if names.iter().any(|name| parent(name) != parent(&names[0])) {
        // From a branch view. The last ids below only mean something in one
        // folder; in another they could name a different file. So these go
        // to the shell as paths of ids below `folder`. (The desktop folder
        // takes absolute ones too, but its menu's Delete does nothing.)
        let root = Pidl::parse(folder)?;
        // SAFETY: the lists are live for the calls; the found ones point
        // into them.
        return unsafe {
            let below: Vec<*const ITEMIDLIST> = items
                .iter()
                .map(|item| ILFindChild(root.0, item.0).cast_const())
                .collect();
            if below.iter().any(|ids| ids.is_null()) {
                return Err(E_INVALIDARG.into());
            }
            let desktop = SHGetDesktopFolder()?;
            let root: IShellFolder = desktop.BindToObject(root.0, None)?;
            root.GetUIObjectOf(hwnd, &below, None)
        };
    }
    // SAFETY: the lists are live for the calls; the last ids point into them.
    unsafe {
        let parent: IShellFolder = SHBindToParent(first.0, None)?;
        let children: Vec<*const ITEMIDLIST> = items
            .iter()
            .map(|item| ILFindLastID(item.0).cast_const())
            .collect();
        parent.GetUIObjectOf(hwnd, &children, None)
    }
}

/// Opens Explorer with `names` in `folder` selected; from a branch view, those
/// that are in the folder of the first. For a thread that does not use COM
/// otherwise: Explorer may take a while.
pub fn show_in_explorer(folder: &Path, names: &[OsString]) -> Result<()> {
    let paths: Vec<_> = names.iter().map(|name| folder.join(name)).collect();
    let parent = paths.first().and_then(|path| path.parent());
    let parent = parent.ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
    // SAFETY: COM is initialised for this thread and balanced below, after
    // the lists are gone.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()? };
    let shown = (|| {
        let root = Pidl::parse(parent)?;
        let items = paths
            .iter()
            .filter(|path| path.parent() == Some(parent))
            .map(|path| Pidl::parse(path))
            .collect::<Result<Vec<_>>>()?;
        let lists: Vec<*const ITEMIDLIST> = items.iter().map(|item| item.0.cast_const()).collect();
        // SAFETY: the lists are live for the call.
        unsafe { SHOpenFolderAndSelectItems(root.0, Some(&lists), 0) }
    })();
    // SAFETY: balances the call above.
    unsafe { CoUninitialize() };
    shown
}

/// The context menu of `names` in `folder`, or the folder's background
/// menu (New, Paste, Properties) when `names` is empty.
pub fn context_menu(hwnd: HWND, folder: &Path, names: &[OsString]) -> Result<IContextMenu> {
    if !names.is_empty() {
        return ui_object(hwnd, folder, names);
    }
    let pidl = Pidl::parse(folder)?;
    // SAFETY: the list is live for the calls.
    unsafe {
        let desktop = SHGetDesktopFolder()?;
        let shell_folder: IShellFolder = desktop.BindToObject(pidl.0, None)?;
        shell_folder.CreateViewObject(hwnd)
    }
}

/// Shows `menu` at `at` (screen coordinates) and runs the chosen command.
/// While it is open, `active` holds the menu so the owner window can
/// forward owner-drawn submenu messages through [`forward_menu_message`].
pub fn track(
    hwnd: HWND,
    menu: &IContextMenu,
    at: POINT,
    folder: &Path,
    active: &std::cell::RefCell<Option<IContextMenu>>,
) -> Result<()> {
    // SAFETY: reads this thread's keyboard state.
    let (shift, ctrl) = unsafe {
        (
            GetKeyState(i32::from(VK_SHIFT.0)) < 0,
            GetKeyState(i32::from(VK_CONTROL.0)) < 0,
        )
    };
    // SAFETY: the popup menu is created, filled by the shell, tracked and
    // destroyed here; `menu` is live throughout.
    let command = unsafe {
        let popup = CreatePopupMenu()?;
        let flags = CMF_NORMAL | CMF_EXPLORE | if shift { CMF_EXTENDEDVERBS } else { 0 };
        let filled = menu.QueryContextMenu(popup, 0, FIRST_COMMAND, LAST_COMMAND, flags);
        if filled.is_err() {
            let _ = DestroyMenu(popup);
            return filled.ok();
        }
        *active.borrow_mut() = Some(menu.clone());
        let chosen = TrackPopupMenuEx(
            popup,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            at.x,
            at.y,
            hwnd,
            None,
        );
        active.borrow_mut().take();
        let _ = DestroyMenu(popup);
        chosen.0 as u32
    };
    if command < FIRST_COMMAND {
        return Ok(());
    }
    let offset = (command - FIRST_COMMAND) as usize;
    let directory: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut mask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
    if shift {
        mask |= CMIC_MASK_SHIFT_DOWN;
    }
    if ctrl {
        mask |= CMIC_MASK_CONTROL_DOWN;
    }
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: mask,
        hwnd,
        // A command offset in place of a verb string (MAKEINTRESOURCE).
        lpVerb: PCSTR(offset as *const u8),
        lpVerbW: PCWSTR(offset as *const u16),
        lpDirectoryW: PCWSTR(directory.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: at,
        ..Default::default()
    };
    // SAFETY: `info` is an initialised CMINVOKECOMMANDINFOEX, which begins
    // with CMINVOKECOMMANDINFO; `directory` outlives the call.
    let result = unsafe { menu.InvokeCommand((&raw const info).cast::<CMINVOKECOMMANDINFO>()) };
    match result {
        Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => Ok(()),
        other => other,
    }
}

/// Lets an open shell menu draw and fill its submenus (Send to, Open
/// with). Returns the result when the menu handled the message.
pub fn forward_menu_message(
    menu: &IContextMenu,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    // SAFETY: forwards the message to a live context menu during tracking.
    unsafe {
        if let Ok(menu3) = menu.cast::<IContextMenu3>() {
            let mut result = LRESULT(0);
            return menu3
                .HandleMenuMsg2(msg, wparam, lparam, Some(&mut result))
                .ok()
                .map(|()| result);
        }
        if let Ok(menu2) = menu.cast::<IContextMenu2>() {
            return menu2
                .HandleMenuMsg(msg, wparam, lparam)
                .ok()
                .map(|()| LRESULT(0));
        }
    }
    None
}

/// Drags `names` in `folder` with the shell's drag loop, which returns when
/// the items are dropped or the drag is cancelled. The drop target performs
/// any copy or move.
pub fn drag(hwnd: HWND, folder: &Path, names: &[OsString]) -> Result<()> {
    let data: IDataObject = ui_object(hwnd, folder, names)?;
    // SAFETY: a modal OLE drag loop on this thread, which is initialised
    // for OLE; the shell supplies the drop source and drag image.
    unsafe {
        SHDoDragDrop(
            Some(hwnd),
            &data,
            None::<&IDropSource>,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
        )?;
    }
    Ok(())
}

/// Windows' own window with the properties of `names` in `folder`.
pub fn properties(hwnd: HWND, folder: &Path, names: &[OsString]) -> Result<()> {
    let data: IDataObject = ui_object(hwnd, folder, names)?;
    // SAFETY: the shell keeps the object as long as its window is open.
    unsafe { SHMultiFileProperties(&data, 0) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

    const CMIC_MASK_NOASYNC: u32 = 0x100;
    const CMIC_MASK_FLAG_NO_UI: u32 = 0x400;

    #[test]
    fn items_of_several_folders_stay_the_ones_that_were_chosen() {
        let root = ferrum_core::testing::temp_root()
            .join(format!("ferrum-shell-items-{}", std::process::id()));
        for folder in ["a", "b"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join("same.txt"), folder).unwrap();
        }
        std::fs::write(root.join("same.txt"), "not chosen").unwrap();
        // The shell answers with long names and the case on the disk, however
        // the temporary folder is spelled (`RUNNER~1`).
        let real = std::fs::canonicalize(&root).unwrap();
        let real = Path::new(real.to_str().unwrap().trim_start_matches(r"\\?\"));
        let names: Vec<OsString> = vec!["a\\same.txt".into(), "b\\same.txt".into()];
        // SAFETY: OLE is initialised on this thread for as long as the
        // objects live.
        let dragged = unsafe {
            OleInitialize(None).unwrap();
            let data: IDataObject = ui_object(HWND::default(), &root, &names).unwrap();
            let dragged = crate::app::drop_target::files(&data);
            drop(data);
            let menu = context_menu(HWND::default(), &root, &names);
            // Deletes for good, without asking: only the chosen two may go.
            let info = CMINVOKECOMMANDINFO {
                cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                fMask: CMIC_MASK_FLAG_NO_UI | CMIC_MASK_SHIFT_DOWN | CMIC_MASK_NOASYNC,
                lpVerb: windows::core::s!("delete"),
                ..Default::default()
            };
            let menu = menu.unwrap();
            let popup = CreatePopupMenu().unwrap();
            menu.QueryContextMenu(popup, 0, FIRST_COMMAND, LAST_COMMAND, CMF_NORMAL)
                .unwrap();
            menu.InvokeCommand(&info).unwrap();
            let _ = DestroyMenu(popup);
            drop(menu);

            OleUninitialize();
            dragged
        };
        let expected: Vec<_> = names.iter().map(|name| real.join(name)).collect();
        let gone = expected.iter().all(|path| !path.exists());
        let kept = root.join("same.txt").exists();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(dragged, expected);
        assert!(gone && kept, "gone: {gone}, kept: {kept}");
    }
}
