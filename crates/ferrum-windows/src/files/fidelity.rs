//! The parts of a file that a copy keeps only on request: permissions,
//! sparse and compressed storage, and hard links (see
//! [`ferrum_core::jobs::job::Keep`]).
//!
//! Permissions are the access list only, without owner and auditing, which
//! need administrator rights. Entries that an item has from its folder are
//! left to the new folder, unless the item was cut off from inheriting.
//!
//! Thread contract: job threads only. Every handle and system allocation is
//! released on all paths out.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use ferrum_core::jobs::job::FileId;
use windows::Win32::Foundation::{ERROR_MORE_DATA, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACE_HEADER, ACL, ACL_REVISION_DS, AddAce, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, INHERITED_ACE, InitializeAcl,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows::Win32::Storage::FileSystem::{
    COMPRESSION_FORMAT_DEFAULT, COMPRESSION_FORMAT_NONE, FILE_CASE_SENSITIVE_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FILE_STANDARD_INFO, FileCaseSensitiveInfo, FileIdInfo, FileStandardInfo,
    GetFileInformationByHandleEx,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FILE_ALLOCATED_RANGE_BUFFER, FSCTL_QUERY_ALLOCATED_RANGES, FSCTL_SET_COMPRESSION,
    FSCTL_SET_SPARSE,
};
use windows::core::PCWSTR;

use crate::files::fs_enum::{to_io, wide_path};

/// An item's own permissions.
#[derive(Debug, Default, PartialEq, Eq)]
struct Permissions {
    /// Takes nothing from its folder.
    protected: bool,
    /// Access control entries, in order.
    entries: Vec<Vec<u8>>,
}

/// Frees what the system allocated for a security descriptor.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by GetNamedSecurityInfoW, which asks for this.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

fn read_permissions(path: &Path) -> io::Result<Permissions> {
    let wide = wide_path(path);
    let mut list: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the path is NUL-terminated; the out pointers are live.
    unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut list),
            None,
            &mut descriptor,
        )
    }
    .ok()
    .map_err(|e| to_io(&e))?;
    let descriptor = Descriptor(descriptor);
    let mut permissions = Permissions::default();
    if list.is_null() {
        // A file system without permissions, or an item open to everyone.
        return Ok(permissions);
    }
    let (mut control, mut revision) = (0, 0);
    // SAFETY: the descriptor is valid until it is dropped.
    unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) }
        .map_err(|e| to_io(&e))?;
    permissions.protected = control & SE_DACL_PROTECTED.0 != 0;
    // SAFETY: `list` points into the live descriptor.
    let count = unsafe { (*list).AceCount };
    for index in 0..u32::from(count) {
        let mut entry: *mut c_void = std::ptr::null_mut();
        // SAFETY: the index is within the list.
        unsafe { GetAce(list, index, &mut entry) }.map_err(|e| to_io(&e))?;
        // SAFETY: every entry begins with its header, which holds the size
        // of the whole entry.
        let mut bytes = unsafe {
            let size = (*entry.cast::<ACE_HEADER>()).AceSize;
            std::slice::from_raw_parts(entry.cast::<u8>(), usize::from(size)).to_vec()
        };
        // The second byte of the header is the flags.
        let inherited = INHERITED_ACE.0 as u8;
        if bytes[1] & inherited == 0 {
            permissions.entries.push(bytes);
        } else if permissions.protected {
            bytes[1] &= !inherited;
            permissions.entries.push(bytes);
        }
    }
    Ok(permissions)
}

fn write_permissions(path: &Path, permissions: &Permissions) -> io::Result<()> {
    let size = size_of::<ACL>() + permissions.entries.iter().map(Vec::len).sum::<usize>();
    // In u32s, for the alignment the list needs.
    let mut buffer = vec![0u32; size.div_ceil(4)];
    let list: *mut ACL = buffer.as_mut_ptr().cast();
    // SAFETY: the buffer is as large as stated and large enough for the
    // header and all entries, which were copied whole from a valid list.
    unsafe {
        InitializeAcl(list, (buffer.len() * 4) as u32, ACL_REVISION_DS).map_err(|e| to_io(&e))?;
        for entry in &permissions.entries {
            AddAce(
                list,
                ACL_REVISION_DS,
                u32::MAX,
                entry.as_ptr().cast(),
                entry.len() as u32,
            )
            .map_err(|e| to_io(&e))?;
        }
    }
    let inherit = if permissions.protected {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    };
    let wide = wide_path(path);
    // SAFETY: the path is NUL-terminated and the list valid; both outlive
    // the call.
    unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | inherit,
            None,
            None,
            Some(list),
            None,
        )
    }
    .ok()
    .map_err(|e| to_io(&e))
}

/// Gives `target` the own permissions of `source`. Returns whether it has
/// them now; a drive without permissions may accept them and keep nothing.
pub fn copy_permissions(source: &Path, target: &Path) -> bool {
    let Ok(wanted) = read_permissions(source) else {
        return false;
    };
    if wanted == Permissions::default() {
        return true;
    }
    // Read back as far as the new permissions allow it.
    write_permissions(target, &wanted).is_ok()
        && read_permissions(target).is_ok_and(|now| now == wanted)
}

/// Turns NTFS compression of an open file or folder on or off.
pub fn set_compression(handle: HANDLE, on: bool) -> io::Result<()> {
    let format = if on {
        COMPRESSION_FORMAT_DEFAULT
    } else {
        COMPRESSION_FORMAT_NONE
    }
    .0;
    let mut returned = 0;
    // SAFETY: the caller's handle is open; `format` is the two bytes that
    // the request takes.
    unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_COMPRESSION,
            Some((&raw const format).cast()),
            size_of_val(&format) as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .map_err(|e| to_io(&e))
}

/// Whether `a` and `A` are two names in folder `dir`, as in folders made by
/// Linux programs. `false` where the drive does not know.
pub fn case_sensitive(dir: &Path) -> bool {
    let Ok(file) = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(dir)
    else {
        return false;
    };
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    // SAFETY: the handle is open, and the structure is the one its class
    // asks for, passed with its size.
    let asked = unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileCaseSensitiveInfo,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
        )
    };
    asked.is_ok() && info.Flags & 1 != 0
}

/// How many names the file has, and its identity if the system tells.
pub fn identity(path: &Path) -> io::Result<(u32, Option<FileId>)> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let handle = HANDLE(file.as_raw_handle());
    let mut standard = FILE_STANDARD_INFO::default();
    let mut id = FILE_ID_INFO::default();
    // SAFETY: the handle is open, and each structure is the one its class
    // asks for, passed with its size.
    unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileStandardInfo,
            (&raw mut standard).cast(),
            size_of_val(&standard) as u32,
        )
        .map_err(|e| to_io(&e))?;
        let known = GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut id).cast(),
            size_of_val(&id) as u32,
        );
        Ok((
            standard.NumberOfLinks,
            known
                .is_ok()
                .then_some((id.VolumeSerialNumber, id.FileId.Identifier)),
        ))
    }
}

/// Tells a folder from others: its real path, and the volume, since another
/// disk may get the same drive letter.
pub fn place(folder: &Path) -> String {
    let real = folder.canonicalize();
    let path = real.as_deref().unwrap_or(folder).display().to_string();
    let volume = identity(folder).ok().and_then(|(_, id)| id);
    let volume = volume.map_or(0, |(volume, _)| volume);
    format!("{volume:x} {}", path.to_lowercase())
}

/// Makes an open, empty file sparse.
pub fn set_sparse(file: &File) -> io::Result<()> {
    let mut returned = 0;
    // SAFETY: the handle is open; the request takes no data.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            FSCTL_SET_SPARSE,
            None,
            0,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .map_err(|e| to_io(&e))
}

/// The first parts of a sparse file from `start` on that hold data, as
/// offset and length. Empty when only holes follow.
fn used_ranges(file: &File, start: i64, end: i64) -> io::Result<Vec<(i64, i64)>> {
    let query = FILE_ALLOCATED_RANGE_BUFFER {
        FileOffset: start,
        Length: end - start,
    };
    let mut ranges = [FILE_ALLOCATED_RANGE_BUFFER::default(); 64];
    let mut returned = 0;
    // SAFETY: the handle is open; query and answer are the structures of
    // this request, passed with their sizes.
    let result = unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            FSCTL_QUERY_ALLOCATED_RANGES,
            Some((&raw const query).cast()),
            size_of_val(&query) as u32,
            Some(ranges.as_mut_ptr().cast()),
            size_of_val(&ranges) as u32,
            Some(&mut returned),
            None,
        )
    };
    match result {
        Ok(()) => {}
        // There are more; the caller asks again from where these end.
        Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => {}
        Err(e) => return Err(to_io(&e)),
    }
    let count = returned as usize / size_of::<FILE_ALLOCATED_RANGE_BUFFER>();
    Ok(ranges[..count]
        .iter()
        .map(|r| (r.FileOffset, r.Length))
        .collect())
}

/// Copies the data of a sparse file into the empty sparse file `to`,
/// leaving the holes. `progress` returns `false` to stop.
pub fn copy_sparse(
    from: &File,
    to: &File,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<()> {
    let length = from.metadata()?.len();
    to.set_len(length)?;
    let end = i64::try_from(length).map_err(io::Error::other)?;
    let mut buffer = vec![0u8; 1 << 20];
    let mut start = 0;
    while start < end {
        let ranges = used_ranges(from, start, end)?;
        let Some(&(offset, size)) = ranges.last() else {
            break;
        };
        for (offset, size) in ranges {
            let mut at = offset.cast_unsigned();
            let stop = (offset + size).cast_unsigned().min(length);
            while at < stop {
                if !progress(at) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let wanted = buffer.len().min((stop - at) as usize);
                let got = from.seek_read(&mut buffer[..wanted], at)?;
                if got == 0 {
                    // Cut short meanwhile: the job sees that it changed.
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                let mut written = 0;
                while written < got {
                    written += to.seek_write(&buffer[written..got], at + written as u64)?;
                }
                at += got as u64;
            }
        }
        start = offset + size;
    }
    if progress(length) {
        Ok(())
    } else {
        Err(io::ErrorKind::Interrupted.into())
    }
}
