//! Places that are no drives: phones, tablets and cameras that are connected,
//! and servers (see [`servers`](crate::remote::servers)).
//!
//! Their files have addresses such as `\\device:\Pixel 7\Internal storage\DCIM`,
//! `\\ssh:\web\etc`, `\\dav:\nas\photos` or `\\docker:\web\etc`. To
//! [`Path`] the device is a network share, with all that follows from it: a
//! root, parents, relative input. No server can have this name.
//!
//! `\\ssh-root:\web\etc` and `\\docker-root:\web\etc` are the same places, but
//! everything there is done as the user root. To all who compare they are
//! other places, so that nothing goes from one to the other unnoticed.
//!
//! What talks to the devices comes from the platform, see [`register`]. The
//! system's own file functions find nothing at such an address, so everything
//! that may meet one asks [`is_on`] first.

use std::ffi::OsStr;
use std::io::{self, Read, Seek};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::SystemTime;

use crate::jobs::plan::Stamp;
use crate::panel::entry::{Attributes, Entry, EntryKind};
pub use crate::remote::sftp::{GoOn, Modes};

const START: &str = r"\\device:\";
const SERVER: &str = r"\\ssh:\";
const WEB: &str = r"\\dav:\";
/// The same for S3 and services like it.
const S3: &str = r"\\s3:\";
const CONTAINER: &str = r"\\docker:\";
const SERVER_AS_ROOT: &str = r"\\ssh-root:\";
const CONTAINER_AS_ROOT: &str = r"\\docker-root:\";

/// Gets a file piece by piece; an error ends it.
pub type Sink<'a> = dyn FnMut(&[u8]) -> io::Result<()> + 'a;

/// What a new file gets. A server may need a part of it again.
pub trait Contents: Read + Seek {}

impl<T: Read + Seek> Contents for T {}

/// Items that could not be dealt with, and why.
pub type Failed = Vec<(PathBuf, io::Error)>;

fn unsupported<T>() -> io::Result<T> {
    Err(io::ErrorKind::Unsupported.into())
}

/// How a server copies a file by itself.
#[derive(Debug, Clone, Copy)]
pub struct Duplicate {
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// The copy belongs to the owner of the file, if the user may do that.
    pub owner: bool,
}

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

    /// Connects if there is no connection; the user may be asked something.
    fn reach(&self, path: &Path) -> io::Result<()> {
        let _ = path;
        Ok(())
    }

    fn stat(&self, path: &Path) -> io::Result<Option<Entry>>;

    fn read(&self, path: &Path, each: &mut Sink) -> io::Result<()>;

    /// The same without the first `from` bytes.
    fn read_from(&self, path: &Path, from: u64, each: &mut Sink) -> io::Result<()> {
        let mut skip = from;
        self.read(path, &mut |piece| {
            let skipped = skip.min(piece.len() as u64);
            skip -= skipped;
            each(&piece[skipped as usize..])
        })
    }

    /// Makes a file of `size` bytes. When it fails nothing is left behind, but
    /// on a server: there it stays, and after a lost connection the same call
    /// goes on with it.
    fn write(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Contents,
    ) -> io::Result<()>;

    fn make_folder(&self, path: &Path) -> io::Result<()>;

    /// Removes a file, or a folder with all that is in it.
    fn remove(&self, path: &Path) -> io::Result<()>;

    /// Gives an item another name in its folder.
    fn rename(&self, path: &Path, name: &OsStr) -> io::Result<()>;

    /// Renames to any path, for servers, which can. With `replace` a file at
    /// `target` goes, but its owner and permissions stay.
    fn move_to(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
        let _ = (source, target, replace);
        unsupported()
    }

    /// Removes an item with all that is in it, and goes on after what cannot
    /// be removed. Links are never followed.
    fn delete(&self, path: &Path, go_on: &mut GoOn) -> io::Result<Failed> {
        let _ = go_on;
        self.remove(path).map(|()| Failed::new())
    }

    /// For servers: changes permissions, with `below` also of all that is in a
    /// folder.
    fn permit(
        &self,
        path: &Path,
        modes: Modes,
        below: bool,
        go_on: &mut GoOn,
    ) -> io::Result<Failed> {
        let _ = (path, modes, below, go_on);
        unsupported()
    }

    /// For servers: a new file that only its owner can read.
    fn write_private(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        let _ = (path, size, from);
        unsupported()
    }

    /// For servers: gives a file other contents without making a new one. When
    /// it fails the file may have only a part of them.
    fn rewrite(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        let _ = (path, size, from);
        unsupported()
    }

    /// For servers: copies a file to another place on the same one, over what
    /// may be left there of an earlier try. `Unsupported` when the server
    /// cannot do that by itself, and then nothing has happened.
    fn duplicate(
        &self,
        source: &Path,
        target: &Path,
        how: Duplicate,
        told: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let _ = (source, target, how, told);
        unsupported()
    }

    /// For servers: gives `folder` the permissions and the date of another on
    /// the same one, with `owner` also that.
    fn take_after(&self, other: &Path, folder: &Path, owner: bool) -> io::Result<()> {
        let _ = (other, folder, owner);
        unsupported()
    }

    /// For servers: whether two files on one have the same contents.
    fn is_same(&self, a: &Path, b: &Path, told: &mut dyn FnMut(u64) -> bool) -> io::Result<bool> {
        let _ = (a, b, told);
        unsupported()
    }

    /// For servers: whether two folders on one are on the same disk, so that
    /// renaming is enough to move something.
    fn on_one_disk(&self, a: &Path, b: &Path) -> io::Result<bool> {
        let _ = (a, b);
        unsupported()
    }

    /// Dates an item. Devices do that by themselves.
    fn set_modified(&self, path: &Path, modified: SystemTime) -> io::Result<()> {
        let _ = (path, modified);
        Ok(())
    }

    /// Waits until a file is there for good.
    fn flush(&self, path: &Path) -> io::Result<()> {
        let _ = path;
        Ok(())
    }

    /// The free and the whole space in bytes, where `folder` is.
    fn space(&self, folder: &Path) -> Option<(u64, u64)>;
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
static SERVERS: OnceLock<Arc<dyn Devices>> = OnceLock::new();
static WEBS: OnceLock<Arc<dyn Devices>> = OnceLock::new();
static STORES: OnceLock<Arc<dyn Devices>> = OnceLock::new();
static CONTAINERS: OnceLock<Arc<dyn Devices>> = OnceLock::new();

/// Sets what talks to devices, once for the whole program.
pub fn register(devices: Arc<dyn Devices>) {
    let _ = DEVICES.set(devices);
}

/// The same for servers with WebDAV.
pub fn register_webs(webs: Arc<dyn Devices>) {
    let _ = WEBS.set(webs);
}

/// The same for S3.
pub fn register_stores(stores: Arc<dyn Devices>) {
    let _ = STORES.set(stores);
}

/// The same for containers.
pub fn register_containers(containers: Arc<dyn Devices>) {
    let _ = CONTAINERS.set(containers);
}

/// The same for servers with SSH.
pub fn register_servers(servers: Arc<dyn Devices>) {
    let _ = SERVERS.set(servers);
}

fn devices() -> io::Result<&'static dyn Devices> {
    let known = DEVICES.get().map(|devices| &**devices);
    known.ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "Devices are not supported."))
}

/// What talks to the place that `path` is on.
fn at(path: &Path) -> io::Result<&'static dyn Devices> {
    if !is_server(path) {
        return devices();
    }
    let servers = match path {
        _ if is_web(path) => &WEBS,
        _ if is_s3(path) => &STORES,
        _ if is_container(path) => &CONTAINERS,
        _ => &SERVERS,
    };
    let known = servers.get().map(|servers| &**servers);
    known.ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "Servers are not supported."))
}

fn starts_with(path: &Path, start: &str) -> bool {
    let given = path.as_os_str().as_encoded_bytes().get(..start.len());
    given.is_some_and(|given| given.eq_ignore_ascii_case(start.as_bytes()))
}

/// Whether the path is a device or a server, or on one.
pub fn is_on(path: &Path) -> bool {
    starts_with(path, START) || is_server(path)
}

/// Whether the path is a server, or on one. A container is one, too.
pub fn is_server(path: &Path) -> bool {
    is_ssh(path) || is_web(path) || is_s3(path) || is_container(path)
}

/// Whether the path is a container, or in one.
pub fn is_container(path: &Path) -> bool {
    starts_with(path, CONTAINER) || starts_with(path, CONTAINER_AS_ROOT)
}

/// Whether everything there is done as the user root, who may do anything.
pub fn is_as_root(path: &Path) -> bool {
    starts_with(path, SERVER_AS_ROOT) || starts_with(path, CONTAINER_AS_ROOT)
}

/// The same place for the user root, or for the usual user.
pub fn as_root(path: &Path, on: bool) -> PathBuf {
    let [from, to] = match (is_container(path), on) {
        (true, true) => [CONTAINER, CONTAINER_AS_ROOT],
        (true, false) => [CONTAINER_AS_ROOT, CONTAINER],
        (false, true) => [SERVER, SERVER_AS_ROOT],
        (false, false) => [SERVER_AS_ROOT, SERVER],
    };
    if !starts_with(path, from) {
        return path.to_path_buf();
    }
    let text = path.to_string_lossy();
    PathBuf::from(format!("{to}{}", &text[from.len()..]))
}

/// Whether files there have the permissions of Unix.
pub fn has_permissions(path: &Path) -> bool {
    is_ssh(path) || is_container(path)
}

/// What to call the place in a sentence.
pub fn word(path: &Path) -> &'static str {
    match path {
        _ if is_container(path) => "container",
        _ if is_server(path) => "server",
        _ => "device",
    }
}

/// The same for servers with SSH: they have permissions, and run commands.
pub fn is_ssh(path: &Path) -> bool {
    starts_with(path, SERVER) || starts_with(path, SERVER_AS_ROOT)
}

/// The same for servers with WebDAV.
pub fn is_web(path: &Path) -> bool {
    starts_with(path, WEB)
}

/// The same for the buckets of S3 and services like it.
pub fn is_s3(path: &Path) -> bool {
    starts_with(path, S3)
}

/// Whether a file there is seen only when all of it has arrived, and one that
/// is replaced stays whole until then.
pub fn appears_whole(path: &Path) -> bool {
    is_s3(path)
}

/// The address of a device.
pub fn root(name: &str) -> PathBuf {
    PathBuf::from(format!("{START}{name}\\"))
}

/// The address of a server with WebDAV.
pub fn web_root(name: &str) -> PathBuf {
    PathBuf::from(format!("{WEB}{name}\\"))
}

/// The address of a connection to S3. Its folders are the buckets.
pub fn s3_root(name: &str) -> PathBuf {
    PathBuf::from(format!("{S3}{name}\\"))
}

/// The address of a container.
pub fn container_root(name: &str) -> PathBuf {
    PathBuf::from(format!("{CONTAINER}{name}\\"))
}

/// The address of the device or server that a path is on.
pub fn root_of(path: &Path) -> PathBuf {
    let name = name_of(path).unwrap_or_default();
    match path {
        _ if is_web(path) => web_root(&name),
        _ if is_s3(path) => s3_root(&name),
        _ if is_container(path) => as_root(&container_root(&name), is_as_root(path)),
        _ if is_server(path) => as_root(&server_root(&name), is_as_root(path)),
        _ => root(&name),
    }
}

/// Whether both are on the same device or server, and for the same user.
pub fn same_place(a: &Path, b: &Path) -> bool {
    let place = |path| root_of(path).to_string_lossy().to_lowercase();
    is_on(a) && is_on(b) && place(a) == place(b)
}

/// The address of a server with SSH.
pub fn server_root(name: &str) -> PathBuf {
    PathBuf::from(format!("{SERVER}{name}\\"))
}

/// How addresses are shown and typed, and how they are inside of the program.
const SCHEMES: [(&str, &str); 6] = [
    ("ssh://", SERVER),
    ("ssh-root://", SERVER_AS_ROOT),
    ("docker://", CONTAINER),
    ("docker-root://", CONTAINER_AS_ROOT),
    ("dav://", WEB),
    ("s3://", S3),
];

/// Paths as the user reads them.
pub trait Shown {
    /// On a server with its own slashes: `ssh://nas/volume1/photos`. Elsewhere
    /// as Windows has them.
    fn shown(&self) -> String;
}

impl Shown for Path {
    fn shown(&self) -> String {
        let text = self.to_string_lossy();
        let Some((scheme, start)) = SCHEMES.iter().find(|(_, start)| starts_with(self, start))
        else {
            return text.into_owned();
        };
        format!("{scheme}{}", shown_below(&text[start.len()..]))
    }
}

/// The same for a part of a path on a server.
pub fn shown_below(part: &str) -> String {
    crate::remote::servers::readable(&part.replace('\\', "/"))
}

/// Reads an address that is typed as it is shown.
pub fn typed(text: &str) -> Option<PathBuf> {
    let (scheme, start) = SCHEMES.iter().find(|(scheme, _)| {
        let given = text.get(..scheme.len());
        given.is_some_and(|given| given.eq_ignore_ascii_case(scheme))
    })?;
    let mut parts = text[scheme.len()..].split('/');
    let name = parts.next().filter(|name| !name.is_empty())?;
    let names = parts.filter(|name| !name.is_empty());
    let names: Vec<_> = names
        .map(|name| crate::remote::servers::shown_name(&crate::remote::servers::remote_name(name)))
        .collect();
    Some(PathBuf::from(format!(
        "{start}{name}\\{}",
        names.join("\\")
    )))
}

/// The name of the device or server that a path is on.
pub fn name_of(path: &Path) -> Option<String> {
    let text = path.to_string_lossy();
    let start = match path {
        _ if is_web(path) => WEB,
        _ if is_s3(path) => S3,
        _ if starts_with(path, CONTAINER_AS_ROOT) => CONTAINER_AS_ROOT,
        _ if starts_with(path, SERVER_AS_ROOT) => SERVER_AS_ROOT,
        _ if is_container(path) => CONTAINER,
        _ if is_server(path) => SERVER,
        _ => START,
    };
    let name = text.get(start.len()..).filter(|_| is_on(path))?;
    let name = name.split('\\').next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// Whether the path is a device itself, where only its storages are.
pub fn is_root(path: &Path) -> bool {
    is_on(path) && path.parent().is_none()
}

/// A name from a device as Windows can have it. Android and Linux allow more.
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
    at(dir)?.enumerate(dir, sink)
}

pub fn reach(path: &Path) -> io::Result<()> {
    at(path)?.reach(path)
}

/// Looks up an item. A device itself is a folder, and so is any server.
pub fn stat(path: &Path) -> io::Result<Option<Entry>> {
    if !is_root(path) {
        return at(path)?.stat(path);
    }
    let name = name_of(path).unwrap_or_default();
    let known = is_server(path) || names().iter().any(|n| n.eq_ignore_ascii_case(&name));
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
    at(path)?.read(path, each)
}

pub fn read_from(path: &Path, from: u64, each: &mut Sink) -> io::Result<()> {
    at(path)?.read_from(path, from, each)
}

pub fn set_modified(path: &Path, modified: SystemTime) -> io::Result<()> {
    at(path)?.set_modified(path, modified)
}

pub fn flush(path: &Path) -> io::Result<()> {
    at(path)?.flush(path)
}

/// Makes a file, which must not be there yet.
pub fn write(
    path: &Path,
    size: u64,
    modified: Option<SystemTime>,
    from: &mut dyn Contents,
) -> io::Result<()> {
    makeable(path)?;
    at(path)?.write(path, size, modified, from)
}

pub fn make_folder(path: &Path) -> io::Result<()> {
    makeable(path)?;
    at(path)?.make_folder(path)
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
    if is_server(path) {
        // It has files beside its first folders, and refuses by itself.
        return Ok(());
    }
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

/// Whether it is a device or server itself, or a storage of a device.
fn is_storage(path: &Path) -> bool {
    path.parent()
        .is_none_or(|parent| is_root(parent) && !is_server(parent))
}

pub fn remove(path: &Path) -> io::Result<()> {
    if is_storage(path) {
        return Err(io::Error::other("A storage cannot be deleted."));
    }
    at(path)?.remove(path)
}

/// Removes an item with all that is in it. Gives what could not be removed.
pub fn delete(path: &Path, go_on: &mut GoOn) -> io::Result<Failed> {
    if is_storage(path) {
        return Err(io::Error::other("A storage cannot be deleted."));
    }
    at(path)?.delete(path, go_on)
}

pub fn permit(path: &Path, modes: Modes, below: bool, go_on: &mut GoOn) -> io::Result<Failed> {
    at(path)?.permit(path, modes, below, go_on)
}

pub fn write_private(path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
    at(path)?.write_private(path, size, from)
}

pub fn rewrite(path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
    at(path)?.rewrite(path, size, from)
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
    if is_server(source) && root_of(source) == root_of(target) {
        return at(source)?.move_to(source, target, replace);
    }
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
        return at(source)?.rename(source, name);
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
    at(target)?.rename(target, aside_name)?;
    if let Err(error) = at(source)?.rename(source, name) {
        return Err(match at(&aside)?.rename(&aside, name) {
            Ok(()) => error,
            Err(_) => io::Error::other(format!(
                "{error} The old file is now called {}.",
                aside.shown()
            )),
        });
    }
    remove(&aside).map_err(|error| {
        io::Error::other(format!(
            "The new file is there, but the old one is, too, as {}: {error}",
            aside.shown()
        ))
    })
}

/// The device of both paths, if a server can do something with them by itself.
fn at_both(a: &Path, b: &Path) -> io::Result<&'static dyn Devices> {
    match is_server(a) && is_server(b) && same_place(a, b) {
        true => at(a),
        false => unsupported(),
    }
}

pub fn duplicate(
    source: &Path,
    target: &Path,
    how: Duplicate,
    told: &mut dyn FnMut(u64) -> bool,
) -> io::Result<()> {
    at_both(source, target)?.duplicate(source, target, how, told)
}

pub fn take_after(other: &Path, folder: &Path, owner: bool) -> io::Result<()> {
    at_both(other, folder)?.take_after(other, folder, owner)
}

pub fn is_same(a: &Path, b: &Path, told: &mut dyn FnMut(u64) -> bool) -> io::Result<bool> {
    at_both(a, b)?.is_same(a, b, told)
}

pub fn on_one_disk(a: &Path, b: &Path) -> io::Result<bool> {
    at_both(a, b)?.on_one_disk(a, b)
}

pub fn space(folder: &Path) -> Option<(u64, u64)> {
    at(folder).ok()?.space(folder)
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
    use crate::panel::location::resolve_input;
    use crate::testing::FolderDevice;

    #[test]
    fn paths_on_servers_are_shown_with_their_own_slashes() {
        for (inside, outside) in [
            (r"\\ssh:\nas\volume3\temp", "ssh://nas/volume3/temp"),
            (r"\\ssh:\nas\", "ssh://nas/"),
            (r"\\ssh-root:\nas\etc", "ssh-root://nas/etc"),
            (r"\\docker:\web@nas\etc", "docker://web@nas/etc"),
            (r"\\docker-root:\web\etc", "docker-root://web/etc"),
            (r"\\dav:\cloud\photos", "dav://cloud/photos"),
        ] {
            assert_eq!(Path::new(inside).shown(), outside);
            assert_eq!(resolve_input(None, outside), Some(inside.into()));
        }
        for path in [r"D:\a\b", r"\\nas\share\a", r"\\device:\Phone\DCIM"] {
            assert_eq!(Path::new(path).shown(), path);
        }
        // What Windows cannot have in a name is shown, and can be typed.
        let odd =
            root_of(Path::new(r"\\ssh:\nas\")).join(crate::remote::servers::shown_name(br"a\b"));
        assert_eq!(odd.shown(), r"ssh://nas/a\b");
        assert_eq!(resolve_input(None, r"ssh://nas/a\b"), Some(odd));
        let up = resolve_input(None, "\"SSH://nas/a/../b/\"");
        assert_eq!(up, Some(r"\\ssh:\nas\b".into()));
        assert_eq!(resolve_input(None, "ssh:///a"), None);
    }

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
        let inside = Path::new(r"\\docker:\web\etc");
        assert!(is_server(inside) && !is_ssh(inside) && word(inside) == "container");
        assert_eq!(root_of(inside), container_root("web"));
        for (usual, root) in [
            (r"\\ssh:\web\etc\it's", r"\\ssh-root:\web\etc\it's"),
            (r"\\docker:\web@nas\etc", r"\\docker-root:\web@nas\etc"),
        ] {
            let (usual, root) = (Path::new(usual), Path::new(root));
            assert_eq!(
                (
                    as_root(usual, true).as_path(),
                    as_root(root, false).as_path()
                ),
                (root, usual)
            );
            assert_eq!(as_root(root, true), root);
            assert!(is_as_root(root) && !is_as_root(usual) && has_permissions(root));
            assert_eq!(name_of(root), name_of(usual));
            assert_eq!(is_container(root), is_container(usual));
            assert_eq!(root_of(root), as_root(&root_of(usual), true));
            assert!(same_place(root, &root_of(root)) && !same_place(root, usual));
        }
        assert_eq!(
            as_root(Path::new(r"\\dav:\nas\a"), true),
            Path::new(r"\\dav:\nas\a")
        );
        assert_eq!(name_of(inside).as_deref(), Some("web"));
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
