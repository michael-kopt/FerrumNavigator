//! Asks for a file to save to or to open, with the dialogs of Windows.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

/// Runs the dialog and returns the chosen path.
///
/// # Safety
/// On the thread that made the dialog.
unsafe fn show(dialog: &IFileDialog, owner: HWND) -> Result<PathBuf> {
    // SAFETY: the path is copied before it is freed.
    unsafe {
        dialog.Show(Some(owner))?;
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = HSTRING::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Path::new(&path.to_os_string()).to_path_buf())
    }
}

/// A folder, starting at `from`. `None` when the user cancels. Runs a modal
/// loop: hold no borrows.
pub fn ask_folder(owner: HWND, from: &Path) -> Option<PathBuf> {
    // SAFETY: COM runs on this thread; strings outlive the calls.
    unsafe {
        let dialog: IFileDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()? | FOS_FORCEFILESYSTEM | FOS_PICKFOLDERS;
        dialog.SetOptions(options).ok()?;
        let folder: Result<IShellItem> =
            SHCreateItemFromParsingName(&HSTRING::from(from.as_os_str()), None);
        if let Ok(folder) = folder {
            let _ = dialog.SetFolder(&folder);
        }
        show(&dialog, owner).ok()
    }
}

/// A text file to read. `None` when the user cancels, as above.
pub fn ask_text_file(owner: HWND, title: &str) -> Option<PathBuf> {
    let kinds = [
        COMDLG_FILTERSPEC {
            pszName: w!("Text files (*.txt)"),
            pszSpec: w!("*.txt"),
        },
        COMDLG_FILTERSPEC {
            pszName: w!("All files"),
            pszSpec: w!("*.*"),
        },
    ];
    // SAFETY: as above.
    unsafe {
        let dialog: IFileDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()? | FOS_FORCEFILESYSTEM;
        dialog.SetOptions(options).ok()?;
        dialog.SetFileTypes(&kinds).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        show(&dialog, owner).ok()
    }
}

/// A program to run. `None` when the user cancels, as above.
pub fn ask_program(owner: HWND, title: &str) -> Option<PathBuf> {
    let kinds = [COMDLG_FILTERSPEC {
        pszName: w!("Programs (*.exe)"),
        pszSpec: w!("*.exe"),
    }];
    // SAFETY: as above.
    unsafe {
        let dialog: IFileDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()? | FOS_FORCEFILESYSTEM;
        dialog.SetOptions(options).ok()?;
        dialog.SetFileTypes(&kinds).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        show(&dialog, owner).ok()
    }
}

/// `None` when the user cancels. Runs a modal loop: hold no borrows.
pub fn ask_tab_file(owner: HWND, save: bool) -> Option<PathBuf> {
    let title = if save { "Save tabs" } else { "Load tabs" };
    ask(owner, save, title, ("Saved tabs", "tabs")).ok()
}

/// A text file with the names of marked items, as above.
pub fn ask_marks_file(owner: HWND, save: bool) -> Option<PathBuf> {
    let title = if save { "Save marks" } else { "Load marks" };
    ask(owner, save, title, ("Text files", "txt")).ok()
}

fn ask(owner: HWND, save: bool, title: &str, (kind, ending): (&str, &str)) -> Result<PathBuf> {
    let name = HSTRING::from(format!("{kind} (*.{ending})"));
    let pattern = HSTRING::from(format!("*.{ending}"));
    let kinds = [
        COMDLG_FILTERSPEC {
            pszName: PCWSTR(name.as_ptr()),
            pszSpec: PCWSTR(pattern.as_ptr()),
        },
        COMDLG_FILTERSPEC {
            pszName: w!("All files"),
            pszSpec: w!("*.*"),
        },
    ];
    let class = if save {
        &FileSaveDialog
    } else {
        &FileOpenDialog
    };
    // SAFETY: COM runs on this thread; strings outlive the calls.
    unsafe {
        let dialog: IFileDialog = CoCreateInstance(class, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM)?;
        dialog.SetFileTypes(&kinds)?;
        dialog.SetDefaultExtension(&HSTRING::from(ending))?;
        dialog.SetTitle(&HSTRING::from(title))?;
        show(&dialog, owner)
    }
}

/// Another name for a file, starting with the one it has. Asks before one
/// that is there is chosen. `None` when the user cancels, as above.
pub fn ask_save_as(owner: HWND, path: &Path) -> Option<PathBuf> {
    let kinds = [COMDLG_FILTERSPEC {
        pszName: w!("All files"),
        pszSpec: w!("*.*"),
    }];
    // SAFETY: COM runs on this thread; strings outlive the calls.
    unsafe {
        let dialog: IFileDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()? | FOS_FORCEFILESYSTEM;
        dialog.SetOptions(options).ok()?;
        dialog.SetFileTypes(&kinds).ok()?;
        dialog.SetFileName(&HSTRING::from(path.file_name()?)).ok()?;
        let folder: Result<IShellItem> =
            SHCreateItemFromParsingName(&HSTRING::from(path.parent()?.as_os_str()), None);
        if let Ok(folder) = folder {
            let _ = dialog.SetFolder(&folder);
        }
        show(&dialog, owner).ok()
    }
}

/// The file of a private key, starting in the user's `.ssh` folder. `None`
/// when the user cancels, as above.
pub fn ask_key(owner: HWND) -> Option<PathBuf> {
    // SAFETY: as above.
    unsafe {
        let dialog: IFileDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()? | FOS_FORCEFILESYSTEM;
        dialog.SetOptions(options).ok()?;
        dialog.SetTitle(w!("Private key")).ok()?;
        if let Some(home) = std::env::var_os("USERPROFILE") {
            let folder = HSTRING::from(Path::new(&home).join(".ssh").as_os_str());
            let folder: Result<IShellItem> = SHCreateItemFromParsingName(&folder, None);
            if let Ok(folder) = folder {
                dialog.SetFolder(&folder).ok()?;
            }
        }
        show(&dialog, owner).ok()
    }
}
