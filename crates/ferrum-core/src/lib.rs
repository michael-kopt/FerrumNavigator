//! Platform-independent core of Ferrum Navigator.
//!
//! This crate owns panel state, commands, selection, directory snapshots, job
//! planning, file operations, search, rename rules, folder comparison and
//! archive access. It must never depend on window handles, UI callbacks or
//! toolkit types.

#![forbid(unsafe_code)]

pub mod archive;
pub mod branch;
pub mod compare;
pub mod dav;
pub mod device;
pub mod edit;
pub mod entry;
pub mod fileops;
pub mod icon_kind;
pub mod job;
pub mod journal;
pub mod keymap;
pub mod loader;
pub mod location;
pub mod mask;
pub mod metrics;
pub mod navigator;
pub mod pack;
mod pack_new;
mod packed;
pub mod panel;
pub mod parallel;
pub mod picture;
pub mod plan;
pub mod rar;
mod rar_key;
pub mod rename;
pub mod rename_job;
pub mod s3;
pub mod search;
pub mod servers;
pub mod settings;
mod seven;
pub mod sftp;
pub mod shell_files;
pub mod sort;
pub mod source;
pub mod sync;
pub mod sync_memory;
pub mod sync_plan;
mod tar;
pub mod text;
pub mod through;
pub mod tuning;
mod unzip;
pub mod update;
pub mod zip;

pub use branch::{BranchOptions, Found, Listing, Scan};
pub use entry::{Attributes, Entry, EntryKind, Rights};
pub use icon_kind::IconKind;
pub use loader::{DirChange, Enumerator, Side, StdEnumerator, Waker, WatchGuard, Watcher};
pub use mask::Filter;
pub use navigator::{Command, Effects, History, Navigator, Place, TabLock, TabTag};
pub use panel::{LoadState, Panel, Row, TabState, Totals, Update, ViewChange};
pub use sort::{Sort, SortKey};

/// Product name shown in window titles and dialogs.
pub const APP_NAME: &str = "Ferrum Navigator";

/// Version of the core, taken from the workspace manifest.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Title for the main window, e.g. `Ferrum Navigator 1.0.0`.
pub fn main_window_title() -> String {
    format!("{APP_NAME} {VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_contains_name_and_version() {
        let title = main_window_title();
        assert!(title.starts_with(APP_NAME));
        assert!(title.ends_with(VERSION));
    }
}

/// Support for tests that create files.
#[doc(hidden)]
pub mod testing {
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::io::{self, Read, SeekFrom, Write};
    use std::ops::ControlFlow;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::SystemTime;

    use crate::device::{self, Contents, Devices, Sink};
    use crate::{Entry, Enumerator, StdEnumerator};

    /// Where tests create files: `FERRUM_TEST_DIR` when set (the local
    /// `.cargo/config.toml` points it at a test folder), else the system
    /// temporary folder.
    pub fn temp_root() -> PathBuf {
        std::env::var_os("FERRUM_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    }

    /// A folder that acts as a connected device, or as a server.
    #[derive(Debug)]
    pub struct FolderDevice {
        name: String,
        folder: PathBuf,
        is_server: bool,
    }

    #[derive(Debug, Default)]
    struct State {
        folder: PathBuf,
        /// Renames to this name fail so many times.
        refused: Option<(String, usize)>,
        /// Files end after so many bytes.
        broken_after: Option<u64>,
        /// What came of a file until the connection to the server was lost.
        part: Option<PathBuf>,
        /// Files get the date of their arrival, as with WebDAV.
        undated: bool,
    }

    static CONNECTED: Mutex<Option<HashMap<String, State>>> = Mutex::new(None);

    fn with<T>(name: &str, act: impl FnOnce(&mut State) -> T) -> io::Result<T> {
        let mut all = CONNECTED.lock().unwrap_or_else(|e| e.into_inner());
        let state = all.get_or_insert_default().get_mut(name);
        state.map(act).ok_or(io::ErrorKind::NotFound.into())
    }

    impl FolderDevice {
        /// `name` has to be another one for each test.
        pub fn connect(name: &str) -> Self {
            device::register(Arc::new(Folders));
            let folder = temp_root().join(format!("fn-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(folder.join("Storage")).expect("a folder for tests");
            let state = State {
                folder: folder.clone(),
                ..State::default()
            };
            let mut all = CONNECTED.lock().unwrap_or_else(|e| e.into_inner());
            all.get_or_insert_default().insert(name.to_owned(), state);
            let name = name.to_owned();
            Self {
                name,
                folder,
                is_server: false,
            }
        }

        /// The same as a server.
        pub fn serve(name: &str) -> Self {
            device::register_servers(Arc::new(Folders));
            let mut server = Self::connect(name);
            server.is_server = true;
            server
        }

        pub fn root(&self) -> PathBuf {
            match self.is_server {
                true => device::server_root(&self.name),
                false => device::root(&self.name),
            }
        }

        pub fn put(&self, path: &str, text: &str) {
            let path = self.folder.join(path);
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("made");
            std::fs::write(path, text).expect("written");
        }

        /// All files as "path=text", sorted.
        pub fn files(&self) -> Vec<String> {
            let mut found = Vec::new();
            let mut folders = vec![self.folder.clone()];
            while let Some(folder) = folders.pop() {
                for item in std::fs::read_dir(folder).expect("a folder").flatten() {
                    let path = item.path();
                    if path.is_dir() {
                        folders.push(path);
                        continue;
                    }
                    let text = std::fs::read_to_string(&path).expect("text");
                    let below = path.strip_prefix(&self.folder).expect("below");
                    let below = below.to_string_lossy().replace('\\', "/");
                    found.push(format!("{below}={text}"));
                }
            }
            found.sort();
            found
        }

        pub fn refuse_renames_to(&self, name: &str, times: usize) {
            let _ = with(&self.name, |s| s.refused = Some((name.to_owned(), times)));
        }

        pub fn forget_dates(&self) {
            let _ = with(&self.name, |s| s.undated = true);
        }

        pub fn break_after(&self, bytes: Option<u64>) {
            let _ = with(&self.name, |s| s.broken_after = bytes);
        }
    }

    impl Drop for FolderDevice {
        fn drop(&mut self) {
            let mut all = CONNECTED.lock().unwrap_or_else(|e| e.into_inner());
            all.get_or_insert_default().remove(&self.name);
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    struct Folders;

    fn real(path: &Path) -> io::Result<PathBuf> {
        let name = device::name_of(path).unwrap_or_default();
        let root = match device::is_server(path) {
            true => device::server_root(&name),
            false => device::root(&name),
        };
        let below = path.strip_prefix(root).unwrap_or(path);
        with(&name, |state| state.folder.join(below))
    }

    impl Devices for Folders {
        fn names(&self) -> Vec<String> {
            let mut all = CONNECTED.lock().unwrap_or_else(|e| e.into_inner());
            all.get_or_insert_default().keys().cloned().collect()
        }

        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            let exact = device::is_server(dir);
            StdEnumerator.enumerate(&real(dir)?, &mut |entry| {
                sink(if exact { entry.exact() } else { entry })
            })
        }

        fn stat(&self, path: &Path) -> io::Result<Option<Entry>> {
            let path = real(path)?;
            let name = path.file_name().unwrap_or_default();
            StdEnumerator.stat(path.parent().unwrap_or(&path), name)
        }

        fn read(&self, path: &Path, each: &mut Sink) -> io::Result<()> {
            let bytes = std::fs::read(real(path)?)?;
            bytes.chunks(4).try_for_each(each)
        }

        fn read_from(&self, path: &Path, from: u64, each: &mut Sink) -> io::Result<()> {
            let bytes = std::fs::read(real(path)?)?;
            let name = device::name_of(path).unwrap_or_default();
            let most = with(&name, |s| s.broken_after)?.map_or(bytes.len(), |most| most as usize);
            let rest = &bytes[from as usize..];
            rest[..most.min(rest.len())].chunks(4).try_for_each(each)?;
            match most < rest.len() {
                true => Err(io::ErrorKind::ConnectionAborted.into()),
                false => Ok(()),
            }
        }

        fn write(
            &self,
            path: &Path,
            size: u64,
            modified: Option<SystemTime>,
            from: &mut dyn Contents,
        ) -> io::Result<()> {
            let name = device::name_of(path).unwrap_or_default();
            let (broken, part) = with(&name, |s| (s.broken_after, s.part.take()))?;
            let is_server = device::is_server(path);
            let path = real(path)?;
            if is_server {
                let is_part = part.as_ref() == Some(&path);
                let mut file = std::fs::File::options()
                    .create_new(!is_part)
                    .append(true)
                    .open(&path)?;
                let at = from.seek(SeekFrom::Start(file.metadata()?.len()))?;
                let mut bytes = Vec::new();
                from.take(broken.unwrap_or(u64::MAX))
                    .read_to_end(&mut bytes)?;
                file.write_all(&bytes)?;
                if at + (bytes.len() as u64) < size {
                    with(&name, |s| s.part = Some(path))?;
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                let undated = with(&name, |s| s.undated)?;
                let modified = modified.filter(|_| !undated);
                return modified.map_or(Ok(()), |modified| file.set_modified(modified));
            }
            let mut bytes = Vec::new();
            from.take(broken.unwrap_or(u64::MAX))
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 != size {
                return Err(io::Error::other("The device was disconnected."));
            }
            std::fs::write(path, bytes)
        }

        fn write_private(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let refuses = with(
                &device::name_of(path).unwrap_or_default(),
                |state| matches!(&state.refused, Some((refused, times)) if *refused == name && *times > 0),
            )?;
            if refuses {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.write(path, size, None, from)
        }

        fn rewrite(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
            let name = device::name_of(path).unwrap_or_default();
            from.seek(SeekFrom::Start(0))?;
            let broken = with(&name, |s| s.broken_after)?;
            let mut bytes = Vec::new();
            from.take(broken.unwrap_or(u64::MAX))
                .read_to_end(&mut bytes)?;
            let path = real(path)?;
            let before = std::fs::metadata(&path)?.modified()?;
            std::fs::write(&path, &bytes)?;
            if (bytes.len() as u64) < size {
                // As when both are in the same second for the server.
                let file = std::fs::File::options().write(true).open(path)?;
                file.set_modified(before)?;
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            Ok(())
        }

        fn make_folder(&self, path: &Path) -> io::Result<()> {
            std::fs::create_dir(real(path)?)
        }

        fn remove(&self, path: &Path) -> io::Result<()> {
            let path = real(path)?;
            if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            }
        }

        fn rename(&self, path: &Path, name: &OsStr) -> io::Result<()> {
            let refused = with(&device::name_of(path).unwrap_or_default(), |state| {
                let refused = state.refused.as_mut().filter(|(n, _)| name == n.as_str());
                refused.is_some_and(|(_, times)| {
                    let refuses = *times > 0;
                    *times = times.saturating_sub(1);
                    refuses
                })
            })?;
            if refused {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let path = real(path)?;
            std::fs::rename(&path, path.with_file_name(name))
        }

        fn move_to(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
            let (source, target) = (real(source)?, real(target)?);
            if !replace && target.exists() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(source, target)
        }

        fn space(&self, _root: &Path) -> Option<(u64, u64)> {
            Some((1, 2))
        }
    }
}
