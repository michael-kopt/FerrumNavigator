//! Copying, moving and linking for the job engine ([`ferrum_core::jobs::job`]).
//!
//! What a copy keeps: contents, modification and creation time, attributes,
//! alternate data streams, and links as links. Without being asked for more
//! ([`Keep`]), it takes from its new folder, as in Explorer: permissions,
//! compression; a sparse file becomes an ordinary one and hard links become
//! separate files. A file encrypted with EFS is refused where it could not
//! stay encrypted. Whatever the destination cannot hold is reported.
//!
//! Thread contract: runs on job threads only. Every handle is closed on all
//! paths out.

use std::ffi::{OsString, c_void};
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt, symlink_dir, symlink_file};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ferrum_core::jobs::job::{FileId, FileOps, Keep, Losses};
use ferrum_core::jobs::plan::{Stamp, Step};
use ferrum_core::remote::device::{self, Duplicate, Modes};
use ferrum_core::remote::through::{self, Through};
use ferrum_core::tuning;
use ferrum_core::{Entry, Enumerator};
use windows::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
    ERROR_MORE_DATA, ERROR_NOT_SUPPORTED, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    COPY_FILE_FAIL_IF_EXISTS, COPYPROGRESSROUTINE_PROGRESS, CopyFileExW, FILE_ATTRIBUTE_ARCHIVE,
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_SPARSE_FILE, FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_WRITE_ATTRIBUTES,
    FileStreamInfo, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, GetDiskFreeSpaceExW,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW, LPPROGRESS_ROUTINE_CALLBACK_REASON, MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, PROGRESS_CANCEL,
    PROGRESS_CONTINUE, SetFileAttributesW, WIN32_FIND_STREAM_DATA,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT};
use windows::Win32::System::SystemServices::FILE_NAMED_STREAMS;
use windows::core::PCWSTR;

use crate::files::fidelity;
use crate::files::fs_enum::{FindFileEnumerator, FindHandle, to_io, wide_path};

/// The mark of a downloaded file: worth a note, not worth keeping a moved
/// file's source for.
const DOWNLOAD_MARK: &str = ":Zone.Identifier:$DATA";
/// Named as lost data: whoever asks for them must not lose them in a move.
const PERMISSIONS: &str = "its permissions";
const UNKNOWN_STREAMS: &str = "its data streams, if it has any: they cannot be read";
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
/// FAT keeps none of the finer attributes; these are the ones worth copying.
const KEPT_ATTRIBUTES: u32 = FILE_ATTRIBUTE_READONLY.0
    | FILE_ATTRIBUTE_HIDDEN.0
    | FILE_ATTRIBUTE_SYSTEM.0
    | FILE_ATTRIBUTE_ARCHIVE.0
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED.0;

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsOps;

impl Enumerator for WindowsOps {
    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        FindFileEnumerator.enumerate(dir, sink)
    }

    fn stat(&self, dir: &Path, name: &std::ffi::OsStr) -> io::Result<Option<Entry>> {
        FindFileEnumerator.stat(dir, name)
    }
}

impl FileOps for WindowsOps {
    fn at_once(&self, steps: &[Step]) -> usize {
        let afar = |step: &Step| match step {
            Step::CopyFile { source, target, .. } => {
                device::is_server(source) || device::is_server(target)
            }
            _ => false,
        };
        match steps.iter().any(afar) {
            true => tuning::numbers().files_at_once as usize,
            false => 1,
        }
    }

    fn copy_file(
        &self,
        source: &Path,
        staged: &Path,
        durable: bool,
        keep: Keep,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<Losses> {
        if device::is_on(source) && device::is_on(staged) {
            return copy_between_devices(source, staged, keep, progress);
        }
        if device::is_on(source) {
            return copy_from_device(source, staged, durable, progress);
        }
        if device::is_on(staged) {
            return copy_to_device(source, staged, keep, progress);
        }
        let metadata = fs::symlink_metadata(source)?;
        let has = |flag: FILE_FLAGS_AND_ATTRIBUTES| metadata.file_attributes() & flag.0 != 0;
        let sparse = keep.storage && has(FILE_ATTRIBUTE_SPARSE_FILE);
        let compressed = keep.storage.then(|| has(FILE_ATTRIBUTE_COMPRESSED));
        let (from, to) = (wide_path(source), wide_path(staged));
        // An encrypted file must not be written out decrypted, so that is
        // left to the system, which then drops the holes.
        let by_ranges = sparse
            && !has(FILE_ATTRIBUTE_ENCRYPTED)
            && copy_with_holes(
                source,
                staged,
                compressed == Some(true),
                &metadata,
                progress,
            )?;
        if !by_ranges {
            let mut context = Context {
                progress,
                compressed,
            };
            // SAFETY: both paths are NUL-terminated and, like `context`,
            // outlive the call. `on_progress` only runs during it, on this
            // thread, and expects exactly this pointer.
            let copied = unsafe {
                CopyFileExW(
                    PCWSTR(from.as_ptr()),
                    PCWSTR(to.as_ptr()),
                    Some(on_progress),
                    Some((&raw mut context).cast_const().cast()),
                    None,
                    COPY_FILE_FAIL_IF_EXISTS,
                )
            };
            match copied {
                Ok(()) => {}
                // Some network drives cannot answer what the system asks.
                Err(error)
                    if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult()
                        && !has(FILE_ATTRIBUTE_ENCRYPTED) =>
                {
                    let _ = fs::remove_file(staged);
                    copy_plainly(source, staged, &metadata, context.progress)?;
                }
                Err(error) => return Err(to_io(&error)),
            }
        }
        let mut details = Vec::new();
        if let Some(on) = compressed {
            let copy = fs::symlink_metadata(staged)?.file_attributes();
            if sparse && copy & FILE_ATTRIBUTE_SPARSE_FILE.0 == 0 {
                details.push("sparse storage".to_owned());
            }
            if !compress(staged, on) {
                details.push("compression".to_owned());
            }
        }
        let mut times = FileTimes::new();
        if let Ok(created) = metadata.created() {
            times = times.set_created(created);
        }
        if let (true, Ok(modified)) = (keep.storage, metadata.modified()) {
            // Compressing may have touched it.
            times = times.set_modified(modified);
        }
        set_times(staged, times)?;
        if durable {
            flush(staged)?;
        }
        // The contents are safe: what cannot be told is no reason to fail.
        let mut losses = match streams(source) {
            Ok(wanted) if wanted.is_empty() => Losses::default(),
            Ok(wanted) => missing_streams(&wanted, &streams(staged).unwrap_or_default()),
            Err(_) => Losses {
                data: vec![UNKNOWN_STREAMS.to_owned()],
                ..Losses::default()
            },
        };
        losses.details.append(&mut details);
        // Last, because they may not allow any of the above.
        if keep.permissions && !fidelity::copy_permissions(source, staged) {
            losses.data.push(PERMISSIONS.to_owned());
        }
        Ok(losses)
    }

    fn flush(&self, path: &Path) -> io::Result<()> {
        if device::is_on(path) {
            return device::flush(path);
        }
        flush(path)
    }

    fn archived(&self, path: &Path) -> io::Result<Option<Stamp>> {
        if !device::is_on(path) {
            return Ok(None);
        }
        device::stamp(path).map(Some)
    }

    fn compare_archived(
        &self,
        source: &Path,
        copy: &Path,
        go_on: &dyn Fn() -> bool,
    ) -> io::Result<Option<bool>> {
        let (there, here) = match (device::is_on(source), device::is_on(copy)) {
            (true, true) => {
                return match device::is_same(source, copy, &mut |_| go_on()) {
                    Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                        through::same_contents(source, copy, go_on)
                    }
                    done => done,
                }
                .map(Some);
            }
            (true, _) => (source, copy),
            (_, true) => (copy, source),
            _ => return Ok(None),
        };
        let mut here = File::open(here)?;
        let mut ours = Vec::new();
        let mut same = true;
        let read = device::read(there, &mut |piece| {
            ours.clear();
            (&mut here)
                .take(piece.len() as u64)
                .read_to_end(&mut ours)?;
            same &= ours == piece;
            match same && go_on() {
                true => Ok(()),
                false => Err(io::Error::other("Stopped.")),
            }
        });
        if !same {
            return Ok(Some(false));
        }
        read?;
        Ok(Some(here.read(&mut [0])? == 0))
    }

    fn finish_unpacked(&self, archive: &Path, target: &Path, entry: &Entry) -> io::Result<Losses> {
        let mut losses = Losses::default();
        if !entry.is_dir() {
            // Windows warns before running what came from the internet. A
            // file from a downloaded archive did, too.
            let mark = OsString::from(DOWNLOAD_MARK);
            match copy_stream(&stream_path(archive, &mark), &stream_path(target, &mark)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound && marked(archive) => {
                    losses
                        .details
                        .push("the mark of a downloaded file".to_owned());
                }
                _ => {}
            }
        }
        if let Some(modified) = entry.modified() {
            set_times(target, FileTimes::new().set_modified(modified))?;
        }
        let given = entry.attributes();
        let attributes = [
            (given.read_only, FILE_ATTRIBUTE_READONLY),
            (given.hidden, FILE_ATTRIBUTE_HIDDEN),
            (given.system, FILE_ATTRIBUTE_SYSTEM),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .fold(0, |all, (_, flag)| all | flag.0);
        if attributes != 0 {
            set_attributes(target, attributes)?;
        }
        Ok(losses)
    }

    fn take_after(&self, old: &Path, new: &Path) -> io::Result<Losses> {
        let metadata = fs::symlink_metadata(old)?;
        let wanted = streams(old)?;
        for (name, _) in &wanted {
            // What fails here shows up as missing below.
            let _ = copy_stream(&stream_path(old, name), &stream_path(new, name));
        }
        let mut losses = missing_streams(&wanted, &streams(new)?);
        if !compress(
            new,
            metadata.file_attributes() & FILE_ATTRIBUTE_COMPRESSED.0 != 0,
        ) {
            losses.details.push("compression".to_owned());
        }
        let attributes = metadata.file_attributes() & KEPT_ATTRIBUTES;
        if attributes != 0 {
            set_attributes(new, attributes)?;
        }
        if let Ok(created) = metadata.created() {
            set_times(new, FileTimes::new().set_created(created))?;
        }
        if !fidelity::copy_permissions(old, new) {
            losses.data.push(PERMISSIONS.to_owned());
        }
        Ok(losses)
    }

    fn identity(&self, path: &Path) -> io::Result<(u32, Option<FileId>)> {
        if device::is_on(path) {
            return Ok((1, None));
        }
        fidelity::identity(path)
    }

    fn recycle(&self, path: &Path) -> io::Result<()> {
        crate::files::shell_ops::recycle(path)
    }

    fn case_sensitive(&self, dir: &Path) -> bool {
        fidelity::case_sensitive(dir)
    }

    fn hard_link(&self, existing: &Path, name: &Path) -> io::Result<()> {
        fs::hard_link(existing, name)
    }

    fn rename(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
        if device::is_on(source) || device::is_on(target) {
            return device::rename(source, target, replace);
        }
        let (from, to) = (wide_path(source), wide_path(target));
        let mut flags = MOVEFILE_WRITE_THROUGH;
        if replace {
            flags |= MOVEFILE_REPLACE_EXISTING;
        }
        // SAFETY: both paths are NUL-terminated and outlive the call.
        // Without MOVEFILE_COPY_ALLOWED this never copies.
        unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), flags) }.map_err(|e| {
            let error = to_io(&e);
            let protected = replace
                && error.kind() == io::ErrorKind::PermissionDenied
                && fs::symlink_metadata(target).is_ok_and(|m| m.permissions().readonly());
            if protected {
                io::Error::new(error.kind(), "The file to replace is read-only.")
            } else {
                error
            }
        })
    }

    fn copy_link(&self, source: &Path, target: &Path) -> io::Result<()> {
        let is_folder = is_folder(source)?;
        let data = reparse_data(source)?;
        if data.starts_with(&IO_REPARSE_TAG_SYMLINK.to_le_bytes()) {
            // Only this way may a user without special rights make one, and
            // then only in Windows' developer mode.
            let leads_to = fs::read_link(source)?;
            return if is_folder {
                symlink_dir(leads_to, target)
            } else {
                symlink_file(leads_to, target)
            };
        }
        if is_folder {
            fs::create_dir(target)?;
        } else {
            File::create_new(target)?;
        }
        let made = set_reparse_data(target, &data);
        if made.is_err() {
            // Still the empty item made above.
            let _ = if is_folder {
                fs::remove_dir(target)
            } else {
                fs::remove_file(target)
            };
        }
        made
    }

    fn finish_folder(
        &self,
        source: &Path,
        target: &Path,
        modified: Option<SystemTime>,
        keep: Keep,
    ) -> io::Result<Losses> {
        if device::is_on(source) && device::is_on(target) {
            if device::take_after(source, target, keep.permissions).is_err() {
                let entry = device::stat(source)?;
                let modified = entry.as_ref().and_then(Entry::modified);
                take_rights(entry.as_ref(), target);
                if let Some(modified) = modified {
                    // Not every server can date a folder.
                    let _ = device::set_modified(target, modified);
                }
            }
            return Ok(Losses::default());
        }
        if device::is_on(target) {
            let modified = modified.or_else(|| fs::metadata(source).ok()?.modified().ok());
            if let Some(modified) = modified {
                device::set_modified(target, modified)?;
            }
            return Ok(Losses::default());
        }
        if device::is_on(source) {
            if let Some(modified) = device::stamp(source)?.modified {
                set_times(target, FileTimes::new().set_modified(modified))?;
            }
            return Ok(Losses::default());
        }
        let metadata = fs::symlink_metadata(source)?;
        let wanted = streams(source)?;
        for (name, _) in &wanted {
            // What fails here shows up as missing below.
            let _ = copy_stream(&stream_path(source, name), &stream_path(target, name));
        }
        let mut losses = missing_streams(&wanted, &streams(target)?);
        if keep.storage {
            let on = metadata.file_attributes() & FILE_ATTRIBUTE_COMPRESSED.0 != 0;
            if !compress(target, on) {
                losses.details.push("compression".to_owned());
            }
        }
        let attributes = metadata.file_attributes() & KEPT_ATTRIBUTES;
        if attributes != 0 {
            set_attributes(target, attributes)?;
        }
        let mut times = FileTimes::new();
        if let Some(modified) = modified {
            times = times.set_modified(modified);
        }
        if let Ok(created) = metadata.created() {
            times = times.set_created(created);
        }
        set_times(target, times)?;
        if keep.permissions && !fidelity::copy_permissions(source, target) {
            losses.data.push(PERMISSIONS.to_owned());
        }
        Ok(losses)
    }

    fn set_protected(&self, path: &Path, on: bool) -> io::Result<bool> {
        if device::is_on(path) {
            return Ok(false);
        }
        let attributes = fs::symlink_metadata(path)?.file_attributes();
        let protected = attributes & FILE_ATTRIBUTE_READONLY.0 != 0;
        if protected != on {
            set_attributes(path, attributes ^ FILE_ATTRIBUTE_READONLY.0)?;
        }
        Ok(protected)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        if device::is_on(path) {
            return device::remove(path);
        }
        writable(path, || fs::remove_file(path))
    }

    fn remove_folder(&self, path: &Path) -> io::Result<()> {
        if device::is_on(path) {
            return device::remove_empty_folder(path);
        }
        writable(path, || fs::remove_dir(path))
    }

    fn remove_link(&self, path: &Path) -> io::Result<()> {
        // Neither call goes through the link.
        if is_folder(path)? {
            writable(path, || fs::remove_dir(path))
        } else {
            writable(path, || fs::remove_file(path))
        }
    }
}

/// A server copies by itself what stays on it, if it can. Else it goes through
/// here, piece by piece and without a file.
fn copy_between_devices(
    source: &Path,
    staged: &Path,
    keep: Keep,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<Losses> {
    let entry = device::stat(source)?.ok_or(io::ErrorKind::NotFound)?;
    let (size, modified) = (entry.size(), entry.modified());
    let how = Duplicate {
        size,
        modified,
        owner: keep.permissions,
    };
    match device::duplicate(source, staged, how, progress) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {}
        done => return done.map(|()| Losses::default()),
    }
    let mut from = Through::new(source, size, progress);
    device::write(staged, size, modified, &mut from)?;
    let mut losses = Losses::default();
    if !take_rights(Some(&entry), staged) {
        losses.details.push(PERMISSIONS.to_owned());
    }
    Ok(losses)
}

/// Gives a copy on a server the permissions of `entry` from another. The
/// special ones mean something only together with the owner.
fn take_rights(entry: Option<&Entry>, copy: &Path) -> bool {
    let Some(rights) = entry.and_then(Entry::rights) else {
        return true;
    };
    if !device::has_permissions(copy) {
        return true;
    }
    let on = rights.there & 0o777;
    let modes = Modes {
        on,
        off: 0o777 & !on,
        ..Modes::default()
    };
    device::permit(copy, modes, false, &mut |_| true).is_ok_and(|failed| failed.is_empty())
}

fn copy_from_device(
    source: &Path,
    staged: &Path,
    durable: bool,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<Losses> {
    let modified = device::stamp(source)?.modified;
    // Only on trying again after a lost connection there is a part already.
    let on_server = device::is_server(source);
    let mut to = File::options()
        .write(true)
        .create(on_server)
        .create_new(!on_server)
        .truncate(false)
        .open(staged)?;
    let mut done = to.seek(SeekFrom::End(0))?;
    device::read_from(source, done, &mut |piece| {
        to.write_all(piece)?;
        done += piece.len() as u64;
        match progress(done) {
            true => Ok(()),
            false => Err(io::Error::other("Stopped.")),
        }
    })?;
    if let Some(modified) = modified {
        to.set_modified(modified)?;
    }
    if durable {
        to.sync_all()?;
    }
    Ok(Losses::default())
}

/// Tells how far it is with each piece that is read.
struct Told<'a> {
    file: File,
    done: u64,
    progress: &'a mut dyn FnMut(u64) -> bool,
}

impl Read for Told<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !(self.progress)(self.done) {
            return Err(io::Error::other("Stopped."));
        }
        let got = self.file.read(buffer)?;
        self.done += got as u64;
        Ok(got)
    }
}

impl Seek for Told<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.done = self.file.seek(to)?;
        Ok(self.done)
    }
}

fn copy_to_device(
    source: &Path,
    target: &Path,
    keep: Keep,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<Losses> {
    // Nobody may write to it meanwhile, as with the system's own copy.
    let file = OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .open(source)?;
    let metadata = file.metadata()?;
    let mut from = Told {
        file,
        done: 0,
        progress,
    };
    device::write(target, metadata.len(), metadata.modified().ok(), &mut from)?;
    // No device keeps the mark of a downloaded file: that is no news.
    let mut data = match streams(source) {
        Ok(wanted) => missing_streams(&wanted, &[]).data,
        Err(_) => vec![UNKNOWN_STREAMS.to_owned()],
    };
    if keep.permissions {
        data.push(PERMISSIONS.to_owned());
    }
    Ok(Losses {
        data,
        ..Losses::default()
    })
}

/// Copies a sparse file with its streams, attributes and modification time.
/// Returns `false`, with nothing left behind, where files cannot be sparse.
fn copy_with_holes(
    source: &Path,
    staged: &Path,
    compressed: bool,
    metadata: &fs::Metadata,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<bool> {
    // Nobody may write to it meanwhile, as with the system's own copy.
    let from = OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .open(source)?;
    let to = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(staged)?;
    if fidelity::set_sparse(&to).is_err() {
        drop(to);
        fs::remove_file(staged)?;
        return Ok(false);
    }
    // Checked, and done if need be, when the copy is complete.
    let _ = fidelity::set_compression(HANDLE(to.as_raw_handle()), compressed);
    fidelity::copy_sparse(&from, &to, progress)?;
    drop(to);
    copy_the_rest(source, staged, metadata)?;
    Ok(true)
}

/// Copies a file with its streams, attributes and modification time by
/// reading and writing it, for drives that the system's own copy fails on.
fn copy_plainly(
    source: &Path,
    staged: &Path,
    metadata: &fs::Metadata,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<()> {
    // Nobody may write to it meanwhile, as with the system's own copy.
    let mut from = OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .open(source)?;
    let mut to = File::create_new(staged)?;
    let mut buffer = vec![0u8; 1 << 20];
    let mut done = 0;
    loop {
        if !progress(done) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let got = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(got) => got,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        to.write_all(&buffer[..got])?;
        done += got as u64;
    }
    drop(to);
    copy_the_rest(source, staged, metadata)
}

/// What a file has besides its contents.
fn copy_the_rest(source: &Path, staged: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    for (name, _) in streams(source).unwrap_or_default() {
        // What fails here is found missing afterwards.
        let _ = copy_stream(&stream_path(source, &name), &stream_path(staged, &name));
    }
    if let Ok(modified) = metadata.modified() {
        set_times(staged, FileTimes::new().set_modified(modified))?;
    }
    let attributes = metadata.file_attributes() & KEPT_ATTRIBUTES;
    if attributes != 0 {
        set_attributes(staged, attributes)?;
    }
    Ok(())
}

struct Context<'a> {
    progress: &'a mut dyn FnMut(u64) -> bool,
    /// Set at the first call, so that the data is compressed as it comes
    /// rather than all over again afterwards.
    compressed: Option<bool>,
}

/// # Safety
/// `data` must point to a [`Context`] nothing else uses during the call.
unsafe extern "system" fn on_progress(
    _total: i64,
    transferred: i64,
    _stream_size: i64,
    _stream_transferred: i64,
    _stream: u32,
    _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
    _source: HANDLE,
    target: HANDLE,
    data: *const c_void,
) -> COPYPROGRESSROUTINE_PROGRESS {
    // SAFETY: the caller passes the `Context` that `copy_file` made for this
    // call, and calls are never concurrent.
    let context = unsafe { &mut *data.cast_mut().cast::<Context>() };
    if let Some(on) = context.compressed.take() {
        // Checked, and done if need be, when the copy is complete.
        let _ = fidelity::set_compression(target, on);
    }
    if (context.progress)(u64::try_from(transferred).unwrap_or(0)) {
        PROGRESS_CONTINUE
    } else {
        PROGRESS_CANCEL
    }
}

/// Whether the file has the mark of a download.
fn marked(path: &Path) -> bool {
    streams(path).is_ok_and(|all| all.iter().any(|(name, _)| name == DOWNLOAD_MARK))
}

/// The bytes this user can still write below `folder`, which may not exist
/// yet. `None` when the system does not tell.
pub fn free_space(folder: &Path) -> Option<u64> {
    let there = folder.ancestors().find(|a| a.is_dir())?;
    let path = wide_path(&there.join(""));
    let mut free = 0;
    // SAFETY: the path is NUL-terminated; `free` is a live out-parameter.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&raw mut free), None, None) }.ok()?;
    Some(free)
}

/// Whether two existing folders are on one volume. When unsure it says no,
/// and a move then copies instead of renaming.
pub fn same_volume(a: &Path, b: &Path) -> bool {
    if device::is_on(a) || device::is_on(b) {
        // Only renaming within a folder is sure to work.
        let folded = |path: &Path| {
            let text = path.to_string_lossy().to_lowercase();
            text.trim_end_matches('\\').to_owned()
        };
        let same_server = device::is_server(a) && device::is_server(b) && device::same_place(a, b);
        // Without an answer renaming is tried, which fails on another disk.
        return folded(a) == folded(b) || same_server && device::on_one_disk(a, b).unwrap_or(true);
    }
    match (volume(a), volume(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// The volume's unique name, or the lowercase share for network folders.
fn volume(folder: &Path) -> Option<String> {
    // The real path, so that junctions and SUBST drives do not mislead.
    let path = wide_path(&fs::canonicalize(folder).ok()?);
    let mut root = vec![0u16; path.len() + 2];
    // SAFETY: `path` is NUL-terminated; `root` is passed with its length.
    unsafe { GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut root) }.ok()?;
    let mut name = [0u16; 64];
    // SAFETY: `root` was NUL-terminated by the call above; `name` is passed
    // with its length.
    let found = unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root.as_ptr()), &mut name) };
    let text = until_nul(if found.is_ok() { &name } else { &root });
    Some(text.to_string_lossy().to_lowercase())
}

fn until_nul(text: &[u16]) -> OsString {
    let length = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    OsString::from_wide(&text[..length])
}

fn is_folder(path: &Path) -> io::Result<bool> {
    let attributes = fs::symlink_metadata(path)?.file_attributes();
    Ok(attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0)
}

fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
    let wide = wide_path(path);
    // SAFETY: the path is NUL-terminated and outlives the call.
    unsafe { SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attributes)) }
        .map_err(|e| to_io(&e))
}

/// Makes a file or folder compressed or not. Returns whether it is so now.
fn compress(path: &Path, on: bool) -> bool {
    let is_so = || {
        fs::symlink_metadata(path)
            .is_ok_and(|m| (m.file_attributes() & FILE_ATTRIBUTE_COMPRESSED.0 != 0) == on)
    };
    is_so()
        || writable_while(path, || {
            let file = OpenOptions::new()
                .access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE).0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(path)?;
            fidelity::set_compression(HANDLE(file.as_raw_handle()), on)
        })
        .is_ok()
            && is_so()
}

/// Runs `action` with the read-only attribute off, and puts it back if the
/// action fails.
fn writable(path: &Path, action: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let attributes = fs::symlink_metadata(path)?.file_attributes();
    let protected = attributes & FILE_ATTRIBUTE_READONLY.0 != 0;
    if protected {
        set_attributes(path, attributes & !FILE_ATTRIBUTE_READONLY.0)?;
    }
    let result = action();
    if protected && result.is_err() {
        let _ = set_attributes(path, attributes);
    }
    result
}

fn set_times(path: &Path, times: FileTimes) -> io::Result<()> {
    OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?
        .set_times(times)
}

/// Waits until the file is on the disk.
fn flush(path: &Path) -> io::Result<()> {
    // Flushing needs write access.
    writable_while(path, || {
        OpenOptions::new().write(true).open(path)?.sync_all()
    })
}

/// Runs `action` with the read-only attribute off, and puts it back.
fn writable_while(path: &Path, action: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let attributes = fs::symlink_metadata(path)?.file_attributes();
    let protected = attributes & FILE_ATTRIBUTE_READONLY.0 != 0;
    if protected {
        set_attributes(path, attributes & !FILE_ATTRIBUTE_READONLY.0)?;
    }
    let result = action();
    if protected {
        set_attributes(path, attributes)?;
    }
    result
}

/// The named streams of a file or folder, as `:name:$DATA`, with sizes.
fn streams(path: &Path) -> io::Result<Vec<(OsString, i64)>> {
    let wide = wide_path(path);
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let mut found = Vec::new();
    // SAFETY: the path is NUL-terminated, and `data` is the structure that
    // FindStreamInfoStandard asks for.
    let first = unsafe {
        FindFirstStreamW(
            PCWSTR(wide.as_ptr()),
            FindStreamInfoStandard,
            (&raw mut data).cast(),
            None,
        )
    };
    let handle = match first {
        Ok(handle) => FindHandle(handle),
        Err(error) => {
            // No streams, or a file system without them.
            let none = [
                ERROR_HANDLE_EOF,
                ERROR_INVALID_PARAMETER,
                ERROR_INVALID_FUNCTION,
                ERROR_NOT_SUPPORTED,
            ];
            return if none.iter().any(|code| error.code() == code.to_hresult()) {
                Ok(found)
            } else {
                // Some network drives fail this call, but not the older one.
                streams_by_handle(path).map_err(|_| to_io(&error))
            };
        }
    };
    loop {
        let name = until_nul(&data.cStreamName);
        if name != "::$DATA" {
            found.push((name, data.StreamSize));
        }
        // SAFETY: the handle is open and `data` as above.
        match unsafe { FindNextStreamW(handle.0, (&raw mut data).cast()) } {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_HANDLE_EOF.to_hresult() => return Ok(found),
            Err(error) => return Err(to_io(&error)),
        }
    }
}

/// As [`streams`], asked in another way.
fn streams_by_handle(path: &Path) -> io::Result<Vec<(OsString, i64)>> {
    /// Offset of the next one, length of the name in bytes, two sizes.
    const HEADER: usize = 24;
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let handle = HANDLE(file.as_raw_handle());
    let mut flags = 0;
    // SAFETY: the handle is open; `flags` is a live out-parameter.
    let told = unsafe {
        GetVolumeInformationByHandleW(handle, None, None, None, Some(&raw mut flags), None)
    };
    if told.is_ok() && flags & FILE_NAMED_STREAMS == 0 {
        return Ok(Vec::new());
    }
    // In u64s, for the alignment the structure needs.
    let mut buffer = vec![0u64; 512];
    loop {
        // SAFETY: the handle is open and the buffer is passed with its size.
        let result = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileStreamInfo,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
            )
        };
        match result {
            Ok(()) => break,
            Err(error) if error.code() == ERROR_HANDLE_EOF.to_hresult() => return Ok(Vec::new()),
            Err(error)
                if buffer.len() < 1 << 17
                    && [ERROR_MORE_DATA, ERROR_INSUFFICIENT_BUFFER]
                        .iter()
                        .any(|code| error.code() == code.to_hresult()) =>
            {
                buffer = vec![0; buffer.len() * 4];
            }
            Err(error) => return Err(to_io(&error)),
        }
    }
    let bytes: Vec<u8> = buffer.iter().flat_map(|part| part.to_ne_bytes()).collect();
    let mut found = Vec::new();
    let mut at = 0;
    // What a server sends is not trusted to stay within the buffer.
    while let Some(header) = bytes.get(at..at + HEADER) {
        let number = |from: usize| {
            let part = [
                header[from],
                header[from + 1],
                header[from + 2],
                header[from + 3],
            ];
            u32::from_ne_bytes(part) as usize
        };
        let (next, length) = (number(0), number(4));
        let size = i64::from_ne_bytes(std::array::from_fn(|i| header[8 + i]));
        let Some(name) = bytes.get(at + HEADER..at + HEADER + length) else {
            break;
        };
        let name: Vec<u16> = name
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_ne_bytes([pair[0], pair[1]]))
            .collect();
        let name = OsString::from_wide(&name);
        if !name.is_empty() && name != "::$DATA" {
            found.push((name, size));
        }
        if next == 0 {
            break;
        }
        at += next;
    }
    Ok(found)
}

fn missing_streams(wanted: &[(OsString, i64)], present: &[(OsString, i64)]) -> Losses {
    let mut losses = Losses::default();
    for stream in wanted.iter().filter(|stream| !present.contains(stream)) {
        let name = stream.0.to_string_lossy();
        if name == DOWNLOAD_MARK {
            losses
                .details
                .push("the mark of a downloaded file".to_owned());
        } else {
            let name = name.trim_end_matches(":$DATA");
            losses.data.push(format!("the data stream {name}"));
        }
    }
    losses
}

fn stream_path(path: &Path, stream: &OsString) -> PathBuf {
    let mut full = path.as_os_str().to_owned();
    full.push(stream);
    full.into()
}

fn copy_stream(source: &Path, target: &Path) -> io::Result<()> {
    io::copy(&mut File::open(source)?, &mut File::create(target)?).map(drop)
}

fn open_link(path: &Path, write: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

/// The raw description of a link; its first four bytes are the tag.
fn reparse_data(path: &Path) -> io::Result<Vec<u8>> {
    let file = open_link(path, false)?;
    let mut data = vec![0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
    let mut length = 0;
    // SAFETY: the handle is open during the call; `data` is passed with its
    // length and `length` receives how much was written.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(data.as_mut_ptr().cast()),
            MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
            Some(&mut length),
            None,
        )
    }
    .map_err(|e| to_io(&e))?;
    data.truncate(length as usize);
    Ok(data)
}

fn set_reparse_data(path: &Path, data: &[u8]) -> io::Result<()> {
    let file = open_link(path, true)?;
    let mut length = 0;
    // SAFETY: the handle is open during the call and `data` is passed with
    // its length, which fits: it came from `reparse_data`.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            FSCTL_SET_REPARSE_POINT,
            Some(data.as_ptr().cast()),
            data.len() as u32,
            None,
            0,
            Some(&mut length),
            None,
        )
    }
    .map_err(|e| to_io(&e))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ferrum_core::jobs::job::{Answer, Job, JobError, Kept, Options, Report, Verify};
    use ferrum_core::jobs::plan::{Choice, Destination, Links, Operation, Planner, Request, Steps};
    use ferrum_core::testing::FolderDevice;
    use std::os::windows::fs::FileExt;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    #[test]
    fn copies_and_lists_streams_without_the_calls_some_drives_fail() {
        let t = Temp::new("plainly");
        t.write("src/a.txt", &"contents ".repeat(300_000));
        fs::write(t.at("src/a.txt:one"), "first").unwrap();
        fs::write(t.at("src/a.txt:two"), "second one").unwrap();
        for i in 0..90 {
            fs::write(t.at(&format!("src/a.txt:with a longer name {i}")), "x").unwrap();
        }
        t.write("src/b.txt", "");
        let (a, b) = (t.at("src/a.txt"), t.at("dst/a.txt"));
        let sorted = |mut all: Vec<(OsString, i64)>| {
            all.sort();
            all
        };
        let listed = sorted(streams_by_handle(&a).unwrap());
        assert_eq!(listed.len(), 92);
        assert_eq!(listed, sorted(streams(&a).unwrap()));
        assert_eq!(streams_by_handle(&t.at("src/b.txt")).unwrap(), []);
        assert_eq!(streams_by_handle(&t.at("src")).unwrap(), []);

        let metadata = fs::symlink_metadata(&a).unwrap();
        let mut seen = 0;
        copy_plainly(&a, &b, &metadata, &mut |bytes| {
            seen = bytes;
            true
        })
        .unwrap();
        assert_eq!(seen, metadata.len());
        assert_eq!(fs::read(&a).unwrap(), fs::read(&b).unwrap());
        assert_eq!(listed, sorted(streams(&b).unwrap()));
        let copy = fs::symlink_metadata(&b).unwrap();
        assert_eq!(copy.modified().unwrap(), metadata.modified().unwrap());
        let stopped = copy_plainly(&a, &t.at("dst/c.txt"), &metadata, &mut |bytes| bytes == 0);
        assert_eq!(stopped.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    /// A folder for one test, removed afterwards.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = ferrum_core::testing::temp_root()
                .join(format!("ferrum-copy-{name}-{}", std::process::id()));
            for sub in ["src", "dst"] {
                fs::create_dir_all(dir.join(sub)).unwrap();
            }
            Self(dir)
        }

        fn at(&self, path: &str) -> PathBuf {
            self.0.join(path.replace('/', "\\"))
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.at(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.at(path)).ok()
        }

        fn count(&self, path: &str) -> usize {
            fs::read_dir(self.at(path)).unwrap().count()
        }

        /// Plans and runs, skipping what fails. `renames` tells the planner
        /// that a move may rename; otherwise it copies, as between drives.
        fn run(&self, operation: Operation, names: &[&str], renames: bool) -> Report {
            self.run_keeping(operation, names, renames, Keep::default())
        }

        fn run_keeping(
            &self,
            operation: Operation,
            names: &[&str],
            renames: bool,
            keep: Keep,
        ) -> Report {
            let options = Options {
                verify: Verify::Contents,
                keep,
                ..Options::default()
            };
            self.run_answering(operation, names, renames, options, Answer::Skip)
        }

        fn run_answering(
            &self,
            operation: Operation,
            names: &[&str],
            renames: bool,
            options: Options,
            answer: Answer,
        ) -> Report {
            let names: Vec<_> = names.iter().map(OsString::from).collect();
            let (from, to) = (self.at("src"), self.at("dst"));
            run_job(operation, (&from, &names, &to), renames, options, answer)
        }
    }

    /// Copies or moves names from a folder to another, over what is there.
    pub(crate) fn run_job(
        operation: Operation,
        (folder, names, to): (&Path, &[OsString], &Path),
        renames: bool,
        options: Options,
        answer: Answer,
    ) -> Report {
        let mut plan = Planner {
            enumerator: &WindowsOps,
            same_volume: &|a, b| renames && same_volume(a, b),
            cancel: &AtomicBool::new(false),
        }
        .plan(&Request {
            operation,
            folder: folder.to_path_buf(),
            names: names.to_vec(),
            keep_paths: false,
            destination: Destination::Folder(to.to_path_buf()),
            links: Links::Keep,
            unpack: Default::default(),
            into: None,
            only: None,
            new_names: false,
        })
        .unwrap();
        assert!(plan.refused().is_empty(), "{:?}", plan.refused());
        plan.decide_all(Choice::Overwrite);
        run_steps(plan.steps(&WindowsOps).unwrap(), options, answer)
    }

    pub(crate) fn run_steps(steps: Steps, options: Options, answer: Answer) -> Report {
        let job = Job::start(steps, Arc::new(WindowsOps), options, None, Arc::new(|| {})).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(report) = job.report() {
                return report;
            }
            if job.question().is_some() {
                job.answer(answer);
            }
            assert!(Instant::now() < deadline, "job hangs");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            // Read-only files stop remove_dir_all; junctions are not followed.
            fn unprotect(dir: &Path) {
                for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                    let Ok(metadata) = entry.metadata() else {
                        continue;
                    };
                    if metadata.permissions().readonly() {
                        let _ = set_attributes(&entry.path(), 0x80);
                    }
                    if metadata.is_dir() {
                        unprotect(&entry.path());
                    }
                }
            }
            unprotect(&self.0);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn times(path: &Path) -> (SystemTime, SystemTime) {
        let metadata = fs::symlink_metadata(path).unwrap();
        (metadata.modified().unwrap(), metadata.created().unwrap())
    }

    fn attributes(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().file_attributes()
    }

    fn age(path: &Path, days: u64) {
        let day = Duration::from_secs(86_400);
        let modified = SystemTime::now() - day * days as u32;
        let times = FileTimes::new()
            .set_modified(modified)
            .set_created(modified - day);
        set_times(path, times).unwrap();
    }

    fn junction(link: &Path, to: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(to)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink: {made:?}");
    }

    const KEPT: u32 = 0x1 | 0x2; // read-only, hidden

    /// A tree with everything a copy has to keep.
    fn fixture(t: &Temp) {
        t.write("src/a/sub/f.txt", "contents");
        t.write("src/a/sub/f.txt:extra", "more");
        t.write("src/a/sub:note", "on a folder");
        age(&t.at("src/a/sub/f.txt"), 10);
        set_attributes(&t.at("src/a/sub/f.txt"), KEPT).unwrap();
        age(&t.at("src/a/sub"), 20);
        set_attributes(&t.at("src/a/sub"), 0x2).unwrap();
        age(&t.at("src/a"), 30);
    }

    #[test]
    fn copies_and_moves_keep_times_attributes_and_streams() {
        let cases = [
            ("copy", Operation::Copy, false),
            ("across", Operation::Move, false),
            ("rename", Operation::Move, true),
        ];
        for (name, operation, renames) in cases {
            let t = Temp::new(name);
            fixture(&t);
            let paths = ["a", "a/sub", "a/sub/f.txt"];
            let before = paths.map(|p| times(&t.at("src").join(p)));
            let report = t.run(operation, &["a"], renames);
            assert!(report.failed.is_empty(), "{name}: {report:?}");
            assert!(
                report.kept.is_empty() && report.lost.is_empty(),
                "{name}: {report:?}"
            );
            assert_eq!(report.done.renames, usize::from(renames) as _);
            assert_eq!(paths.map(|p| times(&t.at("dst").join(p))), before, "{name}");
            assert_eq!(attributes(&t.at("dst/a/sub/f.txt")) & KEPT, KEPT);
            assert_eq!(attributes(&t.at("dst/a/sub")) & KEPT, 0x2);
            assert_eq!(t.read("dst/a/sub/f.txt").as_deref(), Some("contents"));
            assert_eq!(t.read("dst/a/sub/f.txt:extra").as_deref(), Some("more"));
            assert_eq!(t.read("dst/a/sub:note").as_deref(), Some("on a folder"));
            assert_eq!(t.at("src/a").exists(), operation == Operation::Copy);
            assert_eq!(t.count("dst/a/sub"), 1, "no temporary files");
        }
    }

    #[test]
    fn links_are_remade_and_their_targets_left_alone() {
        let t = Temp::new("links");
        t.write("outside/precious.txt", "p");
        fs::create_dir(t.at("src/a")).unwrap();
        junction(&t.at("src/a/junction"), &t.at("outside"));
        // Needs developer mode or special rights.
        let symlinks = symlink_file("..\\..\\outside\\precious.txt", t.at("src/a/link")).is_ok();
        let report = t.run(Operation::Move, &["a"], false);
        assert!(
            report.failed.is_empty() && report.kept.is_empty(),
            "{report:?}"
        );
        assert!(!t.at("src/a").exists());
        assert_eq!(t.read("outside/precious.txt").as_deref(), Some("p"));
        let copy = t.at("dst/a/junction");
        assert!(
            fs::symlink_metadata(&copy)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(t.read("dst/a/junction/precious.txt").as_deref(), Some("p"));
        if symlinks {
            assert_eq!(
                fs::read_link(t.at("dst/a/link")).unwrap(),
                Path::new("..\\..\\outside\\precious.txt")
            );
        } else {
            eprintln!("symbolic links not tested: not allowed here");
        }
    }

    #[test]
    fn locked_and_read_only_files_stop_with_nothing_lost() {
        let t = Temp::new("locked");
        for name in ["held.txt", "over.txt", "ro.txt", "fine.txt"] {
            t.write(&format!("src/{name}"), "new");
        }
        t.write("dst/over.txt", "old");
        t.write("dst/ro.txt", "old");
        set_attributes(&t.at("dst/ro.txt"), 0x1).unwrap();
        let hold = |path: &str| {
            OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(t.at(path))
                .unwrap()
        };
        let held = (hold("src/held.txt"), hold("dst/over.txt"));
        let names = ["held.txt", "over.txt", "ro.txt", "fine.txt"];
        let report = t.run(Operation::Move, &names, false);
        drop(held);
        assert_eq!(report.failed.len(), 3, "{report:?}");
        let JobError::Io(_, message) = &report.failed[2].error else {
            panic!("{report:?}");
        };
        assert_eq!(message, "The file to replace is read-only.");
        for name in ["held.txt", "over.txt", "ro.txt"] {
            assert_eq!(t.read(&format!("src/{name}")).as_deref(), Some("new"));
        }
        assert_eq!(t.read("dst/over.txt").as_deref(), Some("old"));
        assert_eq!(t.read("dst/ro.txt").as_deref(), Some("old"));
        assert_eq!(t.read("dst/fine.txt").as_deref(), Some("new"));
        assert_eq!(t.count("dst"), 3, "no temporary files");
    }

    #[test]
    fn options_skip_locked_files_and_replace_read_only_ones() {
        let t = Temp::new("options");
        for name in ["held.txt", "ro.txt"] {
            t.write(&format!("src/{name}"), "new");
        }
        t.write("dst/ro.txt", "old");
        set_attributes(&t.at("dst/ro.txt"), 0x1).unwrap();
        let held = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(t.at("src/held.txt"))
            .unwrap();
        // The answer to any question would be to stop.
        let options = Options {
            skip_unreadable: true,
            replace_protected: true,
            ..Options::default()
        };
        let names = ["held.txt", "ro.txt"];
        let report = t.run_answering(Operation::Copy, &names, false, options, Answer::Stop);
        drop(held);
        assert!(!report.cancelled, "{report:?}");
        assert_eq!(report.failed.len(), 1, "{report:?}");
        assert_eq!(t.read("dst/ro.txt").as_deref(), Some("new"));
        assert_eq!(t.count("dst"), 1);
    }

    #[test]
    fn a_source_that_cannot_be_deleted_is_reported() {
        let t = Temp::new("undeletable");
        t.write("src/a.txt", "a");
        // Others may read it, but not delete it.
        let open = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(t.at("src/a.txt"))
            .unwrap();
        let report = t.run(Operation::Move, &["a.txt"], false);
        drop(open);
        assert!(
            matches!(report.kept[..], [(_, Kept::CannotRemove(_))]),
            "{report:?}"
        );
        assert_eq!(t.read("src/a.txt").as_deref(), Some("a"));
        assert_eq!(t.read("dst/a.txt").as_deref(), Some("a"));
    }

    #[test]
    fn a_stopped_copy_leaves_no_file_and_an_existing_one_is_not_touched() {
        let t = Temp::new("stop");
        t.write("src/a.txt", "a");
        let (from, to) = (t.at("src/a.txt"), t.at("dst/a.txt"));
        assert!(
            WindowsOps
                .copy_file(&from, &to, true, Keep::default(), &mut |_| false)
                .is_err()
        );
        assert!(!to.exists());
        t.write("dst/a.txt", "there");
        let error = WindowsOps
            .copy_file(&from, &to, true, Keep::default(), &mut |_| true)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        let error = WindowsOps.rename(&from, &to, false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(t.read("dst/a.txt").as_deref(), Some("there"));
    }

    const ALL: Keep = Keep {
        permissions: true,
        storage: true,
        hard_links: true,
    };

    fn tool(program: &str, args: &[&str], path: &Path) -> String {
        let run = std::process::Command::new(program)
            .args(if program == "icacls" { &[][..] } else { args })
            .arg(path)
            .args(if program == "icacls" { args } else { &[][..] })
            .output()
            .unwrap();
        assert!(run.status.success(), "{program}: {run:?}");
        String::from_utf8_lossy(&run.stdout).into_owned()
    }

    /// The entries of an item, as `icacls` shows them, without its path.
    fn entries(path: &Path) -> Vec<String> {
        let text = tool("icacls", &[], path).replace(path.to_str().unwrap(), "");
        let lines = text.lines().map(str::trim);
        lines
            .take_while(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn permissions_are_kept_only_on_request() {
        // The Guests group, which every Windows has.
        const GUESTS: &str = "*S-1-5-32-546";
        for operation in [Operation::Copy, Operation::Move] {
            for keep in [Keep::default(), ALL] {
                let t = Temp::new(&format!("acl-{operation:?}-{}", keep.permissions));
                for file in ["a/plain.txt", "a/own.txt", "a/alone.txt", "a/sub/in.txt"] {
                    t.write(&format!("src/{file}"), "x");
                }
                t.write("outside/other.txt", "x");
                junction(&t.at("src/a/junction"), &t.at("outside"));
                let grant = |right: &str| format!("{GUESTS}:{right}");
                tool("icacls", &["/grant", &grant("(R)")], &t.at("src/a/own.txt"));
                let alone = ["/inheritance:d", "/grant", &grant("(W)")];
                tool("icacls", &alone, &t.at("src/a/alone.txt"));
                tool(
                    "icacls",
                    &["/grant", &grant("(OI)(CI)(RX)")],
                    &t.at("src/a"),
                );
                let paths = [
                    "a",
                    "a/own.txt",
                    "a/alone.txt",
                    "a/plain.txt",
                    "a/sub/in.txt",
                ];
                let wanted = paths.map(|p| entries(&t.at("src").join(p)));
                let outside = entries(&t.at("outside/other.txt"));
                let plain = {
                    t.write("dst/new.txt", "x");
                    entries(&t.at("dst/new.txt"))
                };

                let report = t.run_keeping(operation, &["a"], false, keep);
                assert!(report.is_clean(), "{report:?}");
                let now = paths.map(|p| entries(&t.at("dst").join(p)));
                if keep.permissions {
                    assert_eq!(now, wanted);
                } else {
                    assert_eq!(now[1..], [&plain, &plain, &plain, &plain].map(Clone::clone));
                }
                assert_eq!(
                    entries(&t.at("outside/other.txt")),
                    outside,
                    "through a link"
                );
            }
        }
    }

    #[test]
    fn sparse_and_compressed_storage_is_kept_only_on_request() {
        const SPARSE: u32 = FILE_ATTRIBUTE_SPARSE_FILE.0;
        const COMPRESSED: u32 = FILE_ATTRIBUTE_COMPRESSED.0;
        for keep in [Keep::default(), ALL] {
            let t = Temp::new(&format!("storage-{}", keep.storage));
            fs::create_dir_all(t.at("src/a/packed")).unwrap();
            assert!(compress(&t.at("src/a/packed"), true));
            t.write("src/a/packed/text.txt", &"compress me ".repeat(50_000));
            t.write("src/a/holes.bin", "start");
            t.write("src/a/holes.bin:extra", "more");
            tool("fsutil", &["sparse", "setflag"], &t.at("src/a/holes.bin"));
            let holes = OpenOptions::new()
                .write(true)
                .open(t.at("src/a/holes.bin"))
                .unwrap();
            holes.set_len(64 << 20).unwrap();
            // More pieces than one query returns, and one at the very end.
            for piece in 1..100u64 {
                holes.seek_write(b"piece", piece * 512 * 1024).unwrap();
            }
            holes.seek_write(b"end", (64 << 20) - 3).unwrap();
            drop(holes);
            for path in ["src/a/packed/text.txt", "src/a/packed", "src/a/holes.bin"] {
                age(&t.at(path), 9);
            }
            set_attributes(&t.at("src/a/packed/text.txt"), 0x1).unwrap();
            let before = times(&t.at("src/a/packed/text.txt"));

            let report = t.run_keeping(Operation::Copy, &["a"], false, keep);
            assert!(report.is_clean(), "{report:?}");
            let has = |path: &str, flag| attributes(&t.at(path)) & flag != 0;
            assert_eq!(has("dst/a/packed", COMPRESSED), keep.storage);
            assert_eq!(has("dst/a/packed/text.txt", COMPRESSED), keep.storage);
            assert!(has("dst/a/packed/text.txt", 0x1), "read-only");
            assert_eq!(times(&t.at("dst/a/packed/text.txt")), before);
            assert_eq!(has("dst/a/holes.bin", SPARSE), keep.storage);
            if keep.storage {
                let ranges = tool(
                    "fsutil",
                    &["sparse", "queryrange"],
                    &t.at("dst/a/holes.bin"),
                );
                let real = tool(
                    "fsutil",
                    &["sparse", "queryrange"],
                    &t.at("src/a/holes.bin"),
                );
                assert_eq!(ranges, real);
            }
            assert_eq!(t.read("dst/a/holes.bin:extra").as_deref(), Some("more"));
            // And the other way round: ordinary files into a compressed folder.
            assert!(compress(&t.at("dst"), true));
            t.write("src/loose.txt", "x");
            t.run_keeping(Operation::Copy, &["loose.txt"], false, keep);
            assert_eq!(has("dst/loose.txt", COMPRESSED), !keep.storage);
        }
    }

    #[test]
    fn hard_links_are_kept_only_on_request() {
        for keep in [Keep::default(), ALL] {
            let t = Temp::new(&format!("hard-{}", keep.hard_links));
            t.write("src/a/one.txt", "1");
            t.write("src/b/single.txt", "s");
            fs::hard_link(t.at("src/a/one.txt"), t.at("src/b/two.txt")).unwrap();
            t.write("dst/b/two.txt", "to be replaced");
            let report = t.run_keeping(Operation::Move, &["a", "b"], false, keep);
            assert!(report.is_clean(), "{report:?}");
            let id = |path: &str| fidelity::identity(&t.at(path)).unwrap();
            let same = id("dst/a/one.txt") == id("dst/b/two.txt");
            assert_eq!(same, keep.hard_links);
            assert_eq!(id("dst/b/two.txt").0, if same { 2 } else { 1 });
            assert_eq!(t.read("dst/b/two.txt").as_deref(), Some("1"));
            assert!(!t.at("src/a").exists() && !t.at("src/b").exists());
        }
    }

    #[test]
    fn long_paths_work() {
        let t = Temp::new("long");
        let deep = format!("a/{0}/{0}/{0}", "d".repeat(90));
        t.write(&format!("src/{deep}/f.txt"), "deep");
        for operation in [Operation::Copy, Operation::Move] {
            let report = t.run(operation, &["a"], false);
            assert!(
                report.failed.is_empty() && report.lost.is_empty(),
                "{report:?}"
            );
            assert_eq!(
                t.read(&format!("dst/{deep}/f.txt")).as_deref(),
                Some("deep")
            );
        }
        assert!(!t.at("src/a").exists());
    }

    #[test]
    fn streams_that_did_not_arrive_are_named() {
        let stream = |name: &str| (OsString::from(name), 5);
        let wanted = [
            stream(":kept:$DATA"),
            stream(":gone:$DATA"),
            stream(DOWNLOAD_MARK),
        ];
        let losses = missing_streams(&wanted, &wanted[..1]);
        assert_eq!(losses.data, ["the data stream :gone"]);
        assert_eq!(losses.details, ["the mark of a downloaded file"]);
    }

    /// Runs a transfer; every failure ends it.
    fn transfer(
        operation: Operation,
        folder: &Path,
        names: &[&str],
        to: Destination,
        verify: Verify,
    ) -> std::result::Result<Report, String> {
        let mut plan = Planner {
            enumerator: &WindowsOps,
            same_volume: &same_volume,
            cancel: &AtomicBool::new(false),
        }
        .plan(&Request {
            operation,
            folder: folder.to_path_buf(),
            names: names.iter().map(OsString::from).collect(),
            keep_paths: false,
            destination: to,
            links: Links::Keep,
            unpack: Default::default(),
            into: None,
            only: None,
            new_names: false,
        })
        .map_err(|error| format!("{error:?}"))?;
        assert!(plan.refused().is_empty(), "{:?}", plan.refused());
        plan.decide_all(Choice::Overwrite);
        let steps = plan.steps(&WindowsOps).unwrap();
        let options = Options {
            verify,
            ..Options::default()
        };
        let job = Job::start(steps, Arc::new(WindowsOps), options, None, Arc::new(|| {})).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(report) = job.report() {
                return Ok(report);
            }
            if job.question().is_some() {
                job.answer(Answer::Skip);
            }
            assert!(Instant::now() < deadline, "the job hangs");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn files_go_to_a_device_and_come_back() {
        let t = Temp::new("to-device");
        let phone = FolderDevice::connect("copy-there");
        let storage = phone.root().join("Storage");
        fs::create_dir_all(t.at("src/a/b")).unwrap();
        fs::write(t.at("src/a/one.txt"), "first").unwrap();
        fs::write(t.at("src/a/b/two.txt"), "").unwrap();
        fs::write(t.at("src/a/one.txt:Zone.Identifier"), "[ZoneTransfer]").unwrap();
        for verify in [Verify::Contents, Verify::default()] {
            let to = Destination::Folder(storage.join("new"));
            let there = transfer(Operation::Copy, &t.at("src"), &["a"], to, verify).unwrap();
            assert!(there.is_clean(), "{}", there.details());
            assert_eq!(
                phone.files(),
                ["Storage/new/a/b/two.txt=", "Storage/new/a/one.txt=first"]
            );
            // The second time replaces what the first one put there.
            fs::write(t.at("src/a/one.txt"), "first").unwrap();
        }
        let to = Destination::Folder(t.at("dst"));
        let from = storage.join("new");
        let back = transfer(Operation::Move, &from, &["a"], to, Verify::Contents).unwrap();
        assert!(back.is_clean(), "{}", back.details());
        assert_eq!(fs::read(t.at("dst/a/one.txt")).unwrap(), b"first");
        assert!(t.at("dst/a/b/two.txt").is_file());
        assert!(phone.files().is_empty());
        assert!(
            !device::exists(&from.join("a")),
            "a move takes the folders, too"
        );
    }

    #[test]
    fn a_broken_copy_to_a_device_loses_nothing() {
        let t = Temp::new("broken-device");
        let phone = FolderDevice::connect("copy-broken");
        phone.put("Storage/a.txt", "old");
        fs::write(t.at("src/a.txt"), "a new one").unwrap();
        fs::write(t.at("src/b.txt"), "another one").unwrap();
        phone.break_after(Some(4));
        let to = Destination::Folder(phone.root().join("Storage"));
        let names = ["a.txt", "b.txt"];
        let go = || {
            transfer(
                Operation::Move,
                &t.at("src"),
                &names,
                to.clone(),
                Verify::Contents,
            )
        };
        let broken = go().unwrap();
        assert_eq!(broken.failed.len(), 2);
        assert!(broken.leftovers.is_empty(), "{:?}", broken.leftovers);
        assert_eq!(phone.files(), ["Storage/a.txt=old"]);
        assert!(t.at("src/a.txt").exists() && t.at("src/b.txt").exists());
        phone.break_after(None);
        assert!(go().unwrap().is_clean());
        assert_eq!(
            phone.files(),
            ["Storage/a.txt=a new one", "Storage/b.txt=another one"]
        );
        assert!(!t.at("src/a.txt").exists() && !t.at("src/b.txt").exists());
    }

    #[test]
    fn files_go_to_a_server_and_come_back() {
        let t = Temp::new("to-server");
        let server = FolderDevice::serve("server-there");
        let root = server.root();
        fs::create_dir_all(t.at("src/a/b")).unwrap();
        fs::write(t.at("src/a/one.txt"), "first").unwrap();
        fs::write(t.at("src/a/b/two.txt"), "").unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        set_times(&t.at("src/a/one.txt"), FileTimes::new().set_modified(old)).unwrap();
        // Also straight into its root, which no phone allows.
        for (verify, text) in [(Verify::Contents, "first"), (Verify::default(), "again")] {
            fs::write(t.at("src/a/one.txt"), text).unwrap();
            let to = Destination::Folder(root.clone());
            let there = transfer(Operation::Copy, &t.at("src"), &["a"], to, verify).unwrap();
            assert!(there.is_clean(), "{}", there.details());
            assert_eq!(
                server.files(),
                ["a/b/two.txt=", &format!("a/one.txt={text}")]
            );
        }
        let ours = fs::metadata(t.at("src/a/one.txt")).unwrap();
        let stamp = device::stamp(&root.join(r"a\one.txt")).unwrap();
        assert_eq!(stamp.modified, ours.modified().ok());
        let to = Destination::Folder(t.at("dst"));
        let back = transfer(Operation::Move, &root, &["a"], to, Verify::Contents).unwrap();
        assert!(back.is_clean(), "{}", back.details());
        assert_eq!(fs::read(t.at("dst/a/one.txt")).unwrap(), b"again");
        assert!(server.files().is_empty() && !device::exists(&root.join("a")));
        // From one place there to another. This server copies nothing itself.
        server.put("Storage/one.txt", "there");
        let there = root.join("Storage");
        for operation in [Operation::Copy, Operation::Move] {
            let to = Destination::Folder(root.join("x"));
            let done = transfer(operation, &there, &["one.txt"], to, Verify::Contents).unwrap();
            assert!(done.is_clean(), "{}", done.details());
            assert_eq!(device::stamp(&root.join(r"x\one.txt")).unwrap().size, 5);
        }
        assert_eq!(server.files(), ["x/one.txt=there"]);
    }

    #[test]
    fn a_lost_server_costs_nothing_and_trying_again_goes_on() {
        let t = Temp::new("lost-server");
        let server = FolderDevice::serve("server-lost");
        server.put("Storage/a.txt", "old");
        fs::write(t.at("src/a.txt"), "a longer new one").unwrap();
        let there = server.root().join("Storage");
        for (from, to) in [(t.at("src"), there.clone()), (there.clone(), t.at("dst"))] {
            let plan = |choice| {
                let mut plan = Planner {
                    enumerator: &WindowsOps,
                    same_volume: &same_volume,
                    cancel: &AtomicBool::new(false),
                }
                .plan(&Request {
                    operation: Operation::Move,
                    folder: from.clone(),
                    names: vec!["a.txt".into()],
                    keep_paths: false,
                    destination: Destination::Folder(to.clone()),
                    links: Links::Keep,
                    unpack: Default::default(),
                    into: None,
                    only: None,
                    new_names: false,
                })
                .unwrap();
                plan.decide_all(choice);
                plan.steps(&WindowsOps).unwrap()
            };
            let run = |answers: &[Answer]| {
                let steps = plan(Choice::Overwrite);
                let ops = Arc::new(WindowsOps);
                let job =
                    Job::start(steps, ops, Options::default(), None, Arc::new(|| {})).unwrap();
                let mut answers = answers.iter();
                let deadline = Instant::now() + Duration::from_secs(30);
                loop {
                    if let Some(report) = job.report() {
                        return report;
                    }
                    if job.question().is_some() {
                        job.answer(*answers.next().expect("another answer"));
                    }
                    assert!(Instant::now() < deadline, "the job hangs");
                    std::thread::sleep(Duration::from_millis(2));
                }
            };
            server.break_after(Some(6));
            let before = server.files();
            let given_up = run(&[Answer::Retry, Answer::Skip]);
            assert_eq!(given_up.failed.len(), 1);
            assert!(given_up.leftovers.is_empty(), "{:?}", given_up.leftovers);
            assert_eq!(server.files(), before);
            assert!(fs::read_dir(t.at("dst")).unwrap().next().is_none());
            // Each attempt adds the next six bytes.
            let done = run(&[Answer::Retry, Answer::Retry]);
            assert!(done.is_clean(), "{}", done.details());
            assert!(!device::exists(&from.join("a.txt")) || !device::is_on(&from));
        }
        assert_eq!(fs::read(t.at("dst/a.txt")).unwrap(), b"a longer new one");
        assert!(server.files().is_empty() && !t.at("src/a.txt").exists());
    }

    #[test]
    fn a_device_renames_within_a_folder_only() {
        let phone = FolderDevice::connect("copy-rename");
        phone.put("Storage/a.txt", "1");
        phone.put("Storage/b/c.txt", "2");
        let storage = phone.root().join("Storage");
        let rename = |name: &str, to: &str| {
            let to = Destination::As(storage.join(to));
            transfer(Operation::Move, &storage, &[name], to, Verify::default())
        };
        let recased = rename("a.txt", "A.txt").unwrap();
        assert!(recased.is_clean(), "{}", recased.details());
        assert!(rename("b", "d").unwrap().is_clean());
        assert_eq!(phone.files(), ["Storage/A.txt=1", "Storage/d/c.txt=2"]);
        assert!(rename("A.txt", r"d\A.txt").is_err());
        let to = Destination::Folder(storage.join("d"));
        assert!(transfer(Operation::Copy, &storage, &["A.txt"], to, Verify::default()).is_err());
        let to = Destination::Folder(phone.root());
        assert!(transfer(Operation::Copy, &storage, &["A.txt"], to, Verify::default()).is_err());
    }

    #[test]
    fn volumes_are_compared_by_where_folders_really_are() {
        let t = Temp::new("volume");
        assert!(same_volume(&t.at("src"), &t.at("dst")));
        junction(&t.at("alias"), &t.at("src"));
        assert!(same_volume(&t.at("alias"), &t.at("dst")));
        assert!(!same_volume(&t.at("src"), &t.at("missing")), "unsure is no");
    }

    #[test]
    fn unpacked_files_get_attributes_and_the_download_mark() {
        use ferrum_core::panel::entry::{Attributes, EntryKind};
        let t = Temp::new("unpacked");
        let (archive, file) = (t.at("src/a.zip"), t.at("dst/x.exe"));
        fs::write(&archive, "zip").unwrap();
        let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let entry = |kind| {
            let attributes = Attributes {
                read_only: true,
                hidden: true,
                ..Attributes::default()
            };
            Entry::new("x.exe".into(), kind, 1, Some(time), attributes)
        };
        let mark = OsString::from(":Zone.Identifier");
        for marked in [false, true] {
            if marked {
                fs::write(stream_path(&archive, &mark), "[ZoneTransfer]\r\nZoneId=3").unwrap();
            }
            fs::write(&file, "x").unwrap();
            let losses = WindowsOps
                .finish_unpacked(&archive, &file, &entry(EntryKind::File))
                .unwrap();
            assert_eq!(losses, Losses::default());
            let text = fs::read_to_string(stream_path(&file, &mark));
            assert_eq!(text.is_ok_and(|t| t.contains("ZoneId=3")), marked);
            let metadata = fs::metadata(&file).unwrap();
            assert_eq!(metadata.modified().unwrap(), time);
            let wanted = FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0;
            assert_eq!(metadata.file_attributes() & wanted, wanted);
            WindowsOps.remove_file(&file).unwrap();
        }
        let folder = t.at("dst/sub");
        fs::create_dir(&folder).unwrap();
        WindowsOps
            .finish_unpacked(&archive, &folder, &entry(EntryKind::Directory))
            .unwrap();
        assert_eq!(fs::metadata(&folder).unwrap().modified().unwrap(), time);
        set_attributes(&folder, 0).unwrap();
        assert!(free_space(&t.at("dst/not/there")).unwrap() > 0);
    }
}
