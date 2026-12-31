//! Files reached through a shell: in containers, and on servers without SFTP.
//!
//! [`containers`] and [`ssh`] start the shells; here are those that wait to be
//! used again, and what [`device`] asks for. The core does the rest, see
//! [`shell_files`](ferrum_core::remote::shell_files).
//!
//! Thread contract: as for [`ssh`]. The window only gets shells that are there
//! already.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use ferrum_core::Entry;
use ferrum_core::remote::device::{self, Contents, Devices, Duplicate, Failed, GoOn, Modes, Sink};
use ferrum_core::remote::servers;
use ferrum_core::remote::shell_files::{Client, News, Start, Told};

use crate::remote::containers;
use crate::remote::ssh;

/// Shells in one place that are kept for later.
const KEPT: usize = 3;
/// After so long it is worth asking whether a shell still answers.
const FRESH: Duration = Duration::from_secs(2);

pub struct Shell {
    client: Client,
    child: Child,
    used: Instant,
}

impl Shell {
    pub fn new(client: Client, child: Child) -> Self {
        let used = Instant::now();
        Self {
            client,
            child,
            used,
        }
    }

    pub fn client(&mut self) -> &mut Client {
        &mut self.client
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // The shell itself ends when its input does.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Shells that are not in use, by place.
static IDLE: LazyLock<Mutex<HashMap<PathBuf, Vec<Shell>>>> = LazyLock::new(Mutex::default);
/// Files that did not arrive whole, and could not be removed. Trying again
/// writes over them.
static HALF: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The place that a path is in. Case matters in names of containers only.
fn place(path: &Path) -> PathBuf {
    let place = if device::is_container(path) {
        let (container, server) = containers::parts(path);
        containers::root(
            &container,
            server.map(|name| name.to_lowercase()).as_deref(),
        )
    } else {
        device::root_at(
            device::Kind::Ssh,
            &device::name_of(path).unwrap_or_default().to_lowercase(),
        )
    };
    device::as_root(&place, device::is_as_root(path))
}

/// Keeps a shell for the next time.
pub fn keep(path: &Path, mut shell: Shell) {
    shell.used = Instant::now();
    let mut idle = lock(&IDLE);
    let idle = idle.entry(place(path)).or_default();
    if idle.len() < KEPT {
        idle.push(shell);
    }
}

/// The containers that have been opened.
fn containers() -> Vec<PathBuf> {
    let idle = lock(&IDLE);
    let places = idle.keys().filter(|place| device::is_container(place));
    places.cloned().collect()
}

/// Ends the shells in one place.
pub fn forget_place(path: &Path) {
    let gone = lock(&IDLE).remove(&place(path));
    ssh::end_aside(gone);
}

/// Ends the shells on a server, and in its containers.
pub fn forget(server: &str) {
    let is_there = |place: &Path| {
        let name = match device::is_container(place) {
            true => containers::parts(place).1,
            false => device::name_of(place),
        };
        name.is_some_and(|name| name.eq_ignore_ascii_case(server))
    };
    let mut gone = Vec::new();
    lock(&IDLE).retain(|place, shells| {
        let stays = !is_there(place);
        if !stays {
            gone.append(shells);
        }
        stays
    });
    ssh::end_aside(gone);
}

/// Runs `act` with a shell in the place of `path`, and the path there. Only
/// with `may_ask` it signs in to a server for the first time.
pub fn with<T>(
    path: &Path,
    may_ask: bool,
    act: impl FnOnce(&mut Client, &[u8]) -> io::Result<T>,
) -> io::Result<T> {
    let place = place(path);
    let kept = || lock(&IDLE).get_mut(&place).and_then(Vec::pop);
    let mut shell = loop {
        let Some(mut shell) = kept() else {
            if ssh::is_window_thread() {
                // It may take long, and the window must not hang.
                let name = device::name_of(path).unwrap_or_default();
                let text = format!("There is no connection to {name} at the moment.");
                return Err(io::Error::new(ErrorKind::NotConnected, text));
            }
            let opened = match device::is_container(path) {
                true => containers::open(path, may_ask),
                false => ssh::open_shell(path, may_ask),
            };
            if opened.is_err() {
                // It is not connected any more.
                lock(&IDLE).retain(|other, idle| *other != place || !idle.is_empty());
            }
            break opened?;
        };
        // The container may have been started anew since.
        let ended = !matches!(shell.child.try_wait(), Ok(None));
        if !ended && (shell.used.elapsed() < FRESH || shell.client.is_alive()) {
            break shell;
        }
    };
    let result = act(&mut shell.client, &servers::remote_path(path));
    if !shell.client.is_broken() {
        keep(path, shell);
    }
    result
}

/// The folder in which shells start there.
pub fn start(root: PathBuf) -> io::Result<PathBuf> {
    let folder = with(&root, true, |client, _| Ok(client.folder().to_vec()))?;
    Ok(servers::path_at(root, &folder))
}

/// Whether the place can still be reached.
pub fn reach(path: &Path) -> io::Result<()> {
    with(path, true, |_, _| Ok(()))
}

fn write(
    path: &Path,
    start: Start,
    size: u64,
    modified: Option<SystemTime>,
    from: &mut dyn Contents,
) -> io::Result<()> {
    // It may have been read already, for the copy beside this file.
    from.rewind()?;
    let half = lock(&HALF).remove(path);
    let start = if half { Start::Over } else { start };
    let mut broke = false;
    let written = with(path, false, |client, remote| {
        let written = client.write(remote, start, size, modified, from);
        broke = client.is_broken();
        written
    });
    if written.is_err() && broke && start != Start::Over || written.is_err() && half {
        // Nothing half done stays, if the container is still there.
        if with(path, false, |client, remote| client.remove(remote)).is_err() {
            lock(&HALF).insert(path.to_path_buf());
        }
    }
    written
}

/// Does something that may take long. `told` gets how far it is, and says
/// whether to go on; if not, the command ends there as well.
fn long<T>(
    path: &Path,
    told: &mut dyn FnMut(u64) -> bool,
    act: impl FnOnce(&mut Client, &[u8], &mut Told) -> io::Result<T>,
) -> io::Result<T> {
    let (mut number, mut stopped) = (None, false);
    let result = with(path, false, |client, remote| {
        act(client, remote, &mut |news| {
            let far = match news {
                News::Began(began) => {
                    number = Some(began);
                    0
                }
                News::Has(far) => far,
            };
            stopped |= !told(far);
            match stopped {
                true => Err(io::Error::other("Stopped.")),
                false => Ok(()),
            }
        })
    });
    if let (true, Some(number)) = (stopped, number) {
        let _ = with(path, false, |client, _| client.stop(number));
    }
    result
}

#[derive(Debug)]
pub struct Shells;

impl Devices for Shells {
    fn names(&self) -> Vec<String> {
        Vec::new()
    }

    fn reach(&self, path: &Path) -> io::Result<()> {
        reach(path)
    }

    fn connected(&self) -> Vec<PathBuf> {
        containers()
    }

    fn leave(&self, place: &Path) {
        forget_place(place);
    }

    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        with(dir, true, |client, remote| {
            client.list(remote, &mut |item| sink(servers::entry(&item)))
        })
    }

    fn stat(&self, path: &Path) -> io::Result<Option<Entry>> {
        let item = with(path, false, |client, remote| client.stat(remote))?;
        Ok(item.map(|item| servers::entry(&item)))
    }

    fn read(&self, path: &Path, each: &mut Sink) -> io::Result<()> {
        self.read_from(path, 0, each)
    }

    fn read_from(&self, path: &Path, from: u64, each: &mut Sink) -> io::Result<()> {
        with(path, false, |client, remote| {
            client.read(remote, from, each)
        })
    }

    fn write(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Contents,
    ) -> io::Result<()> {
        write(path, Start::New, size, modified, from)
    }

    fn make_folder(&self, path: &Path) -> io::Result<()> {
        with(path, false, |client, remote| client.make_folder(remote))
    }

    /// Never removes a folder that has something in it.
    fn remove(&self, path: &Path) -> io::Result<()> {
        let removed = with(path, false, |client, remote| client.remove(remote));
        if removed.is_ok() {
            lock(&HALF).remove(path);
        }
        removed
    }

    fn delete(&self, path: &Path, go_on: &mut GoOn) -> io::Result<Failed> {
        let failed = with(path, false, |client, remote| client.delete(remote))?;
        go_on(1);
        let root = device::root_of(path);
        let here = |(path, error): (Vec<u8>, _)| (servers::path_at(root.clone(), &path), error);
        Ok(failed.into_iter().map(here).collect())
    }

    fn permit(
        &self,
        path: &Path,
        modes: Modes,
        below: bool,
        go_on: &mut GoOn,
    ) -> io::Result<Failed> {
        with(path, false, |client, remote| {
            client.permit(remote, modes, below)
        })?;
        go_on(1);
        Ok(Failed::new())
    }

    fn write_private(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        write(path, Start::Private, size, None, from)
    }

    fn rewrite(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        write(path, Start::Over, size, None, from)
    }

    fn rename(&self, path: &Path, name: &OsStr) -> io::Result<()> {
        self.move_to(path, &path.with_file_name(name), false)
    }

    fn move_to(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
        let to = servers::remote_path(target);
        with(source, false, |client, from| {
            client.rename(from, &to, replace)
        })
    }

    fn duplicate(
        &self,
        source: &Path,
        target: &Path,
        how: Duplicate,
        told: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let to = servers::remote_path(target);
        long(source, told, |client, from, told| {
            client.copy(from, &to, how, told)
        })
    }

    fn take_after(&self, other: &Path, folder: &Path, owner: bool) -> io::Result<()> {
        let folder = servers::remote_path(folder);
        with(other, false, |client, other| {
            client.take_after(other, &folder, owner)
        })
    }

    fn is_same(&self, a: &Path, b: &Path, told: &mut dyn FnMut(u64) -> bool) -> io::Result<bool> {
        let b = servers::remote_path(b);
        long(a, told, |client, a, told| client.is_same(a, &b, told))
    }

    fn on_one_disk(&self, a: &Path, b: &Path) -> io::Result<bool> {
        let b = servers::remote_path(b);
        with(a, false, |client, a| client.on_one_disk(a, &b))
    }

    fn set_modified(&self, path: &Path, modified: SystemTime) -> io::Result<()> {
        with(path, false, |client, remote| {
            client.set_modified(remote, modified)
        })
    }

    fn space(&self, root: &Path) -> Option<(u64, u64)> {
        with(root, false, |client, remote| client.space(remote)).ok()?
    }
}
