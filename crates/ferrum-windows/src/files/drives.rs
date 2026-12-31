//! The drives offered by Alt+F1 / Alt+F2.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    GetVolumePathNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{HSTRING, PCWSTR};

use ferrum_core::remote::device;
use ferrum_core::{Side, text};

/// What the drive of a folder gives out at least, in bytes. May wait for the
/// drive.
pub fn cluster_size(folder: &Path) -> Option<u64> {
    let folder = crate::files::fs_enum::wide_path(folder);
    let mut root = vec![0u16; folder.len() + 2];
    let (mut sectors, mut bytes) = (0, 0);
    // SAFETY: strings that end with a zero and out-parameters, all of which
    // outlive the calls.
    unsafe {
        GetVolumePathNameW(PCWSTR(folder.as_ptr()), &mut root).ok()?;
        let root = PCWSTR(root.as_ptr());
        GetDiskFreeSpaceW(
            root,
            Some(&raw mut sectors),
            Some(&raw mut bytes),
            None,
            None,
        )
        .ok()?;
    }
    Some(u64::from(sectors) * u64::from(bytes)).filter(|size| *size > 0)
}

/// lParam is a boxed [`Space`].
pub const WM_APP_SPACE: u32 = WM_APP + 9;

// GetDriveTypeW results (WinBase.h); defined here rather than pulling in the
// large Win32_System_WindowsProgramming feature for five constants.
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    /// Upper case.
    pub letter: char,
    kind: u32,
    label: Option<String>,
}

impl Drive {
    /// "&C:" (its letter as the mnemonic), a tab, then the volume label or
    /// the kind of drive.
    pub fn menu_text(&self) -> String {
        let kind = match self.kind {
            DRIVE_REMOVABLE => "Removable drive",
            DRIVE_FIXED => "Local disk",
            DRIVE_REMOTE => "Network drive",
            DRIVE_CDROM => "CD/DVD drive",
            DRIVE_RAMDISK => "RAM disk",
            _ => "Drive",
        };
        let description = match &self.label {
            Some(label) => format!("{} ({kind})", label.replace('&', "&&")),
            None => kind.to_owned(),
        };
        format!("&{}:\t{description}", self.letter)
    }
}

/// How much room a panel's drive or share has.
#[derive(Debug)]
pub struct Space {
    pub side: Side,
    pub root: String,
    /// On a server any folder may be on another volume.
    pub folder: PathBuf,
    /// Empty when the drive did not say.
    pub text: String,
}

/// The drive or share a location is on, with a trailing backslash.
pub fn root_of(path: &Path) -> Option<String> {
    if let Some(letter) = ferrum_core::panel::location::drive_letter(path) {
        return Some(format!("{letter}:\\"));
    }
    let text = path.to_string_lossy();
    let mut parts = text.strip_prefix(r"\\")?.split('\\');
    let (server, share) = (parts.next()?, parts.next()?);
    (!server.is_empty() && !share.is_empty()).then(|| format!(r"\\{server}\{share}\"))
}

/// Posts [`WM_APP_SPACE`] to `main`. On a thread of its own, since a drive
/// that sleeps or a server that is off takes long to answer. Returns whether
/// it started.
pub fn ask_space(main: HWND, side: Side, root: String, folder: PathBuf) -> bool {
    let target = main.0 as usize;
    std::thread::Builder::new()
        .name("drive-space".to_owned())
        .spawn(move || {
            let text = space_text(&root, &folder).unwrap_or_default();
            let raw = Box::into_raw(Box::new(Space {
                side,
                root,
                folder,
                text,
            }));
            // SAFETY: on success the main window takes ownership of the box;
            // on failure it is reclaimed here.
            unsafe {
                let main = Some(HWND(target as *mut _));
                if PostMessageW(main, WM_APP_SPACE, WPARAM(0), LPARAM(raw as isize)).is_err() {
                    drop(Box::from_raw(raw));
                }
            }
        })
        .is_ok()
}

fn space_text(root: &str, folder: &Path) -> Option<String> {
    let device = Path::new(root);
    if device::is_on(device) {
        let name = device::name_of(device)?;
        let asked = match device::abilities(device).only_storages {
            true => device,
            false => folder,
        };
        // Some servers say nothing, or that they have nothing at all.
        let space =
            device::space(asked).filter(|(free, total)| (1..).contains(total) && free <= total);
        let Some((free, total)) = space else {
            return Some(format!("[{name}]"));
        };
        return Some(format!(
            "[{name}]  {} of {} free",
            text::human_bytes(free),
            text::human_bytes(total)
        ));
    }
    let root = HSTRING::from(root);
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: `root` is NUL-terminated; the out-parameters are valid.
    unsafe {
        GetDiskFreeSpaceExW(&root, Some(&raw mut free), Some(&raw mut total), None).ok()?;
    }
    Some(format!(
        "[{}]  {} of {} free",
        volume_label(&root).as_deref().unwrap_or("_none_"),
        text::human_bytes(free),
        text::human_bytes(total)
    ))
}

/// The present drive letters. Labels are read for local disks only: asking
/// an empty optical drive or a disconnected network drive can block.
pub fn list() -> Vec<Drive> {
    // SAFETY: plain query without arguments.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| {
            let letter = char::from(b'A' + bit);
            let root = HSTRING::from(format!("{letter}:\\"));
            // SAFETY: `root` is a valid NUL-terminated string.
            let kind = unsafe { GetDriveTypeW(&root) };
            let label = (kind == DRIVE_FIXED).then(|| volume_label(&root)).flatten();
            Drive {
                letter,
                kind,
                label,
            }
        })
        .collect()
}

/// Where Windows shows the phones that are linked with Phone Link.
pub fn linked_folder() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").filter(|home| !home.is_empty())?;
    Some(Path::new(&home).join("CrossDevice"))
}

/// The phones linked with Phone Link: their names and the folders that Windows
/// shows their files in. May wait for the disk.
pub fn linked_phones() -> Vec<(String, PathBuf)> {
    linked_folder()
        .map(|folder| phones_in(&folder))
        .unwrap_or_default()
}

fn phones_in(folder: &Path) -> Vec<(String, PathBuf)> {
    let Ok(found) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    // Beside the phones there may be files and folders without a storage.
    let mut phones: Vec<_> = found
        .flatten()
        .map(|phone| {
            let name = phone.file_name().to_string_lossy().into_owned();
            (name, phone.path().join("storage"))
        })
        .filter(|(_, storage)| storage.is_dir())
        .collect();
    phones.sort();
    phones
}

/// Whether `path` is on a share or a network drive. Does not ask the server.
pub fn is_remote(path: &Path) -> bool {
    match ferrum_core::panel::location::drive_letter(path) {
        // SAFETY: the root is a valid NUL-terminated string.
        Some(letter) => unsafe {
            GetDriveTypeW(&HSTRING::from(format!("{letter}:\\"))) == DRIVE_REMOTE
        },
        None => path.to_string_lossy().starts_with(r"\\"),
    }
}

fn volume_label(root: &HSTRING) -> Option<String> {
    let mut name = [0u16; 261];
    // SAFETY: `root` is NUL-terminated; the buffer length is passed by slice.
    unsafe { GetVolumeInformationW(root, Some(&mut name), None, None, None, None) }.ok()?;
    let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    let label = String::from_utf16_lossy(&name[..length]);
    (!label.is_empty()).then_some(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_root_is_a_drive_or_a_share() {
        let root = |path: &str| root_of(Path::new(path));
        assert_eq!(root(r"D:\Projects\a").as_deref(), Some(r"D:\"));
        assert_eq!(
            root(r"\\server\share\folder").as_deref(),
            Some(r"\\server\share\")
        );
        assert_eq!(root(r"\\server"), None);
    }

    #[test]
    fn the_system_drive_says_how_much_is_free() {
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let text = space_text(&format!("{system}\\"), Path::new("")).unwrap();
        assert!(text.starts_with('[') && text.ends_with(" free"), "{text}");
        assert_eq!(space_text(r"Q:\no such folder\", Path::new("")), None);
    }

    #[test]
    fn shares_are_remote_and_the_system_drive_is_not() {
        assert!(is_remote(Path::new(r"\\server\share\folder")));
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        assert!(!is_remote(Path::new(&format!("{system}\\Windows"))));
    }

    #[test]
    fn the_system_drive_is_listed_with_its_mnemonic() {
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let letter = system.chars().next().unwrap().to_ascii_uppercase();
        let drive = list()
            .into_iter()
            .find(|d| d.letter == letter)
            .expect("system drive");
        assert!(drive.menu_text().starts_with(&format!("&{letter}:\t")));
    }

    #[test]
    fn linked_phones_are_folders_with_a_storage() {
        let folder =
            ferrum_core::testing::temp_root().join(format!("ferrum-phones-{}", std::process::id()));
        for made in [r"b phone\storage\DCIM", r"a phone\storage", "other"] {
            std::fs::create_dir_all(folder.join(made)).unwrap();
        }
        let phone = |name: &str| (name.to_owned(), folder.join(name).join("storage"));
        assert_eq!(phones_in(&folder), [phone("a phone"), phone("b phone")]);
        assert!(phones_in(&folder.join("missing")).is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn ampersands_in_labels_are_escaped() {
        let drive = Drive {
            letter: 'D',
            kind: DRIVE_FIXED,
            label: Some("R&D".into()),
        };
        assert_eq!(drive.menu_text(), "&D:\tR&&D (Local disk)");
    }
}
