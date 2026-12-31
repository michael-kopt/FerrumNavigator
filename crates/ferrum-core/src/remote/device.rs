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

    /// The addresses of those that the user is signed in to.
    fn connected(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Ends the connection to `place`, and forgets its passwords.
    fn leave(&self, place: &Path) {
        let _ = place;
    }

    /// Whether a copy from or to this path waits for its server to come back.
    fn is_waiting(&self, path: &Path) -> bool {
        let _ = path;
        false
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

/// The kinds of places that are no drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A phone, a tablet or a camera.
    Device,
    Ssh,
    WebDav,
    S3,
    Container,
}

/// What can be done at a place, and how it behaves. Whoever wants to know asks
/// for this, and not for the kind of the place, so that another kind needs no
/// more than a row in [`PLACES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Abilities {
    /// It is reached over a connection that the user opens and can leave.
    /// Answers take a while there, and it may be lost. The thread of a window
    /// does not wait for them.
    pub far: bool,
    /// Names and links are as on Unix: "a" and "A" are two names, and there
    /// may be some that Windows cannot have.
    pub like_unix: bool,
    /// Files have the permissions of Unix, and belong to somebody. One can work
    /// there as root.
    pub permissions: bool,
    /// It runs commands.
    pub commands: bool,
    /// An item can get any other path there, and not only another name.
    pub moves: bool,
    /// Several items can be renamed at once, also in a circle.
    pub renames_many: bool,
    /// It copies files to other folders there by itself.
    pub copies: bool,
    /// Files can go straight from there to another place that has this.
    pub passes_on: bool,
    /// A copy that broke off goes on where it was.
    pub resumes: bool,
    /// A file is seen there before all of it has arrived, so that it needs
    /// another name until then. Elsewhere one that is replaced stays whole.
    pub shows_parts: bool,
    /// A copy can have the date of the original.
    pub keeps_dates: bool,
    /// There is nothing but storages in its first folder.
    pub only_storages: bool,
    /// A file can be edited with another program, and goes back.
    pub edits_outside: bool,
    /// Archives can be made and opened there.
    pub archives: bool,
    /// Files can be searched there.
    pub searches: bool,
    /// Its folders can be synchronized.
    pub synchronizes: bool,
}

/// What the system's own file functions deal with.
const DRIVE: Abilities = Abilities {
    far: false,
    like_unix: false,
    permissions: false,
    commands: false,
    moves: true,
    renames_many: true,
    copies: false,
    passes_on: false,
    resumes: false,
    shows_parts: true,
    keeps_dates: true,
    only_storages: false,
    edits_outside: true,
    archives: true,
    searches: true,
    synchronizes: true,
};

const DEVICE: Abilities = Abilities {
    moves: false,
    renames_many: false,
    // Some cannot rename, and an unfinished file does not stay there anyway.
    shows_parts: false,
    keeps_dates: false,
    only_storages: true,
    edits_outside: false,
    archives: false,
    searches: false,
    synchronizes: false,
    ..DRIVE
};

/// What all servers have in common.
const SERVER: Abilities = Abilities {
    far: true,
    like_unix: true,
    copies: true,
    passes_on: true,
    resumes: true,
    // With WebDAV no program can count on it.
    keeps_dates: false,
    archives: false,
    searches: false,
    ..DRIVE
};

/// One with a shell.
const UNIX: Abilities = Abilities {
    permissions: true,
    commands: true,
    keeps_dates: true,
    ..SERVER
};

/// One kind of places.
struct Place {
    kind: Kind,
    /// Of the addresses: `ssh` is for `\\ssh:\` and `ssh://`. With `-root`
    /// after it, it is for the user root, where there is one.
    scheme: &'static str,
    /// What to call one in a sentence.
    word: &'static str,
    title: &'static str,
    /// The same for a button, where a drive has its letter.
    mark: &'static str,
    can: Abilities,
    /// What talks to them.
    devices: OnceLock<Arc<dyn Devices>>,
}

static PLACES: [Place; 5] = [
    Place {
        kind: Kind::Device,
        scheme: "device",
        word: "device",
        title: "Device",
        mark: "USB",
        can: DEVICE,
        devices: OnceLock::new(),
    },
    Place {
        kind: Kind::Ssh,
        scheme: "ssh",
        word: "server",
        title: "SSH",
        mark: "SSH",
        can: UNIX,
        devices: OnceLock::new(),
    },
    Place {
        kind: Kind::WebDav,
        scheme: "dav",
        word: "server",
        title: "WebDAV",
        mark: "DAV",
        can: SERVER,
        devices: OnceLock::new(),
    },
    Place {
        kind: Kind::S3,
        scheme: "s3",
        word: "server",
        title: "S3",
        mark: "S3",
        can: Abilities {
            shows_parts: false,
            ..SERVER
        },
        devices: OnceLock::new(),
    },
    Place {
        kind: Kind::Container,
        scheme: "docker",
        word: "container",
        title: "Container",
        mark: "CT",
        can: UNIX,
        devices: OnceLock::new(),
    },
];

/// After the scheme of what is done as root.
const AS_ROOT: &str = "-root";

impl Place {
    fn of(kind: Kind) -> &'static Place {
        let mut all = PLACES.iter();
        all.find(|place| place.kind == kind)
            .expect("every kind has a row")
    }

    /// The one with this scheme, and whether it is for root.
    fn called(scheme: &[u8]) -> Option<(&'static Place, bool)> {
        PLACES.iter().find_map(|place| {
            let (name, rest) = scheme.split_at_checked(place.scheme.len())?;
            let as_root = match rest {
                [] => false,
                rest if place.can.permissions && rest.eq_ignore_ascii_case(AS_ROOT.as_bytes()) => {
                    true
                }
                _ => return None,
            };
            let same = name.eq_ignore_ascii_case(place.scheme.as_bytes());
            same.then_some((place, as_root))
        })
    }

    fn scheme(&self, as_root: bool) -> String {
        format!("{}{}", self.scheme, if as_root { AS_ROOT } else { "" })
    }

    /// The address of one.
    fn root(&self, name: &str, as_root: bool) -> PathBuf {
        PathBuf::from(format!(r"\\{}:\{name}\", self.scheme(as_root)))
    }

    fn devices(&self) -> io::Result<&'static dyn Devices> {
        let known = Place::of(self.kind).devices.get().map(|known| &**known);
        known.ok_or_else(|| {
            let text = match self.can.far {
                true => "Servers are not supported.",
                false => "Devices are not supported.",
            };
            io::Error::new(io::ErrorKind::Unsupported, text)
        })
    }
}

/// Where an address leads.
struct Address {
    place: &'static Place,
    as_root: bool,
    /// Where the name of the device or server begins.
    name_at: usize,
}

/// Reads an address; `None` for a path on a drive or a share.
fn address(path: &Path) -> Option<Address> {
    let given = path.as_os_str().as_encoded_bytes().strip_prefix(br"\\")?;
    // A share has a backslash first.
    let end = given
        .iter()
        .position(|&byte| matches!(byte, b':' | b'\\'))?;
    if !given[end..].starts_with(br":\") {
        return None;
    }
    let (place, as_root) = Place::called(&given[..end])?;
    Some(Address {
        place,
        as_root,
        name_at: end + 4,
    })
}

/// Sets what talks to a kind of places, once for the whole program.
pub fn register(kind: Kind, devices: Arc<dyn Devices>) {
    let _ = Place::of(kind).devices.set(devices);
}

/// What talks to the place that `path` is on.
fn at(path: &Path) -> io::Result<&'static dyn Devices> {
    let place = address(path).map_or(Place::of(Kind::Device), |address| address.place);
    place.devices()
}

/// The kind of the place that `path` is on; `None` for a drive.
pub fn kind(path: &Path) -> Option<Kind> {
    address(path).map(|address| address.place.kind)
}

/// What can be done where `path` is, also when that is a drive.
pub fn abilities(path: &Path) -> &'static Abilities {
    address(path).map_or(&DRIVE, |address| &address.place.can)
}

/// Whether the path is a device or a server, or on one.
pub fn is_on(path: &Path) -> bool {
    address(path).is_some()
}

/// Whether the path is a container, or in one.
pub fn is_container(path: &Path) -> bool {
    kind(path) == Some(Kind::Container)
}

/// Whether the path is a server with SSH, or on one.
pub fn is_ssh(path: &Path) -> bool {
    kind(path) == Some(Kind::Ssh)
}

/// Whether everything there is done as the user root, who may do anything.
pub fn is_as_root(path: &Path) -> bool {
    address(path).is_some_and(|address| address.as_root)
}

/// The same place for the user root, or for the usual user.
pub fn as_root(path: &Path, on: bool) -> PathBuf {
    match address(path) {
        Some(at) if at.place.can.permissions && at.as_root != on => {
            let text = path.to_string_lossy();
            let scheme = at.place.scheme(on);
            PathBuf::from(format!(r"\\{scheme}:\{}", &text[at.name_at..]))
        }
        _ => path.to_path_buf(),
    }
}

/// What to call the place in a sentence.
pub fn word(path: &Path) -> &'static str {
    address(path).map_or("device", |address| address.place.word)
}

/// What to call the kind of the place; `None` for a drive.
pub fn title(path: &Path) -> Option<&'static str> {
    address(path).map(|address| address.place.title)
}

/// The same in a few letters.
pub fn mark(path: &Path) -> Option<&'static str> {
    address(path).map(|address| address.place.mark)
}

/// The address of a device.
pub fn root(name: &str) -> PathBuf {
    root_at(Kind::Device, name)
}

/// The address of a device or server of a kind.
pub fn root_at(kind: Kind, name: &str) -> PathBuf {
    Place::of(kind).root(name, false)
}

/// The address of the device or server that a path is on.
pub fn root_of(path: &Path) -> PathBuf {
    let name = name_of(path).unwrap_or_default();
    match address(path) {
        Some(address) => address.place.root(&name, address.as_root),
        None => root(&name),
    }
}

/// Whether both are on the same device or server, and for the same user.
pub fn same_place(a: &Path, b: &Path) -> bool {
    let place = |path| root_of(path).to_string_lossy().to_lowercase();
    is_on(a) && is_on(b) && place(a) == place(b)
}

/// Paths as the user reads them.
pub trait Shown {
    /// On a server with its own slashes: `ssh://nas/volume1/photos`. Elsewhere
    /// as Windows has them.
    fn shown(&self) -> String;
}

impl Shown for Path {
    fn shown(&self) -> String {
        let text = self.to_string_lossy();
        match address(self).filter(|address| address.place.can.like_unix) {
            Some(address) => {
                let scheme = address.place.scheme(address.as_root);
                format!("{scheme}://{}", shown_below(&text[address.name_at..]))
            }
            None => text.into_owned(),
        }
    }
}

/// The same for a part of a path on a server.
pub fn shown_below(part: &str) -> String {
    crate::remote::servers::readable(&part.replace('\\', "/"))
}

/// Reads an address that is typed as it is shown.
pub fn typed(text: &str) -> Option<PathBuf> {
    let (scheme, rest) = text.split_once("://")?;
    let (place, as_root) = Place::called(scheme.as_bytes())?;
    if !place.can.like_unix {
        return None;
    }
    let mut parts = rest.split('/');
    let name = parts.next().filter(|name| !name.is_empty())?;
    let names = parts.filter(|name| !name.is_empty());
    let names: Vec<_> = names
        .map(|name| crate::remote::servers::shown_name(&crate::remote::servers::remote_name(name)))
        .collect();
    let mut path = place.root(name, as_root).into_os_string();
    path.push(names.join("\\"));
    Some(PathBuf::from(path))
}

/// The name of the device or server that a path is on.
pub fn name_of(path: &Path) -> Option<String> {
    let at = address(path)?.name_at;
    let text = path.to_string_lossy();
    let name = text[at..].split('\\').next()?;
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
    let devices = Place::of(Kind::Device).devices();
    devices.map(Devices::names).unwrap_or_default()
}

/// The addresses of all servers and containers that the user is signed in to.
pub fn connected() -> Vec<PathBuf> {
    let known = PLACES.iter().filter_map(|place| place.devices().ok());
    known.flat_map(Devices::connected).collect()
}

/// Ends the connection to `place`, and forgets its passwords.
pub fn leave(place: &Path) {
    if let Ok(devices) = at(place) {
        devices.leave(place);
    }
}

/// Whether a copy from or to this path waits for its server to come back.
pub fn is_waiting(path: &Path) -> bool {
    is_on(path) && at(path).is_ok_and(|devices| devices.is_waiting(path))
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
    let known = abilities(path).far || names().iter().any(|n| n.eq_ignore_ascii_case(&name));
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
    if !abilities(path).only_storages {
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
        .is_none_or(|parent| is_root(parent) && abilities(parent).only_storages)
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
    if abilities(source).moves && root_of(source) == root_of(target) {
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
    match abilities(a).copies && same_place(a, b) {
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
        assert!(abilities(inside).far && !is_ssh(inside) && word(inside) == "container");
        assert_eq!(root_of(inside), root_at(Kind::Container, "web"));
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
            assert!(is_as_root(root) && !is_as_root(usual));
            assert_eq!(abilities(root), abilities(usual));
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
    fn addresses_are_told_from_shares_and_drives() {
        for (path, kind) in [
            (r"\\DEVICE:\Phone", Some(Kind::Device)),
            (r"\\ssh:\nas\a:\b", Some(Kind::Ssh)),
            (r"\\Ssh-Root:\nas\", Some(Kind::Ssh)),
            (r"\\s3:\", Some(Kind::S3)),
            // Only where there are permissions there is a root.
            (r"\\s3-root:\photos\", None),
            (r"\\dav-root:\nas\", None),
            (r"\\ssh\share\a", None),
            (r"\\ssh:", None),
            (r"\\ssh2:\nas\", None),
            (r"\\?\D:\a", None),
            (r"\\", None),
            (r"D:\ssh:\a", None),
            ("", None),
        ] {
            assert_eq!(super::kind(Path::new(path)), kind, "{path}");
        }
        assert_eq!(name_of(Path::new(r"\\s3:\")), None);
        for typed_wrong in ["device://Phone/a", "s3-root://a", "nas://a", "ssh:/a"] {
            assert_eq!(typed(typed_wrong), None, "{typed_wrong}");
        }
        for place in &PLACES {
            assert_eq!(super::kind(&root_at(place.kind, "x")), Some(place.kind));
        }
    }

    #[test]
    fn places_say_what_they_can_do() {
        let of = |path: &str| abilities(Path::new(path));
        let [drive, phone, nas] = [r"D:\a", r"\\device:\P\S", r"\\ssh:\nas\a"].map(of);
        let [web, store, inside] = [r"\\dav:\n\a", r"\\s3:\n\a", r"\\docker:\n\a"].map(of);
        assert_eq!(of(r"\\nas\share"), drive);
        assert!(drive.searches && drive.archives && !drive.far && !drive.like_unix);
        assert!(phone.only_storages && !phone.renames_many && !phone.moves && !phone.far);
        assert_eq!(nas, inside);
        assert!(nas.keeps_dates && !web.keeps_dates && !phone.keeps_dates);
        assert!(nas.permissions && nas.commands && !web.permissions && !store.commands);
        for server in [nas, web, store] {
            assert!(server.far && server.like_unix && server.moves && server.synchronizes);
            assert!(!server.searches && !server.archives && !server.only_storages);
        }
        // An object of S3 is there as a whole or not at all.
        assert!(web.shows_parts && !store.shows_parts && !phone.shows_parts);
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
