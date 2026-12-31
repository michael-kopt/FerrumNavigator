//! Files on a server, over SFTP version 3, the one that all servers speak.
//!
//! What carries the connection comes from the platform: [`Client::new`] gets
//! its two ends, such as the input and output of the system's `ssh`, after the
//! sign-in. To stop a call from outside, end that program; the call then
//! fails, and so do all later ones.
//!
//! Paths are bytes with `/`, as servers have them. They need not be UTF-8, and
//! may have names that Windows cannot have.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::ops::ControlFlow;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::remote::device::Sink;

pub mod carry;

/// What is asked for or sent at a time. Every server has to accept this much.
const BLOCK: usize = 32 * 1024;
/// So many requests are on their way at once, else a distant server is slow.
const AHEAD: usize = 64;
/// The same for the parts of a folder, of about a hundred files each.
const PARTS_AHEAD: usize = 8;
/// No answer to a request of ours is longer.
const LONGEST: usize = 1 << 20;
/// So often it is asked whether to go on while the server is silent.
const SILENCE: Duration = Duration::from_millis(200);
/// So long a stopped call waits for the answers that are on their way.
const LAST_ANSWERS: Duration = Duration::from_secs(3);

const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const FSTAT: u8 = 8;
const SETSTAT: u8 = 9;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REMOVE: u8 = 13;
const MKDIR: u8 = 14;
const RMDIR: u8 = 15;
const REALPATH: u8 = 16;
const STAT: u8 = 17;
const RENAME: u8 = 18;
const READLINK: u8 = 19;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;
const EXTENDED: u8 = 200;
const EXTENDED_REPLY: u8 = 201;

const TO_READ: u32 = 1;
const TO_WRITE: u32 = 2;
const CREATE: u32 = 8;
const EMPTY: u32 = 16;
const ONLY_NEW: u32 = 32;

const HAS_SIZE: u32 = 1;
const HAS_OWNER: u32 = 2;
const HAS_MODE: u32 = 4;
const HAS_TIMES: u32 = 8;
const HAS_MORE: u32 = 0x8000_0000;

const POSIX_RENAME: &str = "posix-rename@openssh.com";
const STATVFS: &str = "statvfs@openssh.com";
const FSYNC: &str = "fsync@openssh.com";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
    Link,
    /// A device, a pipe or a socket.
    Other,
}

/// What a server tells about a file. It may leave out any of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Attrs {
    pub size: Option<u64>,
    /// The numbers of the user and the group.
    pub owner: Option<(u32, u32)>,
    /// Kind and permissions as in Unix.
    pub mode: Option<u32>,
    /// Seconds since 1970.
    pub modified: Option<u32>,
}

impl Attrs {
    pub fn kind(&self) -> Kind {
        match self.mode.map(|mode| mode & 0o170_000) {
            Some(0o040_000) => Kind::Folder,
            Some(0o120_000) => Kind::Link,
            Some(0o100_000 | 0) | None => Kind::File,
            Some(_) => Kind::Other,
        }
    }

    /// The permissions without the kind.
    pub fn permissions(&self) -> Option<u32> {
        self.mode.map(|mode| mode & 0o7777)
    }

    pub fn modified(&self) -> Option<SystemTime> {
        let seconds = self.modified?;
        Some(UNIX_EPOCH + Duration::from_secs(seconds.into()))
    }
}

/// One item of a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Never empty, `.` or `..`, and without `/`.
    pub name: Vec<u8>,
    pub attrs: Attrs,
    /// The names of the user and the group, if the server tells them.
    pub owner: Option<(String, String)>,
    /// For a link that leads somewhere, what is there.
    pub target: Option<Attrs>,
}

/// What [`Client::change`] changes; the rest stays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Change {
    pub owner: Option<(u32, u32)>,
    pub permissions: Option<u32>,
    pub modified: Option<SystemTime>,
}

/// Where [`Client::write`] begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// A new file; there must be none yet.
    New,
    /// The file is emptied first, or made.
    Over,
    /// Goes on with a file that has so many bytes.
    At(u64),
}

/// Items that an operation could not deal with, and why.
pub type Failed = Vec<(Vec<u8>, io::Error)>;

/// Permissions to give and to take away, and new owners by number; the others
/// stay as they are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modes {
    pub on: u32,
    pub off: u32,
    pub user: Option<u32>,
    pub group: Option<u32>,
}

/// Those for users, groups, and the bit that keeps files in a folder.
const SPECIAL: u32 = 0o7000;
const EXECUTE: u32 = 0o111;

impl Modes {
    /// What becomes of `mode`.
    pub fn apply(self, mode: u32) -> u32 {
        mode & !self.off | self.on
    }

    /// The same for an item inside of a chosen folder. The special ones are
    /// not for those, and a file that no one can run does not become one that
    /// can, only because folders have to be entered.
    fn apply_below(self, mode: u32, is_folder: bool) -> u32 {
        let mut on = self.on & !SPECIAL;
        if !is_folder && mode & EXECUTE == 0 {
            on &= !EXECUTE;
        }
        let off = self.off & !SPECIAL;
        Self { on, off, ..self }.apply(mode)
    }

    pub fn has_owner(self) -> bool {
        self.user.is_some() || self.group.is_some()
    }

    /// The owner that an item gets, if that is another one.
    fn owner_of(self, attrs: &Attrs) -> Option<(u32, u32)> {
        let (user, group) = attrs.owner?;
        let new = (self.user.unwrap_or(user), self.group.unwrap_or(group));
        (new != (user, group)).then_some(new)
    }
}

/// Gets how many items are done; `false` stops.
pub type GoOn<'a> = dyn FnMut(u64) -> bool + 'a;

/// An item that is still to be dealt with, or a folder whose contents are.
enum Todo {
    Item(Vec<u8>, Attrs),
    /// With the permissions it gets at last.
    Leave(Vec<u8>, Option<u32>),
}

/// `name` in the folder `dir`.
pub fn join(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let mut path = dir.to_vec();
    if !path.ends_with(b"/") {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    path
}

/// The folder that `path` is in.
fn parent(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&b| b == b'/') {
        Some(0) => b"/",
        Some(at) => &path[..at],
        None => b".",
    }
}

/// The body of a request.
#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn text(mut self, text: &[u8]) -> Self {
        self.0.extend((text.len() as u32).to_be_bytes());
        self.0.extend_from_slice(text);
        self
    }

    fn u32(mut self, number: u32) -> Self {
        self.0.extend(number.to_be_bytes());
        self
    }

    fn u64(mut self, number: u64) -> Self {
        self.0.extend(number.to_be_bytes());
        self
    }

    fn change(self, change: &Change) -> Self {
        let modified = change.modified.map(|time| {
            let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
            u32::try_from(since.as_secs()).unwrap_or(u32::MAX)
        });
        let mut flags = 0;
        for (set, flag) in [
            (change.owner.is_some(), HAS_OWNER),
            (change.permissions.is_some(), HAS_MODE),
            (modified.is_some(), HAS_TIMES),
        ] {
            flags |= if set { flag } else { 0 };
        }
        let mut body = self.u32(flags);
        if let Some((user, group)) = change.owner {
            body = body.u32(user).u32(group);
        }
        if let Some(permissions) = change.permissions {
            body = body.u32(permissions & 0o7777);
        }
        if let Some(modified) = modified {
            // The time of the last access cannot be left out.
            body = body.u32(modified).u32(modified);
        }
        body
    }
}

/// Reads an answer; one that is too short is an error, never a panic.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, count: usize) -> io::Result<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count).ok_or_else(nonsense)?;
        self.0 = rest;
        Ok(taken)
    }

    fn u32(&mut self) -> io::Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes(
            bytes.try_into().map_err(|_| nonsense())?,
        ))
    }

    fn u64(&mut self) -> io::Result<u64> {
        let bytes = self.take(8)?;
        Ok(u64::from_be_bytes(
            bytes.try_into().map_err(|_| nonsense())?,
        ))
    }

    fn text(&mut self) -> io::Result<&'a [u8]> {
        let count = self.u32()? as usize;
        self.take(count)
    }

    fn attrs(&mut self) -> io::Result<Attrs> {
        let mut attrs = Attrs::default();
        let flags = self.u32()?;
        if flags & HAS_SIZE != 0 {
            attrs.size = Some(self.u64()?);
        }
        if flags & HAS_OWNER != 0 {
            attrs.owner = Some((self.u32()?, self.u32()?));
        }
        if flags & HAS_MODE != 0 {
            attrs.mode = Some(self.u32()?);
        }
        if flags & HAS_TIMES != 0 {
            self.u32()?;
            attrs.modified = Some(self.u32()?);
        }
        if flags & HAS_MORE != 0 {
            for _ in 0..self.u32()? {
                self.text()?;
                self.text()?;
            }
        }
        Ok(attrs)
    }
}

fn nonsense() -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        "The server sent an answer that makes no sense.",
    )
}

fn lost() -> io::Error {
    io::Error::new(
        ErrorKind::ConnectionAborted,
        "The connection to the server was lost.",
    )
}

/// An answer without its number.
struct Reply {
    kind: u8,
    body: Vec<u8>,
}

impl Reply {
    fn expect(&self, kind: u8) -> io::Result<Fields<'_>> {
        if self.kind == kind {
            return Ok(Fields(&self.body));
        }
        Err(self.done().err().unwrap_or_else(nonsense))
    }

    /// Whether what was asked for is done.
    fn done(&self) -> io::Result<()> {
        if self.kind != STATUS {
            return Err(nonsense());
        }
        let mut fields = Fields(&self.body);
        let code = fields.u32()?;
        let said = String::from_utf8_lossy(fields.text().unwrap_or_default()).into_owned();
        Err(match code {
            0 => return Ok(()),
            1 => ErrorKind::UnexpectedEof.into(),
            2 => io::Error::new(
                ErrorKind::NotFound,
                "The server has no such file or folder.",
            ),
            3 => io::Error::new(ErrorKind::PermissionDenied, "The server denies access."),
            8 => io::Error::new(ErrorKind::Unsupported, "The server cannot do this."),
            // "Failure" is all that most servers say, for many reasons.
            _ if said.is_empty() || said == "Failure" => {
                io::Error::other("The server could not do this and does not say why.")
            }
            _ => io::Error::other(format!("The server says: {said}")),
        })
    }

    fn is_end(&self) -> bool {
        self.kind == STATUS && self.body.get(..4) == Some(&[0, 0, 0, 1])
    }
}

/// One connection. It does one thing at a time.
pub struct Client {
    /// Emptied by a thread and
    input: Sender<Vec<u8>>,
    /// filled by another, so that neither side waits for the other to read.
    packets: Receiver<io::Result<Vec<u8>>>,
    last: u32,
    /// Requests without an answer yet.
    asked: HashSet<u32>,
    /// Answers that came before their turn.
    early: HashMap<u32, Reply>,
    extensions: HashSet<String>,
    broken: bool,
    written: Option<u64>,
}

/// Asked while the server is silent; an error ends the call.
type Idle<'a> = dyn FnMut() -> io::Result<()> + 'a;

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("extensions", &self.extensions)
            .field("broken", &self.broken)
            .finish_non_exhaustive()
    }
}

fn read_packet(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    from.read_exact(&mut length).map_err(|_| lost())?;
    let count = u32::from_be_bytes(length) as usize;
    if count == 0 || count > LONGEST {
        let is_text = length
            .iter()
            .all(|b| b.is_ascii_graphic() || b" \r\n\t".contains(b));
        return Err(if is_text {
            io::Error::new(
                ErrorKind::InvalidData,
                "The server sent text instead of files. A start file there, such as .bashrc, \
                 may print something at each sign-in.",
            )
        } else {
            nonsense()
        });
    }
    let mut packet = vec![0; count];
    from.read_exact(&mut packet).map_err(|_| lost())?;
    Ok(packet)
}

impl Client {
    /// Greets the server.
    pub fn new(
        mut input: impl Write + Send + 'static,
        output: impl Read + Send + 'static,
    ) -> io::Result<Self> {
        let (sender, packets) = channel();
        thread::Builder::new().name("sftp".into()).spawn(move || {
            let mut output = BufReader::with_capacity(2 * BLOCK, output);
            loop {
                let packet = read_packet(&mut output);
                let ends = packet.is_err();
                if sender.send(packet).is_err() || ends {
                    return;
                }
            }
        })?;
        let (requests, to_send) = channel::<Vec<u8>>();
        thread::Builder::new()
            .name("sftp-send".into())
            .spawn(move || {
                for packet in to_send {
                    if input
                        .write_all(&packet)
                        .and_then(|()| input.flush())
                        .is_err()
                    {
                        return;
                    }
                }
            })?;
        let mut client = Self {
            input: requests,
            packets,
            last: 0,
            asked: HashSet::new(),
            early: HashMap::new(),
            extensions: HashSet::new(),
            broken: false,
            written: None,
        };
        client.send(INIT, &Body::default().u32(3).0)?;
        let packet = client.packet(&mut || Ok(()))?;
        let mut fields = Fields(&packet);
        if fields.take(1)? != [VERSION] || fields.u32()? < 3 {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "The server's SFTP is too old for this program.",
            ));
        }
        while !fields.0.is_empty() {
            let name = String::from_utf8_lossy(fields.text()?).into_owned();
            fields.text()?;
            client.extensions.insert(name);
        }
        Ok(client)
    }

    /// Whether the connection is of no more use.
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    fn send(&mut self, kind: u8, body: &[u8]) -> io::Result<()> {
        if self.broken {
            return Err(lost());
        }
        let mut packet = Vec::with_capacity(body.len() + 5);
        packet.extend((body.len() as u32 + 1).to_be_bytes());
        packet.push(kind);
        packet.extend_from_slice(body);
        self.input.send(packet).map_err(|_| {
            self.broken = true;
            lost()
        })
    }

    fn packet(&mut self, idle: &mut Idle) -> io::Result<Vec<u8>> {
        if self.broken {
            return Err(lost());
        }
        let packet = loop {
            match self.packets.recv_timeout(SILENCE) {
                Ok(packet) => break packet,
                Err(RecvTimeoutError::Timeout) => idle()?,
                Err(RecvTimeoutError::Disconnected) => break Err(lost()),
            }
        };
        self.broken = packet.is_err();
        packet
    }

    /// Sends a request and gives its number.
    fn ask(&mut self, kind: u8, body: Body) -> io::Result<u32> {
        self.last = self.last.wrapping_add(1);
        let numbered = [&self.last.to_be_bytes()[..], &body.0].concat();
        self.send(kind, &numbered)?;
        self.asked.insert(self.last);
        Ok(self.last)
    }

    /// Waits for the answer to a request. A server may mix up their order.
    fn answer(&mut self, number: u32) -> io::Result<Reply> {
        self.answer_while(number, &mut || Ok(()))
    }

    fn answer_while(&mut self, number: u32, idle: &mut Idle) -> io::Result<Reply> {
        loop {
            if let Some(reply) = self.early.remove(&number) {
                return Ok(reply);
            }
            let packet = self.packet(idle)?;
            let head = (packet.first().copied(), packet.get(1..5));
            let (Some(kind), Some(from)) = head else {
                self.broken = true;
                return Err(nonsense());
            };
            let from = u32::from_be_bytes([from[0], from[1], from[2], from[3]]);
            if !self.asked.remove(&from) {
                self.broken = true;
                return Err(nonsense());
            }
            let body = packet[5..].to_vec();
            self.early.insert(from, Reply { kind, body });
        }
    }

    fn call(&mut self, kind: u8, body: Body) -> io::Result<Reply> {
        let number = self.ask(kind, body)?;
        self.answer(number)
    }

    fn call_done(&mut self, kind: u8, body: Body) -> io::Result<()> {
        self.call(kind, body)?.done()
    }

    fn open(&mut self, kind: u8, body: Body) -> io::Result<Vec<u8>> {
        let reply = self.call(kind, body)?;
        Ok(reply.expect(HANDLE)?.text()?.to_vec())
    }

    /// Takes the answers that nobody needs any more, and closes the file. A
    /// server that has gone silent is not waited for.
    fn give_up(&mut self, waiting: impl IntoIterator<Item = u32>, handle: &[u8]) {
        let until = Instant::now() + LAST_ANSWERS;
        let mut idle = || match Instant::now() < until {
            true => Ok(()),
            false => Err(lost()),
        };
        let closing = self.ask(CLOSE, Body::default().text(handle));
        for number in waiting.into_iter().chain(closing.ok()) {
            if self.answer_while(number, &mut idle).is_err() {
                self.broken = true;
                return;
            }
        }
    }

    fn one_name(&mut self, kind: u8, path: &[u8]) -> io::Result<Vec<u8>> {
        let reply = self.call(kind, Body::default().text(path))?;
        let mut fields = reply.expect(NAME)?;
        if fields.u32()? != 1 {
            return Err(nonsense());
        }
        Ok(fields.text()?.to_vec())
    }

    /// The whole path without links; for `.` the folder one starts in.
    pub fn real_path(&mut self, path: &[u8]) -> io::Result<Vec<u8>> {
        self.one_name(REALPATH, path)
    }

    /// Where a link leads, as it is written there.
    pub fn read_link(&mut self, path: &[u8]) -> io::Result<Vec<u8>> {
        self.one_name(READLINK, path)
    }

    /// What is at `path`, after following links.
    pub fn stat(&mut self, path: &[u8]) -> io::Result<Option<Attrs>> {
        let reply = self.call(STAT, Body::default().text(path))?;
        there(&reply)
    }

    /// The same, but for a link the link itself.
    pub fn stat_link(&mut self, path: &[u8]) -> io::Result<Option<Attrs>> {
        let reply = self.call(LSTAT, Body::default().text(path))?;
        there(&reply)
    }

    /// Reads a folder. Names that no file can have are left out: joined to a
    /// path they would lead elsewhere.
    pub fn list(
        &mut self,
        dir: &[u8],
        each: &mut dyn FnMut(Item) -> ControlFlow<()>,
    ) -> io::Result<()> {
        let handle = self.open(OPENDIR, Body::default().text(dir))?;
        let mut waiting = VecDeque::new();
        // Most folders end in the second answer, so more is asked for later.
        let mut ahead = 2;
        let result = loop {
            let mut step = || -> io::Result<ControlFlow<()>> {
                while waiting.len() < ahead {
                    waiting.push_back(self.ask(READDIR, Body::default().text(&handle))?);
                }
                ahead = PARTS_AHEAD;
                let Some(number) = waiting.pop_front() else {
                    return Ok(ControlFlow::Break(()));
                };
                let reply = self.answer(number)?;
                if reply.is_end() {
                    return Ok(ControlFlow::Break(()));
                }
                let mut items = items(&reply)?;
                self.follow_links(dir, &mut items)?;
                Ok(items.into_iter().try_for_each(&mut *each))
            };
            match step() {
                Ok(ControlFlow::Continue(())) => {}
                Ok(ControlFlow::Break(())) => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        self.give_up(waiting, &handle);
        result
    }

    fn follow_links(&mut self, dir: &[u8], items: &mut [Item]) -> io::Result<()> {
        let links = items.iter_mut().filter(|i| i.attrs.kind() == Kind::Link);
        let mut asked = Vec::new();
        for item in links {
            let path = join(dir, &item.name);
            asked.push((self.ask(STAT, Body::default().text(&path))?, item));
        }
        for (number, item) in asked {
            // One that leads nowhere, or where we may not look, is a link still.
            item.target = there(&self.answer(number)?).unwrap_or_default();
        }
        Ok(())
    }

    /// Reads a file from byte `from` to its end. While the server is silent
    /// `each` gets empty pieces, so that it can end this.
    pub fn read(&mut self, path: &[u8], from: u64, each: &mut Sink) -> io::Result<()> {
        let handle = self.open(OPEN, Body::default().text(path).u32(TO_READ).u32(0))?;
        let mut waiting = VecDeque::new();
        let result = self.read_open(&handle, from, each, &mut waiting);
        self.give_up(waiting, &handle);
        result
    }

    fn read_open(
        &mut self,
        handle: &[u8],
        from: u64,
        each: &mut Sink,
        waiting: &mut VecDeque<u32>,
    ) -> io::Result<()> {
        let reply = self.call(FSTAT, Body::default().text(handle))?;
        let size = there(&reply)?.and_then(|attrs| attrs.size).unwrap_or(0);
        let request =
            |at: u64, count: usize| Body::default().text(handle).u64(at).u32(count as u32);
        let (mut asked_to, mut at) = (from, from);
        loop {
            // The size may be wrong, as for all files in /proc, so past it
            // there is one request at a time until the server says "end".
            while waiting.is_empty() || (asked_to < size && waiting.len() < AHEAD) {
                waiting.push_back(self.ask(READ, request(asked_to, BLOCK))?);
                asked_to += BLOCK as u64;
            }
            let Some(number) = waiting.pop_front() else {
                return Ok(());
            };
            let mut reply = self.answer_while(number, &mut || each(&[]))?;
            let mut missing = BLOCK;
            loop {
                if reply.is_end() {
                    return Ok(());
                }
                let data = reply.expect(DATA)?.text()?;
                if data.is_empty() || data.len() > missing {
                    return Err(nonsense());
                }
                each(data)?;
                at += data.len() as u64;
                missing -= data.len();
                if missing == 0 {
                    break;
                }
                // A server may give less than asked for, not only at the end.
                let number = self.ask(READ, request(at, missing))?;
                reply = self.answer_while(number, &mut || each(&[]))?;
            }
        }
    }

    /// Writes a file and gives its size. `permissions` are for a new one; the
    /// server may take some away. When it fails, what was written stays, to go
    /// on with later, see [`Client::written`]. While the server is silent
    /// nothing is read `from` an empty buffer, so that it can end this.
    pub fn write(
        &mut self,
        path: &[u8],
        start: Start,
        permissions: Option<u32>,
        from: &mut dyn Read,
    ) -> io::Result<u64> {
        self.written = None;
        let (flags, mut at) = match start {
            Start::New => (TO_WRITE | CREATE | ONLY_NEW, 0),
            Start::Over => (TO_WRITE | CREATE | EMPTY, 0),
            Start::At(at) => (TO_WRITE, at),
        };
        let change = Change {
            permissions,
            ..Change::default()
        };
        let body = Body::default().text(path).u32(flags).change(&change);
        let handle = match self.open(OPEN, body) {
            Err(error) if start == Start::New => return Err(self.or_exists(error, path)),
            opened => opened?,
        };
        self.written = Some(at);
        let mut waiting = VecDeque::new();
        let mut result = self.write_open(&handle, &mut at, from, &mut waiting);
        if result.is_ok() {
            // Some servers tell only now that there was no room.
            result = self.call_done(CLOSE, Body::default().text(&handle));
        } else {
            self.give_up(waiting.into_iter().map(|(number, _)| number), &handle);
        }
        match result {
            Ok(()) => Ok(at),
            Err(error) if error.kind() == ErrorKind::Other => {
                let free = self.space(parent(path)).ok().flatten();
                Err(match free {
                    Some((free, _)) if free < BLOCK as u64 => {
                        io::Error::new(ErrorKind::StorageFull, "The server's disk is full.")
                    }
                    _ => error,
                })
            }
            Err(error) => Err(error),
        }
    }

    fn write_open(
        &mut self,
        handle: &[u8],
        at: &mut u64,
        from: &mut dyn Read,
        waiting: &mut VecDeque<(u32, usize)>,
    ) -> io::Result<()> {
        let mut block = Vec::with_capacity(BLOCK);
        loop {
            block.clear();
            let count = from.take(BLOCK as u64).read_to_end(&mut block)?;
            let enough = if count == 0 { 0 } else { AHEAD - 1 };
            while waiting.len() > enough {
                if let Some((number, count)) = waiting.pop_front() {
                    let mut idle = || from.read(&mut []).map(drop);
                    self.answer_while(number, &mut idle)?.done()?;
                    self.written = self.written.map(|at| at + count as u64);
                }
            }
            if count == 0 {
                return Ok(());
            }
            let body = Body::default().text(handle).u64(*at).text(&block);
            waiting.push_back((self.ask(WRITE, body)?, count));
            *at += count as u64;
        }
    }

    /// How many bytes from its start the server surely has of the file that
    /// was written last. `None` when it was not even opened.
    pub fn written(&self) -> Option<u64> {
        self.written
    }

    /// Waits until a file is on the server's disk, if the server can tell.
    pub fn sync(&mut self, path: &[u8]) -> io::Result<()> {
        if !self.extensions.contains(FSYNC) {
            return Ok(());
        }
        // Linux takes either, but the file may not be writable; Windows needs
        // one to write with.
        let mut done = Ok(());
        for access in [TO_READ, TO_WRITE] {
            let body = Body::default().text(path).u32(access).u32(0);
            done = self.open(OPEN, body).and_then(|handle| {
                let body = Body::default().text(FSYNC.as_bytes()).text(&handle);
                let done = self.call_done(EXTENDED, body);
                self.give_up([], &handle);
                done
            });
            if done.is_ok() {
                break;
            }
        }
        done
    }

    /// Changes what is at `path`; for a link, what it leads to.
    pub fn change(&mut self, path: &[u8], change: &Change) -> io::Result<()> {
        // In one request OpenSSH changes the owner last, and that takes away
        // permissions such as "set user ID".
        let owner = Change {
            owner: change.owner,
            ..Change::default()
        };
        let mut rest = *change;
        if change.owner.is_some() {
            self.call_done(SETSTAT, Body::default().text(path).change(&owner))?;
            rest.owner = None;
        }
        if rest == Change::default() {
            return Ok(());
        }
        self.call_done(SETSTAT, Body::default().text(path).change(&rest))
    }

    pub fn make_folder(&mut self, path: &[u8]) -> io::Result<()> {
        let made = self.call_done(MKDIR, Body::default().text(path).u32(0));
        made.map_err(|error| self.or_exists(error, path))
    }

    /// Removes a file, or a link and never what it leads to.
    pub fn remove_file(&mut self, path: &[u8]) -> io::Result<()> {
        self.call_done(REMOVE, Body::default().text(path))
    }

    pub fn remove_empty_folder(&mut self, path: &[u8]) -> io::Result<()> {
        let Err(error) = self.call_done(RMDIR, Body::default().text(path)) else {
            return Ok(());
        };
        let mut empty = true;
        if error.kind() == ErrorKind::Other {
            let _ = self.list(path, &mut |_| {
                empty = false;
                ControlFlow::Break(())
            });
        }
        Err(if empty {
            error
        } else {
            ErrorKind::DirectoryNotEmpty.into()
        })
    }

    /// Removes what is at `path`, a folder with all that is in it. Links go,
    /// and never what they lead to. Gives what could not be removed.
    pub fn delete(&mut self, path: &[u8], go_on: &mut GoOn) -> io::Result<Failed> {
        let mut failed = Failed::new();
        let mut done = 0;
        let Some(attrs) = self.stat_link(path)? else {
            return Ok(failed);
        };
        if attrs.kind() != Kind::Folder {
            if let Err(error) = self.remove_file(path) {
                self.note(&mut failed, path, error)?;
            }
            return Ok(failed);
        }
        let mut todo = vec![Todo::Item(path.to_vec(), attrs)];
        while let Some(next) = todo.pop() {
            let path = match next {
                Todo::Item(path, _) => path,
                Todo::Leave(path, _) => {
                    match self.remove_empty_folder(&path) {
                        Ok(()) => done += 1,
                        Err(error) if error.kind() == ErrorKind::NotFound => {}
                        // It keeps something that is told already.
                        Err(_) if failed.iter().any(|(kept, _)| is_in(kept, &path)) => {}
                        Err(error) => self.note(&mut failed, &path, error)?,
                    }
                    continue;
                }
            };
            let mut files = Vec::new();
            todo.push(Todo::Leave(path.clone(), None));
            let listed = self.list(&path, &mut |item| {
                let path = join(&path, &item.name);
                match item.attrs.kind() {
                    Kind::Folder => todo.push(Todo::Item(path, item.attrs)),
                    _ => files.push(path),
                }
                ControlFlow::Continue(())
            });
            if let Err(error) = listed {
                self.note(&mut failed, &path, error)?;
            }
            let files = files.into_iter().map(|path| {
                let body = Body::default().text(&path);
                (path, REMOVE, body)
            });
            self.many(files, &mut done, &mut failed, go_on)?;
        }
        Ok(failed)
    }

    /// Changes the permissions at `path`, and with `below` those of all that
    /// is in that folder. Links in it are left alone, as they have none.
    pub fn permit(
        &mut self,
        path: &[u8],
        modes: Modes,
        below: bool,
        go_on: &mut GoOn,
    ) -> io::Result<Failed> {
        let mut failed = Failed::new();
        let mut done = 0;
        let attrs = self.stat(path)?.ok_or(ErrorKind::NotFound)?;
        let is_link = self.stat_link(path)?.map(|a| a.kind()) == Some(Kind::Link);
        let set = |path: &[u8], mode: u32| {
            let change = Change {
                permissions: Some(mode),
                ..Change::default()
            };
            Body::default().text(path).change(&change)
        };
        // A new owner takes special permissions away.
        let change = |attrs: &Attrs, new: u32| {
            let old = attrs.permissions().unwrap_or(0);
            let owner = modes.owner_of(attrs);
            let again = owner.is_some() && new & SPECIAL != 0;
            Change {
                owner,
                permissions: (new != old || again).then_some(new),
                ..Change::default()
            }
        };
        if modes.has_owner() && attrs.owner.is_none() {
            return Err(io::Error::other(
                "The server does not tell who owns this, so it cannot be changed.",
            ));
        }
        if !below || is_link || attrs.kind() != Kind::Folder {
            let old = attrs.permissions().unwrap_or(0);
            let mut change = change(&attrs, modes.apply(old));
            if attrs.mode.is_none() && (modes.on | modes.off) != 0 {
                change.permissions = Some(modes.apply(old));
            }
            if change != Change::default()
                && let Err(error) = self.change(path, &change)
            {
                self.note(&mut failed, path, error)?;
            }
            return Ok(failed);
        }
        let mut todo = vec![Todo::Item(path.to_vec(), attrs)];
        while let Some(next) = todo.pop() {
            let (folder, attrs) = match next {
                Todo::Item(folder, attrs) => (folder, attrs),
                Todo::Leave(folder, Some(mode)) => {
                    if let Err(error) = self.call_done(SETSTAT, set(&folder, mode)) {
                        self.note(&mut failed, &folder, error)?;
                    }
                    continue;
                }
                Todo::Leave(..) => continue,
            };
            let old = attrs.permissions().unwrap_or(0);
            let new = match folder == path {
                true => modes.apply(old),
                false => modes.apply_below(old, true),
            };
            // What gives access comes before looking into it, and what takes
            // it away after that.
            let first = old | new;
            let change_first = change(&attrs, first);
            if change_first != Change::default()
                && let Err(error) = self.change(&folder, &change_first)
            {
                self.note(&mut failed, &folder, error)?;
                continue;
            }
            todo.push(Todo::Leave(folder.clone(), (first != new).then_some(new)));
            let mut files = Vec::new();
            let listed = self.list(&folder, &mut |item| {
                let path = join(&folder, &item.name);
                let old = item.attrs.permissions().unwrap_or(0);
                match item.attrs.kind() {
                    Kind::Folder => todo.push(Todo::Item(path, item.attrs)),
                    Kind::Link => {}
                    _ => {
                        let mut change = change(&item.attrs, modes.apply_below(old, false));
                        let special = change.permissions.is_some_and(|new| new & SPECIAL != 0);
                        if change.owner.is_some() && special {
                            // In one request the owner would be changed last.
                            let owner = Change {
                                permissions: None,
                                ..change
                            };
                            files.push((path.clone(), owner));
                            change.owner = None;
                        }
                        if change != Change::default() {
                            files.push((path, change));
                        }
                    }
                }
                ControlFlow::Continue(())
            });
            if let Err(error) = listed {
                self.note(&mut failed, &folder, error)?;
            }
            let files = files.into_iter().map(|(path, change)| {
                let body = Body::default().text(&path).change(&change);
                (path, SETSTAT, body)
            });
            done += 1;
            self.many(files, &mut done, &mut failed, go_on)?;
        }
        Ok(failed)
    }

    /// Keeps a failure to tell it later, unless it ends everything.
    fn note(&self, failed: &mut Failed, path: &[u8], error: io::Error) -> io::Result<()> {
        if self.broken {
            return Err(error);
        }
        failed.push((path.to_vec(), error));
        Ok(())
    }

    /// Sends one request for each file, many at once: a distant server would
    /// need minutes for a few thousand otherwise.
    fn many(
        &mut self,
        mut requests: impl Iterator<Item = (Vec<u8>, u8, Body)>,
        done: &mut u64,
        failed: &mut Failed,
        go_on: &mut GoOn,
    ) -> io::Result<()> {
        let mut waiting = VecDeque::new();
        let mut stopped = !go_on(*done);
        loop {
            while !stopped && waiting.len() < AHEAD {
                let Some((path, kind, body)) = requests.next() else {
                    break;
                };
                waiting.push_back((self.ask(kind, body)?, path));
            }
            let Some((number, path)) = waiting.pop_front() else {
                return match stopped {
                    true => Err(io::Error::new(ErrorKind::Interrupted, "Stopped.")),
                    false => Ok(()),
                };
            };
            match self.answer(number)?.done() {
                Ok(()) => *done += 1,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => self.note(failed, &path, error)?,
            }
            stopped |= !go_on(*done);
        }
    }

    /// Renames or moves. Without `replace` nothing may be at `to`.
    pub fn rename(&mut self, from: &[u8], to: &[u8], replace: bool) -> io::Result<()> {
        if replace && self.extensions.contains(POSIX_RENAME) {
            let body = Body::default().text(POSIX_RENAME.as_bytes());
            return self.call_done(EXTENDED, body.text(from).text(to));
        }
        // Not all servers refuse to replace, so ask first.
        if self.stat_link(to)?.is_none() {
            return self.rename_plain(from, to);
        }
        if !replace {
            return Err(ErrorKind::AlreadyExists.into());
        }
        let mut aside = Vec::new();
        for number in 1.. {
            aside = [to, format!(".old{number}").as_bytes()].concat();
            if self.stat_link(&aside)?.is_none() {
                break;
            }
        }
        self.rename_plain(to, &aside)?;
        let called = String::from_utf8_lossy(&aside).into_owned();
        if let Err(error) = self.rename_plain(from, to) {
            return Err(match self.rename_plain(&aside, to) {
                Ok(()) => error,
                Err(_) => io::Error::new(
                    error.kind(),
                    format!("{error} The old file is now called {called}."),
                ),
            });
        }
        self.remove_file(&aside).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("The new file is there, but the old one is, too, as {called}: {error}"),
            )
        })
    }

    fn rename_plain(&mut self, from: &[u8], to: &[u8]) -> io::Result<()> {
        self.call_done(RENAME, Body::default().text(from).text(to))
    }

    /// Puts the finished file `new` in the place of `target`, with the owner
    /// and the permissions that `target` has. When it cannot have them, `target`
    /// stays as it is. Neither may be a link: see [`Client::real_path`].
    pub fn replace(&mut self, new: &[u8], target: &[u8]) -> io::Result<()> {
        if let Some(old) = self.stat_link(target)? {
            let ours = self.stat_link(new)?.unwrap_or_default();
            // The owner goes first: changing it takes some permissions away.
            let owner = old.owner.filter(|_| old.owner != ours.owner);
            let steps = [
                (
                    owner.is_some(),
                    "owner",
                    Change {
                        owner,
                        ..Change::default()
                    },
                ),
                (
                    old.mode.is_some(),
                    "permissions",
                    Change {
                        permissions: old.permissions(),
                        ..Change::default()
                    },
                ),
            ];
            for (_, what, change) in steps.iter().filter(|(needed, ..)| *needed) {
                self.change(new, change).map_err(|error| {
                    let text =
                        format!("The file was not replaced, as its {what} would change: {error}");
                    io::Error::new(error.kind(), text)
                })?;
            }
        }
        self.rename(new, target, true)
    }

    /// The free and the whole space in bytes where `path` is. Not all servers
    /// tell.
    pub fn space(&mut self, path: &[u8]) -> io::Result<Option<(u64, u64)>> {
        if !self.extensions.contains(STATVFS) {
            return Ok(None);
        }
        let body = Body::default().text(STATVFS.as_bytes()).text(path);
        let reply = self.call(EXTENDED, body)?;
        let mut fields = reply.expect(EXTENDED_REPLY)?;
        let _block = fields.u64()?;
        let unit = fields.u64()?;
        let blocks = fields.u64()?;
        let _free_for_root = fields.u64()?;
        let free = fields.u64()?;
        Ok(Some((
            free.saturating_mul(unit),
            blocks.saturating_mul(unit),
        )))
    }

    /// Servers do not say that something is there already, only "failure".
    fn or_exists(&mut self, error: io::Error, path: &[u8]) -> io::Error {
        let unclear = error.kind() == ErrorKind::Other;
        if unclear && matches!(self.stat_link(path), Ok(Some(_))) {
            return ErrorKind::AlreadyExists.into();
        }
        error
    }
}

/// Whether `path` is somewhere below `folder`.
fn is_in(path: &[u8], folder: &[u8]) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with(b"/"))
}

/// The answer to a question for attributes.
fn there(reply: &Reply) -> io::Result<Option<Attrs>> {
    match reply.expect(ATTRS).and_then(|mut fields| fields.attrs()) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        attrs => attrs.map(Some),
    }
}

fn items(reply: &Reply) -> io::Result<Vec<Item>> {
    let mut fields = reply.expect(NAME)?;
    let mut items = Vec::new();
    for _ in 0..fields.u32()? {
        let name = fields.text()?.to_vec();
        let line = String::from_utf8_lossy(fields.text()?).into_owned();
        let mut attrs = fields.attrs()?;
        let usable =
            !matches!(&name[..], b"" | b"." | b"..") && !name.iter().any(|b| b"/\0".contains(b));
        if !usable {
            continue;
        }
        // The line is as from "ls -l": permissions, links, user, group.
        let words: Vec<&str> = line.split_whitespace().take(9).collect();
        let is_long = words.len() >= 8 && words[0].len() >= 10;
        if is_long && attrs.mode.is_none() {
            attrs.mode = match words[0].as_bytes()[0] {
                b'd' => Some(0o040_000),
                b'l' => Some(0o120_000),
                _ => None,
            };
        }
        let owner = is_long.then(|| (words[2].to_owned(), words[3].to_owned()));
        items.push(Item {
            name,
            attrs,
            owner,
            target: None,
        });
    }
    Ok(items)
}

#[cfg(test)]
#[path = "sftp_tests.rs"]
mod tests;
