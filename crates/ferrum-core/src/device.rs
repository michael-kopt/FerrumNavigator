//! Phones, tablets and cameras that are connected without being drives.
//!
//! Their files have addresses such as `\\device:\Pixel 7\Internal storage\DCIM`.
//! To [`Path`] the device is a network share, with all that follows from it:
//! a root, parents, relative input. No server can have this name.
//!
//! What talks to the devices comes from the platform, see [`register`]. The
//! system's own file functions find nothing at such an address, so everything
//! that may meet one asks [`is_on`] first.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::SystemTime;

use crate::entry::{Attributes, Entry, EntryKind};
use crate::plan::Stamp;

const START: &str = r"\\device:\";

/// Gets a file piece by piece; an error ends it.
pub type Sink<'a> = dyn FnMut(&[u8]) -> io::Result<()> + 'a;

/// What the platform can do with devices. The paths are on a device, and never
/// the device itself except where that is said. Nothing here replaces a file.
pub trait Devices: Send + Sync + 'static {
    /// The names of those that are connected, as they are in addresses.
    fn names(&self) -> Vec<String>;

    /// Reads a folder, or the storages of a device.
    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()>;

    fn stat(&self, path: &Path) -> io::Result<Option<Entry>>;

    fn read(&self, path: &Path, each: &mut Sink) -> io::Result<()>;

    /// Makes a file of `size` bytes. When it fails nothing is left behind.
    fn write(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Read,
    ) -> io::Result<()>;

    fn make_folder(&self, path: &Path) -> io::Result<()>;

    /// Removes a file, or a folder with all that is in it.
    fn remove(&self, path: &Path) -> io::Result<()>;

    /// Gives an item another name in its folder.
    fn rename(&self, path: &Path, name: &OsStr) -> io::Result<()>;

    /// The free and the whole space of a device in bytes.
    fn space(&self, root: &Path) -> Option<(u64, u64)>;
}

/// Folders in which the system lets no program delete but its own.
static KEPT: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Files in `folder` can only be deleted with the system's file manager, as on
/// phones linked with Phone Link. It is an ordinary folder otherwise.
pub fn keep(folder: PathBuf) {
    let mut kept = KEPT.write().unwrap_or_else(|e| e.into_inner());
    kept.push(folder);
}

/// Whether `path` is in such a folder.
pub fn is_kept(path: &Path) -> bool {
    let folded = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    let kept = KEPT.read().unwrap_or_else(|e| e.into_inner());
    let path = folded(path);
    kept.iter().any(|folder| path.starts_with(folded(folder)))
}

static DEVICES: OnceLock<Arc<dyn Devices>> = OnceLock::new();

/// Sets what talks to devices, once for the whole program.
pub fn register(devices: Arc<dyn Devices>) {
    let _ = DEVICES.set(devices);
}

fn devices() -> io::Result<&'static dyn Devices> {
    let known = DEVICES.get().map(|devices| &**devices);
    known.ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "Devices are not supported."))
}

/// Whether the path is a device, or on one.
pub fn is_on(path: &Path) -> bool {
    let start = path.as_os_str().as_encoded_bytes().get(..START.len());
    start.is_some_and(|start| start.eq_ignore_ascii_case(START.as_bytes()))
}

/// The address of a device.
pub fn root(name: &str) -> PathBuf {
    PathBuf::from(format!("{START}{name}\\"))
}

/// The name of the device that a path is on.
pub fn name_of(path: &Path) -> Option<String> {
    let text = path.to_string_lossy();
    let name = text.get(START.len()..).filter(|_| is_on(path))?;
    let name = name.split('\\').next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// Whether the path is a device itself, where only its storages are.
pub fn is_root(path: &Path) -> bool {
    is_on(path) && path.parent().is_none()
}

/// A name from a device as Windows can have it. Android allows more.
pub fn usable_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if u32::from(c) < 32 => '_',
            c => c,
        })
        .collect();
    match name.as_str() {
        "" | "." | ".." => "_".repeat(name.len().max(1)),
        _ => name,
    }
}

pub fn names() -> Vec<String> {
    devices().map(Devices::names).unwrap_or_default()
}

pub fn enumerate(dir: &Path, sink: &mut dyn FnMut(Entry) -> ControlFlow<()>) -> io::Result<()> {
    devices()?.enumerate(dir, sink)
}

/// Looks up an item. A device itself is a folder.
pub fn stat(path: &Path) -> io::Result<Option<Entry>> {
    if !is_root(path) {
        return devices()?.stat(path);
    }
    let name = name_of(path).unwrap_or_default();
    let known = names();
    let known = known.iter().any(|n| n.eq_ignore_ascii_case(&name));
    let entry = || {
        let kind = EntryKind::Directory;
        Entry::new(name.into(), kind, 0, None, Attributes::default())
    };
    Ok(known.then(entry))
}

/// Size and date of a file; an error when it is gone.
pub fn stamp(path: &Path) -> io::Result<Stamp> {
    match stat(path)? {
        Some(entry) => Ok(Stamp::of(&entry)),
        None => Err(io::ErrorKind::NotFound.into()),
    }
}

/// Whether something is there, also when the device cannot tell.
pub fn exists(path: &Path) -> bool {
    !matches!(stat(path), Ok(None))
}

pub fn read(path: &Path, each: &mut Sink) -> io::Result<()> {
    devices()?.read(path, each)
}

/// Makes a file, which must not be there yet.
pub fn write(
    path: &Path,
    size: u64,
    modified: Option<SystemTime>,
    from: &mut dyn Read,
) -> io::Result<()> {
    makeable(path)?;
    devices()?.write(path, size, modified, from)
}

pub fn make_folder(path: &Path) -> io::Result<()> {
    makeable(path)?;
    devices()?.make_folder(path)
}

/// The same with the folders above it, as far as they are missing.
pub fn make_folders(path: &Path) -> io::Result<()> {
    if stat(path)?.is_some_and(|there| there.is_dir()) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        make_folders(parent)?;
    }
    make_folder(path)
}

fn makeable(path: &Path) -> io::Result<()> {
    if path.parent().is_none_or(is_root) {
        return Err(io::Error::other(ONLY_STORAGES));
    }
    if exists(path) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    Ok(())
}

/// Why nothing can be put beside the storages.
pub const ONLY_STORAGES: &str =
    "Files can only be in a storage of the device. Open one first, such as \"Internal storage\".";

pub fn remove(path: &Path) -> io::Result<()> {
    if path.parent().is_none_or(is_root) {
        return Err(io::Error::other("A storage cannot be deleted."));
    }
    devices()?.remove(path)
}

pub fn remove_empty_folder(path: &Path) -> io::Result<()> {
    let mut empty = true;
    enumerate(path, &mut |_| {
        empty = false;
        ControlFlow::Break(())
    })?;
    if !empty {
        return Err(io::ErrorKind::DirectoryNotEmpty.into());
    }
    remove(path)
}

/// Renames within a folder. With `replace` a file at `target` goes, but only
/// when the other has its name.
pub fn rename(source: &Path, target: &Path, replace: bool) -> io::Result<()> {
    let same_folder = match (source.parent(), target.parent()) {
        (Some(a), Some(b)) => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
        _ => false,
    };
    let (Some(name), true) = (target.file_name(), same_folder) else {
        return Err(io::ErrorKind::CrossesDevices.into());
    };
    if source.parent().is_none_or(is_root) {
        return Err(io::Error::other("A storage cannot be renamed."));
    }
    let recase = source
        .to_string_lossy()
        .to_lowercase()
        .eq(&target.to_string_lossy().to_lowercase());
    if recase || stat(target)?.is_none() {
        return devices()?.rename(source, name);
    }
    if !replace {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let mut aside = target.to_path_buf();
    for number in 1.. {
        aside.set_file_name(format!("{}.old{number}", name.to_string_lossy()));
        if stat(&aside)?.is_none() {
            break;
        }
    }
    let aside_name = aside.file_name().unwrap_or_default();
    devices()?.rename(target, aside_name)?;
    if let Err(error) = devices()?.rename(source, name) {
        return Err(match devices()?.rename(&aside, name) {
            Ok(()) => error,
            Err(_) => io::Error::other(format!(
                "{error} The old file is now called {}.",
                aside.display()
            )),
        });
    }
    remove(&aside).map_err(|error| {
        io::Error::other(format!(
            "The new file is there, but the old one is, too, as {}: {error}",
            aside.display()
        ))
    })
}

pub fn space(root: &Path) -> Option<(u64, u64)> {
    devices().ok()?.space(root)
}

/// Reads a whole file of at most `most` bytes. `go_on` is asked from time to
/// time.
pub fn read_whole(path: &Path, most: u64, go_on: &dyn Fn() -> bool) -> io::Result<Vec<u8>> {
    if stamp(path)?.size > most {
        return Err(io::Error::other(
            "This file is too large to be opened on the device. Copy it to a folder first.",
        ));
    }
    let mut bytes = Vec::new();
    read(path, &mut |piece| {
        if !go_on() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Stopped."));
        }
        bytes.extend_from_slice(piece);
        Ok(())
    })?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::resolve_input;
    use crate::testing::FolderDevice;

    #[test]
    fn a_device_is_like_a_share() {
        let photo = Path::new(r"\\device:\Pixel 7\Internal storage\DCIM\a.jpg");
        assert!(is_on(photo) && !is_root(photo));
        assert_eq!(name_of(photo).as_deref(), Some("Pixel 7"));
        let top = photo.ancestors().last().unwrap();
        assert_eq!(top, root("Pixel 7"));
        assert!(is_root(top) && top.file_name().is_none());
        assert!(!is_on(Path::new(r"\\server\share")) && !is_on(Path::new(r"D:\")));
        let typed = |text| resolve_input(photo.parent(), text).unwrap();
        assert_eq!(
            typed(r"..\Music"),
            root("Pixel 7").join(r"Internal storage\Music")
        );
        assert_eq!(typed(r"\\device:\Pixel 7"), root("Pixel 7"));
    }

    #[test]
    fn names_windows_cannot_have_are_changed() {
        assert_eq!(usable_name("Voice 12:30?.m4a"), "Voice 12_30_.m4a");
        assert_eq!(usable_name(".."), "__");
        assert_eq!(usable_name("IMG 1.jpg"), "IMG 1.jpg");
    }

    #[test]
    fn a_replaced_file_goes_only_when_the_new_one_has_its_name() {
        let phone = FolderDevice::connect("device-replace");
        let at = |name: &str| phone.root().join("Storage").join(name);
        phone.put("Storage/a.txt", "old");
        phone.put("Storage/new.tmp", "new");
        let taken = rename(&at("new.tmp"), &at("a.txt"), false).unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        phone.refuse_renames_to("a.txt", 1);
        rename(&at("new.tmp"), &at("a.txt"), true).unwrap_err();
        assert_eq!(phone.files(), ["Storage/a.txt=old", "Storage/new.tmp=new"]);
        rename(&at("new.tmp"), &at("a.txt"), true).unwrap();
        assert_eq!(phone.files(), ["Storage/a.txt=new"]);
    }

    #[test]
    fn nothing_goes_beside_the_storages() {
        let phone = FolderDevice::connect("device-storages");
        phone.put("Storage/a.txt", "a");
        assert!(make_folder(&phone.root().join("x")).is_err());
        assert!(remove(&phone.root().join("Storage")).is_err());
        assert!(stat(&phone.root()).unwrap().unwrap().is_dir());
        assert!(stat(&root("not connected")).unwrap().is_none());
        make_folders(&phone.root().join(r"Storage\b\c")).unwrap();
        let folder = phone.root().join(r"Storage\b");
        assert!(remove_empty_folder(&folder).is_err());
        remove_empty_folder(&folder.join("c")).unwrap();
        remove_empty_folder(&folder).unwrap();
        assert_eq!(phone.files(), ["Storage/a.txt=a"]);
    }

    #[test]
    fn large_files_are_not_read_into_memory() {
        let phone = FolderDevice::connect("device-large");
        phone.put("Storage/a.txt", "12345");
        let path = phone.root().join(r"Storage\a.txt");
        assert_eq!(read_whole(&path, 5, &|| true).unwrap(), b"12345");
        assert!(read_whole(&path, 4, &|| true).is_err());
        let stopped = read_whole(&path, 5, &|| false).unwrap_err();
        assert_eq!(stopped.kind(), io::ErrorKind::Interrupted);
    }
}
