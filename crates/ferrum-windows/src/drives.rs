//! The drives offered by Alt+F1 / Alt+F2.

use std::path::Path;

use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows::core::HSTRING;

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

/// Whether `path` is on a share or a network drive. Does not ask the server.
pub fn is_remote(path: &Path) -> bool {
    match ferrum_core::location::drive_letter(path) {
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
    fn ampersands_in_labels_are_escaped() {
        let drive = Drive {
            letter: 'D',
            kind: DRIVE_FIXED,
            label: Some("R&D".into()),
        };
        assert_eq!(drive.menu_text(), "&D:\tR&&D (Local disk)");
    }
}
