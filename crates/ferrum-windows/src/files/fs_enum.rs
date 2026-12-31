//! Directory enumeration with `FindFirstFileExW`.
//!
//! `FindExInfoBasic` skips the short 8.3 name and `FIND_FIRST_EX_LARGE_FETCH`
//! uses a larger buffer. Each result already carries size, attributes and
//! timestamps, so listing never makes a per-file metadata call.
//!
//! Thread contract: runs on loader worker threads only. Owns its find handle
//! and closes it on every path out.

use std::ffi::{OsStr, OsString};
use std::io;
use std::ops::ControlFlow;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ferrum_core::archive::zip::crc32;
use ferrum_core::remote::device;
use ferrum_core::{Attributes, Entry, EntryKind, Enumerator};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND, FILETIME, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FIND_FIRST_EX_FLAGS, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

#[derive(Debug, Default, Clone, Copy)]
pub struct FindFileEnumerator;

/// Closes a find handle when dropped.
#[derive(Debug)]
pub struct FindHandle(pub HANDLE);

impl Drop for FindHandle {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful FindFirst call and is
        // closed exactly once, here.
        let _ = unsafe { FindClose(self.0) };
    }
}

impl Enumerator for FindFileEnumerator {
    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        if device::is_on(dir) {
            return device::enumerate(dir, sink);
        }
        let pattern = wide_path(&dir.join("*"));
        let mut data = WIN32_FIND_DATAW::default();
        // SAFETY: `pattern` is NUL-terminated and outlives the call; `data`
        // is a valid WIN32_FIND_DATAW out-parameter for FindExInfoBasic.
        let handle = unsafe {
            FindFirstFileExW(
                PCWSTR(pattern.as_ptr()),
                FindExInfoBasic,
                (&raw mut data).cast(),
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        let handle = match handle {
            Ok(handle) if handle != INVALID_HANDLE_VALUE => FindHandle(handle),
            // An empty drive root has no "." entry, so nothing matches.
            Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(()),
            Err(error) => return Err(to_io(&error)),
            Ok(_) => return Err(io::Error::last_os_error()),
        };

        loop {
            if let Some(entry) = to_entry(&data)
                && sink(entry).is_break()
            {
                return Ok(());
            }
            // SAFETY: `handle` is an open find handle; `data` is a valid
            // out-parameter.
            if let Err(error) = unsafe { FindNextFileW(handle.0, &mut data) } {
                return if error.code() == ERROR_NO_MORE_FILES.to_hresult() {
                    Ok(())
                } else {
                    Err(to_io(&error))
                };
            }
        }
    }

    /// Of files on devices, which only this program can read.
    fn checksum(&self, path: &Path, go_on: &dyn Fn() -> bool) -> io::Result<Option<u32>> {
        if !device::is_on(path) {
            return Ok(None);
        }
        let mut crc = 0;
        device::read(path, &mut |piece| {
            if !go_on() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Stopped."));
            }
            crc = crc32(crc, piece);
            Ok(())
        })?;
        Ok(Some(crc))
    }

    fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
        if device::is_on(dir) {
            return device::stat(&dir.join(name));
        }
        let path = wide_path(&dir.join(name));
        let mut data = WIN32_FIND_DATAW::default();
        // SAFETY: as in `enumerate`; the name holds no wildcards (Windows
        // file names cannot contain them), so this matches one entry.
        let handle = unsafe {
            FindFirstFileExW(
                PCWSTR(path.as_ptr()),
                FindExInfoBasic,
                (&raw mut data).cast(),
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_FLAGS(0),
            )
        };
        match handle {
            Ok(handle) if handle != INVALID_HANDLE_VALUE => {
                drop(FindHandle(handle));
                Ok(to_entry(&data))
            }
            Err(error)
                if error.code() == ERROR_FILE_NOT_FOUND.to_hresult()
                    || error.code() == ERROR_PATH_NOT_FOUND.to_hresult() =>
            {
                Ok(None)
            }
            Err(error) => Err(to_io(&error)),
            Ok(_) => Err(io::Error::last_os_error()),
        }
    }
}

/// A path as a NUL-terminated wide string. Paths at or beyond `MAX_PATH`
/// get the `\\?\` prefix so they work without the system long-path policy.
pub fn wide_path(path: &Path) -> Vec<u16> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let is_drive_path = wide.len() > 2 && wide[1] == u16::from(b':');
    let is_unc = wide.starts_with(&[u16::from(b'\\'), u16::from(b'\\')]);
    let already_prefixed = wide.starts_with(&[92, 92, 63, 92]); // \\?\
    if wide.len() >= 260 && !already_prefixed {
        let prefix: Vec<u16> = if is_unc {
            // \\server\share -> \\?\UNC\server\share
            wide.drain(..2);
            r"\\?\UNC\".encode_utf16().collect()
        } else if is_drive_path {
            r"\\?\".encode_utf16().collect()
        } else {
            Vec::new()
        };
        wide.splice(0..0, prefix);
    }
    wide.push(0);
    wide
}

/// In the tag of links: they stand for something of another name.
const NAME_SURROGATE: u32 = 0x2000_0000;

fn to_entry(data: &WIN32_FIND_DATAW) -> Option<Entry> {
    let length = data
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(data.cFileName.len());
    let name = &data.cFileName[..length];
    if name == [u16::from(b'.')] || name == [u16::from(b'.'), u16::from(b'.')] {
        return None;
    }
    let raw = data.dwFileAttributes;
    let has = |flag: u32| raw & flag != 0;
    let kind = if has(FILE_ATTRIBUTE_DIRECTORY.0) {
        EntryKind::Directory
    } else {
        EntryKind::File
    };
    let size = match kind {
        EntryKind::Directory => 0,
        EntryKind::File => (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow),
    };
    let attributes = Attributes {
        hidden: has(FILE_ATTRIBUTE_HIDDEN.0),
        system: has(FILE_ATTRIBUTE_SYSTEM.0),
        read_only: has(FILE_ATTRIBUTE_READONLY.0),
        // Then the first reserved field is the tag. Files and folders in the
        // cloud or on a linked phone have one, too, and are no links.
        reparse_point: has(FILE_ATTRIBUTE_REPARSE_POINT.0)
            && data.dwReserved0 & NAME_SURROGATE != 0,
        archive: has(FILE_ATTRIBUTE_ARCHIVE.0),
    };
    Some(Entry::new(
        OsString::from_wide(name),
        kind,
        size,
        filetime_to_system(data.ftLastWriteTime),
        attributes,
    ))
}

/// 100 ns intervals between 1601-01-01 and 1970-01-01.
const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;

pub fn filetime_to_system(time: FILETIME) -> Option<SystemTime> {
    let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    if ticks == 0 {
        return None;
    }
    let since_unix = ticks.checked_sub(UNIX_EPOCH_AS_FILETIME)?;
    UNIX_EPOCH.checked_add(Duration::from_nanos(since_unix.saturating_mul(100)))
}

pub fn system_to_filetime(time: SystemTime) -> Option<FILETIME> {
    let since_unix = time.duration_since(UNIX_EPOCH).ok()?;
    let ticks =
        UNIX_EPOCH_AS_FILETIME.checked_add(u64::try_from(since_unix.as_nanos() / 100).ok()?)?;
    Some(FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    })
}

pub fn to_io(error: &windows::core::Error) -> io::Error {
    let code = error.code().0 as u32;
    // HRESULT_FROM_WIN32: 0x8007xxxx carries a Win32 error code.
    if code & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((code & 0xFFFF) as i32)
    } else {
        io::Error::other(error.message())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_links_are_links() {
        let links = |attributes: u32, tag: u32| {
            let mut data = WIN32_FIND_DATAW {
                dwFileAttributes: attributes,
                dwReserved0: tag,
                ..Default::default()
            };
            data.cFileName[0] = u16::from(b'a');
            to_entry(&data).unwrap().attributes().reparse_point
        };
        assert!(links(0x410, 0xA000_0003), "a junction");
        assert!(links(0x420, 0xA000_000C), "a symbolic link");
        assert!(!links(0x411, 0x9000_601A), "a folder on a linked phone");
        assert!(!links(0x20, 0xA000_0003), "a tag that means nothing");
    }

    #[test]
    fn lists_a_directory_with_sizes_and_kinds() {
        let dir =
            ferrum_core::testing::temp_root().join(format!("ferrum-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("five.bin"), b"12345").unwrap();
        std::fs::write(dir.join("Ünïcödé.txt"), b"").unwrap();

        let mut seen = Vec::new();
        FindFileEnumerator
            .enumerate(&dir, &mut |e| {
                seen.push((
                    e.name().to_string_lossy().into_owned(),
                    e.is_dir(),
                    e.size(),
                ));
                ControlFlow::Continue(())
            })
            .unwrap();
        seen.sort();
        assert_eq!(
            seen,
            [
                ("five.bin".to_owned(), false, 5),
                ("sub".to_owned(), true, 0),
                ("Ünïcödé.txt".to_owned(), false, 0),
            ]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_directory_is_an_error() {
        let result = FindFileEnumerator
            .enumerate(Path::new(r"C:\does\not\exist\ferrum"), &mut |_| {
                ControlFlow::Continue(())
            });
        assert!(result.is_err());
    }

    #[test]
    fn long_paths_get_the_extended_prefix() {
        let long = format!(r"C:\{}", "a".repeat(300));
        let pattern = String::from_utf16_lossy(&wide_path(&Path::new(&long).join("*")));
        assert!(pattern.starts_with(r"\\?\C:\"));
        let unc = format!(r"\\server\share\{}", "b".repeat(300));
        let pattern = String::from_utf16_lossy(&wide_path(&Path::new(&unc).join("*")));
        assert!(pattern.starts_with(r"\\?\UNC\server\share\"));
    }

    #[test]
    fn filetime_round_trip() {
        let now = SystemTime::now();
        let back = filetime_to_system(system_to_filetime(now).unwrap()).unwrap();
        let drift = now.duration_since(back).unwrap_or_default();
        assert!(drift < Duration::from_micros(1));
    }
}
