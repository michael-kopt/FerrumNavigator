//! An imitation of a server in memory, with the faults that real ones have.
//! `scripts/live/ssh/run.ps1` runs `a_real_server` against OpenSSH.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::carry::{self, Line};
use super::*;

#[derive(Clone, Default)]
struct Node {
    mode: u32,
    owner: (u32, u32),
    modified: u32,
    data: Vec<u8>,
}

#[derive(Default)]
struct World {
    nodes: BTreeMap<Vec<u8>, Node>,
    /// Gives at most so many bytes at a time.
    short: Option<usize>,
    /// The first part of a file comes after the second.
    mixes_order: bool,
    /// The connection ends after so many requests.
    ends_after: Option<usize>,
    /// It stays, but nothing is answered after so many requests.
    silent_after: Option<usize>,
    full: bool,
    plain: bool,
    owner_is_fixed: bool,
    /// Nobody may change or remove these.
    locked: Vec<&'static str>,
    extra_names: Vec<&'static [u8]>,
    open: usize,
}

type Shared = Arc<Mutex<World>>;

fn status(code: u32) -> (u8, Body) {
    let text: &[u8] = if code == 4 { b"Failure" } else { b"" };
    (STATUS, Body::default().u32(code).text(text).text(b""))
}

fn attrs(body: Body, node: &Node) -> Body {
    let body = body.u32(HAS_SIZE | HAS_OWNER | HAS_MODE | HAS_TIMES);
    let body = body
        .u64(node.data.len() as u64)
        .u32(node.owner.0)
        .u32(node.owner.1);
    body.u32(node.mode).u32(node.modified).u32(node.modified)
}

impl World {
    fn follow(&self, path: &[u8]) -> Vec<u8> {
        match self.nodes.get(path) {
            Some(node) if node.mode & 0o170_000 == 0o120_000 => self.follow(&node.data),
            _ => path.to_vec(),
        }
    }

    fn below(&self, dir: &[u8]) -> Vec<(Vec<u8>, Node)> {
        let below = self
            .nodes
            .iter()
            .filter(|(path, _)| parent(path) == dir && &path[..] != dir);
        below
            .map(|(path, node)| (path.clone(), node.clone()))
            .collect()
    }

    fn reply(
        &mut self,
        kind: u8,
        f: &mut Fields,
        listed: &mut Vec<Vec<u8>>,
    ) -> io::Result<(u8, Body)> {
        let mut path = f.text()?.to_vec();
        let locked = self.locked.iter().any(|name| name.as_bytes() == path);
        if locked && matches!(kind, REMOVE | RMDIR | SETSTAT) {
            return Ok(status(3));
        }
        Ok(match kind {
            STAT | LSTAT | FSTAT => {
                let path = if kind == LSTAT {
                    path
                } else {
                    self.follow(&path)
                };
                match self.nodes.get(&path) {
                    Some(node) => (ATTRS, attrs(Body::default(), node)),
                    None => status(2),
                }
            }
            OPEN => {
                path = self.follow(&path);
                let flags = f.u32()?;
                let mode = if f.u32()? & HAS_MODE != 0 {
                    f.u32()?
                } else {
                    0o644
                };
                let exists = self.nodes.contains_key(&path);
                if exists && flags & ONLY_NEW != 0 {
                    return Ok(status(4));
                }
                if !exists && flags & CREATE == 0 {
                    return Ok(status(2));
                }
                let node = self.nodes.entry(path.clone()).or_insert_with(|| Node {
                    mode: 0o100_000 | mode,
                    owner: (1000, 1000),
                    ..Node::default()
                });
                if flags & EMPTY != 0 {
                    node.data.clear();
                }
                self.open += 1;
                (HANDLE, Body::default().text(&path))
            }
            OPENDIR if !self.nodes.contains_key(&path) => status(2),
            OPENDIR => {
                self.open += 1;
                listed.clear();
                (HANDLE, Body::default().text(&path))
            }
            CLOSE => {
                self.open -= 1;
                status(0)
            }
            READDIR => {
                let mut rest = self.below(&path);
                rest.retain(|(path, _)| !listed.contains(path));
                rest.truncate(3);
                let extra = std::mem::take(&mut self.extra_names);
                if rest.is_empty() && extra.is_empty() {
                    return Ok(status(1));
                }
                let mut body = Body::default().u32((rest.len() + extra.len()) as u32);
                for name in extra {
                    body = attrs(body.text(name).text(b""), &Node::default());
                }
                for (path, node) in rest {
                    let name = path.rsplit(|&b| b == b'/').next().unwrap_or_default();
                    let line = b"-rw-r--r--    1 ann      staff    3 Dec 29 10:00 x";
                    body = attrs(body.text(name).text(line), &node);
                    listed.push(path);
                }
                (NAME, body)
            }
            READ => {
                let (at, count) = (f.u64()? as usize, f.u32()? as usize);
                let data = &self.nodes[&path].data;
                if at >= data.len() {
                    return Ok(status(1));
                }
                let count = count.min(self.short.unwrap_or(count)).min(data.len() - at);
                (DATA, Body::default().text(&data[at..at + count]))
            }
            WRITE if self.full => status(4),
            WRITE => {
                let (at, new) = (f.u64()? as usize, f.text()?);
                let data = &mut self.nodes.get_mut(&path).ok_or_else(nonsense)?.data;
                data.resize(data.len().max(at + new.len()), 0);
                data[at..at + new.len()].copy_from_slice(new);
                status(0)
            }
            SETSTAT => {
                let path = self.follow(&path);
                let new = f.attrs()?;
                let fixed = self.owner_is_fixed;
                let Some(node) = self.nodes.get_mut(&path) else {
                    return Ok(status(2));
                };
                if new.owner.is_some() && fixed {
                    return Ok(status(3));
                }
                node.owner = new.owner.unwrap_or(node.owner);
                node.mode = node.mode & 0o170_000 | new.mode.unwrap_or(node.mode & 0o7777);
                if new.owner.is_some() {
                    node.mode &= !0o6000;
                }
                node.modified = new.modified.unwrap_or(node.modified);
                status(0)
            }
            MKDIR if self.nodes.contains_key(&path) => status(4),
            MKDIR => {
                let mode = 0o040_755;
                self.nodes.insert(
                    path,
                    Node {
                        mode,
                        ..Node::default()
                    },
                );
                status(0)
            }
            RMDIR if !self.below(&path).is_empty() => status(4),
            REMOVE | RMDIR => status(if self.nodes.remove(&path).is_some() {
                0
            } else {
                2
            }),
            RENAME => {
                let to = f.text()?.to_vec();
                if self.nodes.contains_key(&to) {
                    return Ok(status(4));
                }
                let Some(node) = self.nodes.remove(&path) else {
                    return Ok(status(2));
                };
                self.nodes.insert(to, node);
                status(0)
            }
            EXTENDED if path == POSIX_RENAME.as_bytes() => {
                let (from, to) = (f.text()?.to_vec(), f.text()?.to_vec());
                let node = self.nodes.remove(&from).ok_or_else(nonsense)?;
                self.nodes.insert(to, node);
                status(0)
            }
            EXTENDED => {
                let free = if self.full { 0 } else { 50 };
                let body = Body::default()
                    .u64(4096)
                    .u64(4096)
                    .u64(100)
                    .u64(60)
                    .u64(free);
                (
                    EXTENDED_REPLY,
                    body.u64(0).u64(0).u64(0).u64(0).u64(0).u64(255),
                )
            }
            REALPATH | READLINK => {
                let name = if kind == READLINK {
                    self.nodes[&path].data.clone()
                } else {
                    self.follow(&path)
                };
                (NAME, Body::default().u32(1).text(&name).text(b"").u32(0))
            }
            _ => status(8),
        })
    }
}

fn serve(world: &Shared, mut from: impl Read, mut to: impl Write) -> io::Result<()> {
    let mut packet = |kind: u8, number: &[u8], body: Body| {
        let count = (1 + number.len() + body.0.len()) as u32;
        to.write_all(&[&count.to_be_bytes()[..], &[kind], number, &body.0].concat())
    };
    read_packet(&mut from)?;
    let mut hello = Body::default().u32(3);
    if !world.lock().unwrap().plain {
        hello = hello
            .text(POSIX_RENAME.as_bytes())
            .text(b"1")
            .text(STATVFS.as_bytes())
            .text(b"2");
    }
    packet(VERSION, &[], hello)?;
    let (mut listed, mut held) = (Vec::new(), None);
    for count in 1.. {
        let asked = read_packet(&mut from)?;
        let mut world = world.lock().unwrap();
        if world.ends_after.is_some_and(|most| count > most) {
            return Ok(());
        }
        if world.silent_after.is_some_and(|most| count > most) {
            continue;
        }
        let (kind, body) = world.reply(asked[0], &mut Fields(&asked[5..]), &mut listed)?;
        let number = asked[1..5].to_vec();
        if asked[0] == READ && world.mixes_order && held.is_none() {
            held = Some((kind, number, body));
            world.mixes_order = false;
            continue;
        }
        packet(kind, &number, body)?;
        if let Some((kind, number, body)) = held.take() {
            packet(kind, &number, body)?;
        }
    }
    Ok(())
}

fn connect(change: impl FnOnce(&mut World)) -> (Client, Shared) {
    let mut world = World::default();
    let folder = |mode| Node {
        mode,
        ..Node::default()
    };
    world.nodes.insert(b"/".to_vec(), folder(0o040_755));
    world.nodes.insert(b"/d".to_vec(), folder(0o040_755));
    change(&mut world);
    let world = Arc::new(Mutex::new(world));
    (attach(&world).unwrap(), world)
}

/// Another connection to the same server.
fn attach(world: &Shared) -> io::Result<Client> {
    let (from, input) = io::pipe().unwrap();
    let (output, to) = io::pipe().unwrap();
    let shared = world.clone();
    thread::spawn(move || serve(&shared, from, to));
    Client::new(input, output)
}

fn put(world: &mut World, path: &str, mode: u32, data: &[u8]) {
    let node = Node {
        mode,
        owner: (7, 8),
        modified: 9,
        data: data.to_vec(),
    };
    world.nodes.insert(path.as_bytes().to_vec(), node);
}

fn data(world: &Shared, path: &str) -> Option<Vec<u8>> {
    let world = world.lock().unwrap();
    world
        .nodes
        .get(path.as_bytes())
        .map(|node| node.data.clone())
}

fn pattern(count: usize) -> Vec<u8> {
    (0..count).map(|i| (i / 7 + i / 40_000) as u8).collect()
}

fn read_from(client: &mut Client, path: &str, from: u64) -> io::Result<Vec<u8>> {
    let mut all = Vec::new();
    client.read(path.as_bytes(), from, &mut |piece| {
        all.extend_from_slice(piece);
        Ok(())
    })?;
    Ok(all)
}

fn names(client: &mut Client, dir: &str) -> Vec<Item> {
    let mut items = Vec::new();
    let list = client.list(dir.as_bytes(), &mut |item| {
        items.push(item);
        ControlFlow::Continue(())
    });
    list.unwrap();
    items
}

const LARGE: usize = 5 * 1024 * 1024 + 123;

#[test]
fn files_arrive_whole() {
    let whole = pattern(LARGE);
    for (short, mixes_order) in [(None, false), (None, true), (Some(10_000), false)] {
        let (mut client, world) = connect(|world| {
            put(world, "/d/large", 0o100_644, &whole);
            put(world, "/d/empty", 0o100_644, b"");
            put(world, "/d/even", 0o100_644, &whole[..2 * BLOCK]);
            (world.short, world.mixes_order) = (short, mixes_order);
        });
        assert!(read_from(&mut client, "/d/large", 0).unwrap() == whole);
        assert!(read_from(&mut client, "/d/large", 70_001).unwrap() == whole[70_001..]);
        assert!(read_from(&mut client, "/d/even", 0).unwrap() == whole[..2 * BLOCK]);
        assert_eq!(read_from(&mut client, "/d/empty", 0).unwrap(), b"");
        assert_eq!(
            read_from(&mut client, "/d/large", LARGE as u64 + 5).unwrap(),
            b""
        );
        let missing = read_from(&mut client, "/d/none", 0).unwrap_err();
        assert_eq!(missing.kind(), ErrorKind::NotFound);
        assert_eq!(world.lock().unwrap().open, 0);
    }
}

#[test]
fn a_stopped_read_leaves_the_connection_usable() {
    let (mut client, world) = connect(|world| put(world, "/d/large", 0o100_644, &pattern(LARGE)));
    let stopped = client.read(b"/d/large", 0, &mut |_| Err(ErrorKind::Interrupted.into()));
    assert_eq!(stopped.unwrap_err().kind(), ErrorKind::Interrupted);
    assert_eq!(world.lock().unwrap().open, 0);
    assert_eq!(read_from(&mut client, "/d/large", 0).unwrap().len(), LARGE);
}

#[test]
fn files_are_written_and_gone_on_with() {
    let whole = pattern(LARGE);
    let (mut client, world) = connect(|_| {});
    let wrote = client.write(b"/d/new", Start::New, Some(0o600), &mut &whole[..100_000]);
    assert_eq!(wrote.unwrap(), 100_000);
    assert_eq!(world.lock().unwrap().nodes[&b"/d/new"[..]].mode, 0o100_600);
    let wrote = client.write(b"/d/new", Start::At(100_000), None, &mut &whole[100_000..]);
    assert_eq!(wrote.unwrap(), LARGE as u64);
    assert!(data(&world, "/d/new").unwrap() == whole);

    let again = client.write(b"/d/new", Start::New, None, &mut &b"x"[..]);
    assert_eq!(again.unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert!(data(&world, "/d/new").unwrap() == whole);
    client
        .write(b"/d/new", Start::Over, None, &mut &b"x"[..])
        .unwrap();
    assert_eq!(data(&world, "/d/new").unwrap(), b"x");
    assert_eq!(world.lock().unwrap().open, 0);
}

#[test]
fn a_full_disk_is_told() {
    let (mut client, world) = connect(|world| world.full = true);
    let error = client.write(b"/d/new", Start::New, None, &mut &pattern(LARGE)[..]);
    assert_eq!(error.unwrap_err().kind(), ErrorKind::StorageFull);
    assert_eq!(world.lock().unwrap().open, 0);
    assert!(!client.is_broken());
}

#[test]
fn a_lost_connection_ends_every_call() {
    let (mut client, _world) = connect(|world| {
        put(world, "/d/large", 0o100_644, &pattern(LARGE));
        world.ends_after = Some(20);
    });
    let error = read_from(&mut client, "/d/large", 0).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionAborted);
    assert!(client.is_broken());
    let error = client.stat(b"/d").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionAborted);
}

/// Copies with a server that is reached anew for each attempt.
fn on_line<T>(world: &Shared, patience: u64, act: impl FnOnce(&Line) -> T) -> T {
    act(&Line {
        with: &|act| act(&mut attach(world)?),
        patience: Duration::from_millis(patience),
        lost: &|_| {},
    })
}

#[test]
fn copies_go_on_after_lost_connections() {
    let (_, world) = connect(|w| w.ends_after = Some(70));
    let whole = pattern(LARGE);
    let date = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    let up = on_line(&world, 5000, |line| {
        let mut from = io::Cursor::new(&whole);
        line.upload(b"/d/f", LARGE as u64, Some(date), &mut from, None, None)
    });
    up.unwrap();
    assert!(data(&world, "/d/f").unwrap() == whole);
    assert_eq!(
        world.lock().unwrap().nodes[&b"/d/f"[..]].modified,
        1_500_000_000
    );
    let mut back = Vec::new();
    let down = on_line(&world, 5000, |line| {
        line.download(b"/d/f", 0, &mut |piece| {
            back.extend_from_slice(piece);
            Ok(())
        })
    });
    down.unwrap();
    assert!(back == whole);
}

#[test]
fn an_upload_that_was_given_up_can_go_on_later() {
    let (_, world) = connect(|w| w.ends_after = Some(70));
    let whole = pattern(LARGE);
    let size = LARGE as u64;
    let up = |patience, resume| {
        on_line(&world, patience, |line| {
            let mut from = io::Cursor::new(&whole);
            line.upload(b"/d/f", size, None, &mut from, resume, None)
        })
    };
    let (error, sure) = up(0, None).unwrap_err();
    assert!(carry::is_lost(&error), "{error}");
    let sure = sure.unwrap();
    assert!(0 < sure && sure < size, "{sure}");
    assert!(data(&world, "/d/f").unwrap()[..sure as usize] == whole[..sure as usize]);
    world.lock().unwrap().ends_after = None;
    // Only what is missing is sent.
    up(0, Some(sure)).unwrap();
    assert!(data(&world, "/d/f").unwrap() == whole);
    // The server has lost what it had.
    let mut nodes = world.lock().unwrap();
    nodes.nodes.get_mut(&b"/d/f"[..]).unwrap().data.truncate(9);
    drop(nodes);
    up(0, Some(sure)).unwrap();
    assert!(data(&world, "/d/f").unwrap() == whole);
    // Without a part of ours, what is there is not touched.
    let (error, sure) = up(5000, None).unwrap_err();
    assert_eq!((error.kind(), sure), (ErrorKind::AlreadyExists, None));
    assert!(data(&world, "/d/f").unwrap() == whole);
}

#[test]
fn a_copy_that_cannot_be_right_is_not_gone_on_with() {
    let (_, world) = connect(|w| {
        put(w, "/d/f", 0o100_644, &pattern(LARGE));
        w.ends_after = Some(70);
    });
    let mut got = 0;
    let changed = on_line(&world, 5000, |line| {
        line.download(b"/d/f", 0, &mut |piece| {
            got += piece.len();
            if let Ok(mut world) = world.try_lock() {
                world.nodes.get_mut(&b"/d/f"[..]).unwrap().modified = got as u32;
            }
            Ok(())
        })
    });
    assert!(changed.unwrap_err().to_string().contains("changed"));
    // An error of this side ends it at once, whatever its kind.
    let mut calls = 0;
    let ours = on_line(&world, 5000, |line| {
        line.download(b"/d/f", 0, &mut |_| {
            calls += 1;
            Err(ErrorKind::ConnectionAborted.into())
        })
    });
    assert!(!carry::is_lost(&ours.unwrap_err()));
    assert_eq!(calls, 1);
}

#[test]
fn a_silent_server_does_not_keep_anyone_waiting() {
    let started = Instant::now();
    let (_, world) = connect(|w| {
        put(w, "/d/f", 0o100_644, &pattern(LARGE));
        w.silent_after = Some(10);
    });
    let stop = || io::Error::other("Stopped.");
    let down = on_line(&world, 5000, |line| {
        line.download(b"/d/f", 0, &mut |piece| match piece {
            [] => Err(stop()),
            _ => Ok(()),
        })
    });
    assert_eq!(down.unwrap_err().to_string(), "Stopped.");
    struct Stops(io::Cursor<Vec<u8>>);
    impl Read for Stops {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            match buffer {
                [] => Err(io::Error::other("Stopped.")),
                _ => self.0.read(buffer),
            }
        }
    }
    impl io::Seek for Stops {
        fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }
    let up = on_line(&world, 5000, |line| {
        let mut from = Stops(io::Cursor::new(pattern(LARGE)));
        line.upload(b"/d/new", LARGE as u64, None, &mut from, None, None)
    });
    assert_eq!(up.unwrap_err().0.to_string(), "Stopped.");
    assert!(started.elapsed() < Duration::from_secs(12));
}

#[test]
fn folders_are_listed_with_what_links_lead_to() {
    let (mut client, world) = connect(|world| {
        for number in 0..20 {
            put(world, &format!("/d/f{number:02}"), 0o100_644, b"abc");
        }
        put(world, "/d/to folder", 0o120_777, b"/d");
        put(world, "/d/to nothing", 0o120_777, b"/gone");
        world.nodes.insert(b"/d/\xFFodd".to_vec(), Node::default());
        world.extra_names = vec![b".", b"..", b"", b"../../evil", b"a/b"];
    });
    let items = names(&mut client, "/d");
    assert_eq!(items.len(), 23);
    assert_eq!(items[0].name, b"f00");
    assert_eq!(items[0].attrs.size, Some(3));
    assert_eq!(items[0].owner, Some(("ann".into(), "staff".into())));
    let find = |name: &[u8]| items.iter().find(|item| item.name == name).unwrap();
    let kind = find(b"to folder").target.map(|attrs| attrs.kind());
    assert_eq!(kind, Some(Kind::Folder));
    assert_eq!(find(b"to nothing").attrs.kind(), Kind::Link);
    assert_eq!(find(b"to nothing").target, None);
    find(b"\xFFodd");

    let mut count = 0;
    let stopped = client.list(b"/d", &mut |_| {
        count += 1;
        ControlFlow::Break(())
    });
    stopped.unwrap();
    assert_eq!(count, 1);
    assert_eq!(world.lock().unwrap().open, 0);
    let none = client.list(b"/none", &mut |_| ControlFlow::Continue(()));
    assert_eq!(none.unwrap_err().kind(), ErrorKind::NotFound);
}

#[test]
fn a_replaced_file_keeps_owner_and_permissions() {
    for plain in [false, true] {
        let (mut client, world) = connect(|world| {
            put(world, "/d/conf", 0o104_750, b"old");
            world.plain = plain;
        });
        let new = client.write(b"/d/conf.new", Start::New, Some(0o600), &mut &b"new"[..]);
        new.unwrap();
        client.replace(b"/d/conf.new", b"/d/conf").unwrap();
        let world = world.lock().unwrap();
        let node = &world.nodes[&b"/d/conf"[..]];
        assert_eq!(
            (&node.data[..], node.owner, node.mode),
            (&b"new"[..], (7, 8), 0o104_750)
        );
        assert_eq!(world.below(b"/d").len(), 1);
    }
}

#[test]
fn a_file_whose_owner_would_change_is_not_replaced() {
    let (mut client, world) = connect(|world| {
        put(world, "/d/conf", 0o100_640, b"old");
        world.owner_is_fixed = true;
    });
    client
        .write(b"/d/conf.new", Start::New, None, &mut &b"new"[..])
        .unwrap();
    let error = client.replace(b"/d/conf.new", b"/d/conf").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert!(error.to_string().contains("owner"), "{error}");
    assert_eq!(data(&world, "/d/conf").unwrap(), b"old");
}

fn tree(world: &mut World) {
    for (path, mode) in [
        ("/t", 0o040_755),
        ("/t/sub", 0o040_755),
        ("/t/sub/deep", 0o040_755),
        ("/else", 0o040_755),
    ] {
        put(world, path, mode, b"");
    }
    put(world, "/else/kept", 0o100_644, b"x");
    put(world, "/t/run", 0o100_755, b"x");
    put(world, "/t/to-folder", 0o120_777, b"/else");
    put(world, "/t/sub/to-file", 0o120_777, b"/else/kept");
    for number in 0..200 {
        put(world, &format!("/t/sub/f{number}"), 0o100_644, b"x");
    }
}

fn modes(world: &Shared, paths: &[&str]) -> Vec<u32> {
    let world = world.lock().unwrap();
    let mode = |path: &&str| world.nodes[path.as_bytes()].mode & 0o7777;
    paths.iter().map(mode).collect()
}

#[test]
fn deleting_a_folder_never_follows_links() {
    let (mut client, world) = connect(tree);
    let mut most = 0;
    let failed = client.delete(b"/t", &mut |done| {
        most = done;
        true
    });
    assert!(failed.unwrap().is_empty());
    assert!(most >= 200);
    let left: Vec<_> = world.lock().unwrap().nodes.keys().cloned().collect();
    assert!(left.iter().all(|path| !path.starts_with(b"/t")));
    assert!(data(&world, "/else/kept").is_some());

    // A link that was chosen itself goes, and what it leads to stays.
    put(&mut world.lock().unwrap(), "/link", 0o120_777, b"/else");
    assert!(client.delete(b"/link", &mut |_| true).unwrap().is_empty());
    assert!(data(&world, "/link").is_none() && data(&world, "/else/kept").is_some());
    assert!(client.delete(b"/gone", &mut |_| true).unwrap().is_empty());
}

#[test]
fn what_cannot_be_deleted_is_told_once_and_the_rest_goes() {
    let (mut client, world) = connect(|world| {
        tree(world);
        world.locked = vec!["/t/sub/f7"];
    });
    let failed = client.delete(b"/t", &mut |_| true).unwrap();
    let names: Vec<_> = failed.iter().map(|(path, _)| &path[..]).collect();
    assert_eq!(names, [b"/t/sub/f7"]);
    assert_eq!(failed[0].1.kind(), ErrorKind::PermissionDenied);
    let left = world.lock().unwrap().nodes.len();
    assert!(data(&world, "/t/sub/f8").is_none() && data(&world, "/t/run").is_none());

    // Stopped, the connection is still of use.
    world.lock().unwrap().locked.clear();
    let stopped = client.delete(b"/t", &mut |_| false).unwrap_err();
    assert_eq!(stopped.kind(), ErrorKind::Interrupted);
    assert_eq!(world.lock().unwrap().nodes.len(), left);
    assert!(client.delete(b"/t", &mut |_| true).unwrap().is_empty());
}

#[test]
fn permissions_change_where_they_should() {
    let (mut client, world) = connect(tree);
    let mut permit = |path: &str, on, off, below| {
        let modes = Modes {
            on,
            off,
            ..Modes::default()
        };
        let failed = client.permit(path.as_bytes(), modes, below, &mut |_| true);
        assert!(failed.unwrap().is_empty());
    };
    permit("/t/run", 0o4020, 0o005, false);
    assert_eq!(modes(&world, &["/t/run", "/t"]), [0o4770, 0o755]);

    // Below, only what can be run or entered already gets "execute", and
    // nothing gets the special ones.
    permit("/t", 0o2011, 0o040, true);
    let all = ["/t", "/t/sub", "/t/run", "/t/sub/f3", "/else/kept"];
    assert_eq!(modes(&world, &all), [0o2715, 0o715, 0o4731, 0o604, 0o644]);
    // The link is followed only when it was chosen itself.
    permit("/t/sub/to-file", 0, 0o044, false);
    assert_eq!(modes(&world, &["/else/kept"]), [0o600]);
}

#[test]
fn unclear_failures_are_explained() {
    let (mut client, world) = connect(|world| {
        put(world, "/d/a", 0o100_644, b"a");
        put(world, "/d/b", 0o100_644, b"b");
    });
    let kind = |result: io::Result<()>| result.unwrap_err().kind();
    assert_eq!(kind(client.make_folder(b"/d")), ErrorKind::AlreadyExists);
    assert_eq!(
        kind(client.remove_empty_folder(b"/d")),
        ErrorKind::DirectoryNotEmpty
    );
    assert_eq!(
        kind(client.rename(b"/d/a", b"/d/b", false)),
        ErrorKind::AlreadyExists
    );
    assert_eq!(kind(client.remove_file(b"/d/none")), ErrorKind::NotFound);
    assert_eq!(data(&world, "/d/b").unwrap(), b"b");
    client.make_folder(b"/e").unwrap();
    client.remove_empty_folder(b"/e").unwrap();
    client.rename(b"/d/a", b"/c", false).unwrap();
    assert_eq!(data(&world, "/c").unwrap(), b"a");
    assert_eq!(client.stat(b"/d/a").unwrap(), None);
    assert_eq!(client.space(b"/").unwrap(), Some((50 * 4096, 100 * 4096)));
}

#[test]
fn what_is_no_sftp_is_refused() {
    let greet = |bytes: &'static [u8]| Client::new(io::sink(), bytes).unwrap_err();
    let error = greet(b"Welcome to the server!\n");
    assert!(error.to_string().contains(".bashrc"), "{error}");
    assert_eq!(greet(b"").kind(), ErrorKind::ConnectionAborted);
    assert_eq!(
        greet(b"\0\0\0\x05\x02\0\0\0\x02").kind(),
        ErrorKind::Unsupported
    );
    // A name that is longer than the answer, and an answer nobody asked for.
    assert_eq!(
        greet(b"\0\0\0\x09\x02\0\0\0\x03\0\0\0\x63").kind(),
        ErrorKind::InvalidData
    );
    let packets = b"\0\0\0\x05\x02\0\0\0\x03\0\0\0\x05\x65\0\0\0\x63";
    let mut client = Client::new(io::sink(), &packets[..]).unwrap();
    assert_eq!(
        client.stat(b"/").unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert!(client.is_broken());
}

/// Runs `FERRUM_SFTP`, a program and its arguments with `|` between them, and
/// works in `/srv` there. `FERRUM_SFTP_ROOT` is the same as root.
#[test]
#[ignore = "needs a server, see scripts/live/ssh/run.ps1"]
fn a_real_server() {
    for (variable, root) in [("FERRUM_SFTP", false), ("FERRUM_SFTP_ROOT", true)] {
        let Ok(command) = std::env::var(variable) else {
            println!("{variable} is not set");
            continue;
        };
        let mut words = command.split('|');
        let mut child = std::process::Command::new(words.next().unwrap())
            .args(words)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let (input, output) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let mut client = Client::new(input, output).unwrap();
        real(&mut client, root);
        if !root {
            cut_off(&command);
        }
        println!("{variable} passed, {client:?}");
        drop(client);
        child.kill().unwrap();
        child.wait().unwrap();
        println!("{variable} ended");
    }
}

/// Copies a large file both ways while the connection is cut again and again.
fn cut_off(command: &str) {
    let connections = std::cell::Cell::new(0);
    let up = std::cell::Cell::new(true);
    let with = |act: &mut carry::Act| {
        let mut words = command.split('|');
        let mut child = std::process::Command::new(words.next().unwrap())
            .args(words)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        let (input, output) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let child = Arc::new(Mutex::new(child));
        connections.set(connections.get() + 1);
        if connections.get() % 4 != 0 {
            let child = child.clone();
            // The way back is much faster.
            let wait = if up.get() { 700 } else { 250 };
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(wait));
                let _ = child.lock().unwrap().kill();
            });
        }
        let result = Client::new(input, output).and_then(|mut client| act(&mut client));
        let mut child = child.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        result
    };
    let line = Line {
        with: &with,
        patience: Duration::from_secs(20),
        lost: &|_| {},
    };
    let whole = pattern(60 << 20);
    let size = whole.len() as u64;
    let mut from = io::Cursor::new(&whole);
    line.upload(b"/srv/cut", size, None, &mut from, None, None)
        .unwrap();
    let ups = connections.replace(0);
    up.set(false);
    let mut back = Vec::new();
    line.download(b"/srv/cut", 0, &mut |piece| {
        back.extend_from_slice(piece);
        Ok(())
    })
    .unwrap();
    assert!(back == whole);
    assert!(ups > 1, "it was never cut");
    println!("cut off: {ups} connections up, {} down", connections.get());
}

fn real(client: &mut Client, root: bool) {
    let home = client.real_path(b".").unwrap();
    // sudo stays in the folder of the user who signed in.
    assert_eq!(home, b"/home/key");
    let dir = format!("/srv/test-{root}");
    let at = |name: &str| join(dir.as_bytes(), name.as_bytes());
    client.make_folder(dir.as_bytes()).unwrap();
    let kind = |result: io::Result<()>| result.unwrap_err().kind();
    assert_eq!(
        kind(client.make_folder(dir.as_bytes())),
        ErrorKind::AlreadyExists
    );

    let whole = pattern(LARGE);
    let part = client.write(
        &at("a:b ä"),
        Start::New,
        Some(0o600),
        &mut &whole[..100_000],
    );
    assert_eq!(part.unwrap(), 100_000);
    let rest = client.write(
        &at("a:b ä"),
        Start::At(100_000),
        None,
        &mut &whole[100_000..],
    );
    assert_eq!(rest.unwrap(), LARGE as u64);
    let path = String::from_utf8(at("a:b ä")).unwrap();
    assert!(read_from(client, &path, 0).unwrap() == whole);
    assert!(read_from(client, &path, 70_001).unwrap() == whole[70_001..]);
    let again = client.write(&at("a:b ä"), Start::New, None, &mut &b"x"[..]);
    assert_eq!(again.unwrap_err().kind(), ErrorKind::AlreadyExists);

    let modified = Some(UNIX_EPOCH + Duration::from_secs(1_500_000_000));
    let change = Change {
        permissions: Some(0o640),
        modified,
        ..Change::default()
    };
    client.change(&at("a:b ä"), &change).unwrap();
    let attrs = client.stat(&at("a:b ä")).unwrap().unwrap();
    assert_eq!(
        (attrs.permissions(), attrs.modified()),
        (Some(0o640), modified)
    );

    assert_eq!(
        kind(client.remove_empty_folder(dir.as_bytes())),
        ErrorKind::DirectoryNotEmpty
    );
    client
        .write(&at("File"), Start::New, None, &mut &b"1"[..])
        .unwrap();
    client
        .write(&at("file"), Start::New, None, &mut &b"2"[..])
        .unwrap();
    assert_eq!(
        kind(client.rename(&at("File"), &at("file"), false)),
        ErrorKind::AlreadyExists
    );
    client.replace(&at("File"), &at("file")).unwrap();
    assert_eq!(names(client, &dir).len(), 2);

    client.sync(&at("file")).unwrap();

    // /etc has links, and more files than come in one answer are in /usr/bin.
    assert!(names(client, "/usr/bin").len() > 200);
    let etc = names(client, "/etc");
    let mtab = etc.iter().find(|item| item.name == b"os-release").unwrap();
    assert_eq!(mtab.attrs.kind(), Kind::Link);
    assert_eq!(mtab.target.unwrap().kind(), Kind::File);
    assert_eq!(mtab.owner, Some(("root".into(), "root".into())));
    assert!(
        client
            .read_link(b"/etc/os-release")
            .unwrap()
            .ends_with(b"usr/lib/os-release")
    );
    // Its size is told as 0.
    assert!(read_from(client, "/proc/cpuinfo", 0).unwrap().len() > 100);
    let (free, all) = client.space(b"/srv").unwrap().unwrap();
    assert!(0 < free && free < all);

    let shadow = read_from(client, "/etc/shadow", 0).map(|_| ());
    if root {
        shadow.unwrap();
        // Another user's file stays theirs when root replaces it.
        let owner = Some((1000, 1000));
        client
            .change(
                &at("file"),
                &Change {
                    owner,
                    permissions: Some(0o4750),
                    modified: None,
                },
            )
            .unwrap();
        client
            .write(&at("new"), Start::New, Some(0o600), &mut &b"new"[..])
            .unwrap();
        client.replace(&at("new"), &at("file")).unwrap();
        let attrs = client.stat(&at("file")).unwrap().unwrap();
        assert_eq!(
            (attrs.owner, attrs.permissions(), attrs.size),
            (owner, Some(0o4750), Some(3))
        );
    } else {
        assert_eq!(kind(shadow), ErrorKind::PermissionDenied);
        let error = client
            .write(b"/etc/new", Start::New, None, &mut &b"x"[..])
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        let full = client
            .write(b"/tiny/new", Start::New, None, &mut &whole[..])
            .unwrap_err();
        assert_eq!(full.kind(), ErrorKind::StorageFull);
    }
    // A folder with many files, and a link out of it.
    let tree = at("tree");
    let below = |name: &str| join(&tree, name.as_bytes());
    client.make_folder(&tree).unwrap();
    client.make_folder(&below("sub")).unwrap();
    for number in 0..300 {
        let path = below(&format!("sub/f{number}"));
        client
            .write(&path, Start::New, Some(0o600), &mut &b"x"[..])
            .unwrap();
    }
    let modes = Modes {
        on: 0o055,
        off: 0o022,
        ..Modes::default()
    };
    let failed = client.permit(&tree, modes, true, &mut |_| true).unwrap();
    assert!(failed.is_empty(), "{failed:?}");
    let mut mode = |name: &str| client.stat(&below(name)).unwrap().unwrap().permissions();
    assert_eq!((mode("sub"), mode("sub/f9")), (Some(0o755), Some(0o644)));
    // New contents leave everything else as it is.
    client
        .change(
            &below("sub/f9"),
            &Change {
                permissions: Some(0o640),
                ..Change::default()
            },
        )
        .unwrap();
    client
        .write(&below("sub/f9"), Start::Over, None, &mut &b"other"[..])
        .unwrap();
    let after = client.stat(&below("sub/f9")).unwrap().unwrap();
    assert_eq!((after.size, after.permissions()), (Some(5), Some(0o640)));
    // "Set user ID" can be given again after that.
    let modes = Modes {
        on: 0o4000,
        ..Modes::default()
    };
    let failed = client.permit(&below("sub/f9"), modes, false, &mut |_| true);
    assert!(failed.unwrap().is_empty());
    let after = client.stat(&below("sub/f9")).unwrap().unwrap();
    assert_eq!(after.permissions(), Some(0o4640));
    let failed = client.delete(dir.as_bytes(), &mut |_| true).unwrap();
    assert!(failed.is_empty(), "{failed:?}");
    assert!(client.stat(dir.as_bytes()).unwrap().is_none());
    assert!(!client.is_broken());
}
