//! Directory change notifications with `ReadDirectoryChangesW`.
//!
//! Each watch owns one thread that waits on an overlapped read and a stop
//! event. The core coalesces the reported names; this module only reports
//! them, or asks for a re-listing when the buffer overflowed or the watch
//! failed (for example because the directory was deleted).
//!
//! Thread contract: `watch` runs on a loader worker (opening the directory
//! can block on a slow share). The watch thread owns the directory handle and
//! I/O event; the stop event is shared with the guard and closed by whichever
//! side drops it last.
//!
//! Known limit: an open watch handle can stop the watched folder's parent
//! from being renamed while it is shown, as with Explorer.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use ferrum_core::{DirChange, WatchGuard, Watcher};
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::Foundation::{CloseHandle, ERROR_NOTIFY_ENUM_DIR, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

use crate::files::fs_enum::{to_io, wide_path};

/// 64 KiB: the largest buffer network redirectors accept. `u32` elements keep
/// it DWORD-aligned as `FILE_NOTIFY_INFORMATION` requires.
const BUFFER_WORDS: usize = 16 * 1024;

const FILTER: FILE_NOTIFY_CHANGE = FILE_NOTIFY_CHANGE(
    FILE_NOTIFY_CHANGE_FILE_NAME.0
        | FILE_NOTIFY_CHANGE_DIR_NAME.0
        | FILE_NOTIFY_CHANGE_ATTRIBUTES.0
        | FILE_NOTIFY_CHANGE_SIZE.0
        | FILE_NOTIFY_CHANGE_LAST_WRITE.0,
);

/// A kernel handle closed on drop.
struct OwnedHandle(HANDLE);

// SAFETY: kernel object handles may be used and closed from any thread.
unsafe impl Send for OwnedHandle {}
// SAFETY: as above; the only shared operation is SetEvent, which is thread-safe.
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this module and is closed once, here.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: creates an unnamed manual-reset event, initially not signalled.
    unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map(OwnedHandle)
        .map_err(|e| to_io(&e))
}

/// Signals the watch thread to stop when dropped.
struct Guard(Arc<OwnedHandle>);

impl WatchGuard for Guard {}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: the event stays open while this Arc holds it.
        let _ = unsafe { SetEvent(self.0.0) };
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DirectoryWatcher;

impl Watcher for DirectoryWatcher {
    fn watch(
        &self,
        dir: &Path,
        notify: Box<dyn Fn(DirChange) + Send + Sync>,
    ) -> io::Result<Box<dyn WatchGuard>> {
        let path = wide_path(dir);
        // SAFETY: `path` is NUL-terminated; FILE_FLAG_BACKUP_SEMANTICS is
        // required to open a directory. Sharing everything lets others
        // rename and delete inside it.
        let directory = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .map(OwnedHandle)
        .map_err(|e| to_io(&e))?;
        let mut read = Read {
            directory,
            io_done: event()?,
            buffer: vec![0u32; BUFFER_WORDS],
            overlapped: Box::default(),
            active: false,
        };
        // The system records changes only once the first read is issued, so
        // issue it before returning: the caller lists the directory next and
        // must not miss a change made in between.
        read.start().map_err(|e| to_io(&e))?;
        let stop = Arc::new(event()?);

        let thread_stop = stop.clone();
        thread::Builder::new()
            .name("watch".into())
            .spawn(move || run(read, &thread_stop, &*notify))?;
        Ok(Box::new(Guard(stop)))
    }
}

/// One directory handle with its overlapped read. The buffer and the
/// `OVERLAPPED` live on the heap, so moving this value to the watch thread
/// does not move what the kernel writes to.
struct Read {
    directory: OwnedHandle,
    io_done: OwnedHandle,
    buffer: Vec<u32>,
    overlapped: Box<OVERLAPPED>,
    /// A read is pending.
    active: bool,
}

// SAFETY: the raw handles and pointers inside are used by one thread at a
// time: the creating thread until the hand-off, then the watch thread.
unsafe impl Send for Read {}

impl Read {
    fn start(&mut self) -> windows::core::Result<()> {
        *self.overlapped = OVERLAPPED {
            hEvent: self.io_done.0,
            ..Default::default()
        };
        // SAFETY: the buffer and `OVERLAPPED` stay in place until the request
        // completes, or until `drop` cancels it and waits.
        unsafe {
            ReadDirectoryChangesW(
                self.directory.0,
                self.buffer.as_mut_ptr().cast(),
                size_of_val(self.buffer.as_slice()) as u32,
                false,
                FILTER,
                None,
                Some(&mut *self.overlapped),
                None,
            )
        }?;
        self.active = true;
        Ok(())
    }

    /// The completed read's byte count.
    fn finish(&mut self) -> windows::core::Result<u32> {
        self.active = false;
        let mut bytes = 0;
        // SAFETY: the request has completed; this only reads its result.
        unsafe { GetOverlappedResult(self.directory.0, &*self.overlapped, &mut bytes, false) }?;
        Ok(bytes)
    }
}

impl Drop for Read {
    fn drop(&mut self) {
        if self.active {
            let mut ignored = 0;
            // SAFETY: cancels our own pending request, then waits until the
            // kernel no longer uses the buffer, before it is freed.
            unsafe {
                let _ = CancelIoEx(self.directory.0, Some(&*self.overlapped));
                let _ =
                    GetOverlappedResult(self.directory.0, &*self.overlapped, &mut ignored, true);
            }
        }
    }
}

/// Reports completed reads until stopped. A read is already pending.
fn run(mut read: Read, stop: &OwnedHandle, notify: &dyn Fn(DirChange)) {
    loop {
        // SAFETY: both handles are open for the life of this function.
        let woke = unsafe { WaitForMultipleObjects(&[read.io_done.0, stop.0], false, INFINITE) };
        if woke != WAIT_OBJECT_0 {
            // Stopped, or the wait failed: dropping `read` cancels the read.
            return;
        }
        match read.finish() {
            // Zero bytes: the buffer overflowed and changes were dropped.
            Ok(0) => notify(DirChange::Rescan),
            Ok(bytes) => notify(DirChange::Names(parse(&read.buffer, bytes as usize))),
            Err(error) if error.code() == ERROR_NOTIFY_ENUM_DIR.to_hresult() => {
                notify(DirChange::Rescan);
            }
            // The directory was deleted or became unreachable.
            Err(_) => {
                notify(DirChange::Rescan);
                return;
            }
        }
        if read.start().is_err() {
            notify(DirChange::Rescan);
            return;
        }
    }
}

/// Reads the chain of `FILE_NOTIFY_INFORMATION` records in `buffer`.
fn parse(buffer: &[u32], len: usize) -> Vec<OsString> {
    let len = len.min(size_of_val(buffer));
    let header = std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
    let base = buffer.as_ptr().cast::<u8>();
    let mut names = Vec::new();
    let mut offset = 0;
    while offset + header <= len {
        // SAFETY: the record header lies within the filled part of the
        // buffer; records are DWORD-aligned because offsets are multiples of
        // four from an aligned base.
        let record = unsafe { &*base.add(offset).cast::<FILE_NOTIFY_INFORMATION>() };
        let name_units = record.FileNameLength as usize / 2;
        if offset + header + name_units * 2 > len {
            break;
        }
        // SAFETY: the name lies within the filled part of the buffer.
        let name = unsafe {
            std::slice::from_raw_parts(base.add(offset + header).cast::<u16>(), name_units)
        };
        names.push(OsString::from_wide(name));
        if record.NextEntryOffset == 0 {
            break;
        }
        offset += record.NextEntryOffset as usize;
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn reports_created_renamed_and_deleted_names() {
        let dir =
            ferrum_core::testing::temp_root().join(format!("ferrum-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (tx, rx) = channel();
        let tx = std::sync::Mutex::new(tx);
        let guard = DirectoryWatcher
            .watch(
                &dir,
                Box::new(move |change| {
                    let _ = tx.lock().unwrap().send(change);
                }),
            )
            .unwrap();

        std::fs::write(dir.join("one.txt"), b"1").unwrap();
        std::fs::rename(dir.join("one.txt"), dir.join("two.txt")).unwrap();
        std::fs::remove_file(dir.join("two.txt")).unwrap();

        let mut seen = std::collections::HashSet::new();
        while !(seen.contains("one.txt") && seen.contains("two.txt")) {
            match rx
                .recv_timeout(Duration::from_secs(5))
                .expect("notification")
            {
                DirChange::Names(names) => {
                    seen.extend(names.into_iter().map(|n| n.to_string_lossy().into_owned()));
                }
                DirChange::Rescan => panic!("unexpected overflow"),
            }
        }
        drop(guard);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_a_record_chain() {
        // Two records: "ab" then "c".
        let mut buffer = vec![0u32; 16];
        let byte_len = size_of_val(buffer.as_slice());
        // SAFETY: views the same initialised allocation as bytes; `buffer` is
        // not used through another reference while `bytes` lives.
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<u8>(), byte_len) };
        let write = |bytes: &mut [u8], at: usize, next: u32, name: &str| {
            let units: Vec<u16> = name.encode_utf16().collect();
            bytes[at..at + 4].copy_from_slice(&next.to_le_bytes());
            bytes[at + 4..at + 8].copy_from_slice(&1u32.to_le_bytes());
            bytes[at + 8..at + 12].copy_from_slice(&((units.len() * 2) as u32).to_le_bytes());
            for (i, unit) in units.iter().enumerate() {
                bytes[at + 12 + i * 2..at + 14 + i * 2].copy_from_slice(&unit.to_le_bytes());
            }
        };
        write(bytes, 0, 16, "ab");
        write(bytes, 16, 0, "c");
        let names = parse(&buffer, 30);
        assert_eq!(names, [OsString::from("ab"), OsString::from("c")]);
    }
}
