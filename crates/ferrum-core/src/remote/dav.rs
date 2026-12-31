//! Files on WebDAV servers: what is asked of them over HTTP, and what their
//! answers mean. The requests themselves are made by the platform, see
//! [`Http`].

use std::io::{self, ErrorKind};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::panel::entry::{Attributes, Entry, EntryKind};
use crate::remote::device::{Contents, Sink};
use crate::remote::servers::shown_name;

/// What goes along with a request.
#[allow(missing_debug_implementations)]
pub enum Body<'a> {
    None,
    Text(&'a str),
    /// A file of this size.
    File(&'a mut dyn Contents, u64),
}

#[allow(missing_debug_implementations)]
pub struct Request<'a> {
    pub method: &'static str,
    /// The path as it is in an address, with a slash at its start.
    pub target: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Body<'a>,
}

/// The answer without its contents.
#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// What a refusal says, where that is wanted.
    pub text: Vec<u8>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        let named = |(known, _): &&(String, String)| known.eq_ignore_ascii_case(name);
        self.headers.iter().find(named).map(|(_, value)| &value[..])
    }
}

/// Makes requests to one server.
pub trait Http {
    /// Such as `https://nas:5006`.
    fn origin(&self) -> String;

    /// Gives `each` the contents of an answer that is no refusal. Follows no
    /// redirection, and signs in when that is asked for.
    fn send(
        &self,
        request: &mut Request,
        each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
    ) -> io::Result<Reply>;
}

/// What a server tells of an item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// As in an address, but decoded, and without a slash at the end.
    pub path: Vec<u8>,
    /// Of the item itself; most servers give none.
    pub status: Option<u16>,
    pub props: Props,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Props {
    pub is_folder: bool,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub available: Option<u64>,
    pub used: Option<u64>,
}

impl Found {
    fn name(&self) -> &[u8] {
        self.path.rsplit(|&b| b == b'/').next().unwrap_or_default()
    }

    fn entry(&self, name: &[u8]) -> Entry {
        let kind = match self.props.is_folder {
            true => EntryKind::Directory,
            false => EntryKind::File,
        };
        let size = self.props.size.filter(|_| !self.props.is_folder);
        let attributes = Attributes {
            hidden: name.starts_with(b"."),
            ..Attributes::default()
        };
        let modified = self.props.modified;
        let name = shown_name(name).into();
        Entry::new(name, kind, size.unwrap_or(0), modified, attributes).exact()
    }
}

/// No list of files is longer than this.
const LONGEST: usize = 512 << 20;

const ITEM: &str = "<resourcetype/><getcontentlength/><getlastmodified/>";
const SPACE: &str = "<quota-available-bytes/><quota-used-bytes/>";

/// A path on the server as it is in an address.
pub fn encoded(path: &[u8], is_folder: bool) -> String {
    let mut target = String::new();
    for part in path.split(|&b| b == b'/').filter(|part| !part.is_empty()) {
        target.push('/');
        for &byte in part {
            match byte {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    target.push(char::from(byte));
                }
                _ => target.push_str(&format!("%{byte:02X}")),
            }
        }
    }
    if is_folder || target.is_empty() {
        target.push('/');
    }
    target
}

/// Undoes the percent signs of an address.
pub fn decoded(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let (mut out, mut at) = (Vec::new(), 0);
    while let Some(&byte) = bytes.get(at) {
        let code = text
            .get(at + 1..at + 3)
            .filter(|code| byte == b'%' && code.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|code| u8::from_str_radix(code, 16).ok());
        out.push(code.unwrap_or(byte));
        at += if code.is_some() { 3 } else { 1 };
    }
    out
}

/// What a name and a password look like in a request.
pub fn basic(user: &str, password: &str) -> String {
    format!("Basic {}", base64(format!("{user}:{password}").as_bytes()))
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for group in bytes.chunks(3) {
        let byte = |at: usize| u32::from(group.get(at).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for at in 0..4 {
            text.push(match at <= group.len() {
                true => char::from(LETTERS[(bits >> (18 - 6 * at) & 63) as usize]),
                false => '=',
            });
        }
    }
    text
}

/// Why a server refused something.
pub fn refusal(status: u16) -> io::Error {
    let (kind, text) = match status {
        401 => (
            ErrorKind::PermissionDenied,
            "The server does not accept the user and password.",
        ),
        403 => (
            ErrorKind::PermissionDenied,
            "The server does not allow this.",
        ),
        404 | 410 => return ErrorKind::NotFound.into(),
        405 | 501 => (
            ErrorKind::Unsupported,
            "The server does not offer this here.",
        ),
        409 => (ErrorKind::NotFound, "The folder is not on the server."),
        412 => return ErrorKind::AlreadyExists.into(),
        413 => (
            ErrorKind::FileTooLarge,
            "The file is larger than the server allows.",
        ),
        423 => (
            ErrorKind::ResourceBusy,
            "Another program has locked it on the server.",
        ),
        429 | 503 => (
            ErrorKind::ResourceBusy,
            "The server is busy. Try again later.",
        ),
        507 => (
            ErrorKind::StorageFull,
            "There is no space left on the server.",
        ),
        _ => {
            let text = format!("The server answers with error {status}.");
            return io::Error::other(text);
        }
    };
    io::Error::new(kind, text)
}

fn check(reply: &Reply) -> io::Result<()> {
    match reply.status {
        200..300 => Ok(()),
        status => Err(refusal(status)),
    }
}

fn trimmed(path: &[u8]) -> &[u8] {
    let end = path.iter().rposition(|&b| b != b'/');
    &path[..end.map_or(0, |end| end + 1)]
}

#[allow(missing_debug_implementations)]
pub struct Client<'a>(pub &'a dyn Http);

impl Client<'_> {
    fn simple(&self, method: &'static str, target: String) -> io::Result<(Reply, Vec<u8>)> {
        self.with(method, target, Vec::new(), Body::None)
    }

    fn with(
        &self,
        method: &'static str,
        target: String,
        headers: Vec<(&'static str, String)>,
        body: Body,
    ) -> io::Result<(Reply, Vec<u8>)> {
        let mut request = Request {
            method,
            target,
            headers,
            body,
        };
        let mut answer = Vec::new();
        let reply = self.0.send(&mut request, &mut |_, piece| {
            if answer.len() + piece.len() > LONGEST {
                return Err(io::Error::other("The answer of the server is too long."));
            }
            answer.extend_from_slice(piece);
            Ok(())
        })?;
        Ok((reply, answer))
    }

    fn ask(&self, target: String, depth: u8, props: &str) -> io::Result<(Reply, Vec<u8>)> {
        let text = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
             <propfind xmlns=\"DAV:\"><prop>{props}</prop></propfind>"
        );
        let headers = vec![
            ("Depth", depth.to_string()),
            ("Content-Type", "application/xml; charset=utf-8".to_owned()),
        ];
        self.with("PROPFIND", target, headers, Body::Text(&text))
    }

    /// What is in a folder.
    pub fn list(&self, folder: &[u8]) -> io::Result<Vec<Entry>> {
        let (reply, answer) = self.ask(encoded(folder, true), 1, ITEM)?;
        if let Some(there) = elsewhere(&reply) {
            return Err(moved(there));
        }
        check(&reply)?;
        if reply.status != 207 {
            return Err(no_dav());
        }
        let mut found = multistatus(&answer)?;
        // The folder is in its own list. Behind a proxy it may have another
        // path than here; then it is the one above the others.
        let own = match found.iter().any(|item| item.path == trimmed(folder)) {
            true => trimmed(folder).to_vec(),
            false => {
                let shortest = found.iter().min_by_key(|item| item.path.len());
                shortest.map(|item| item.path.clone()).unwrap_or_default()
            }
        };
        found.retain(|item| item.path != own && item.status.is_none_or(|s| s < 300));
        let entries = found.iter().filter_map(|item| {
            let name = item.name();
            let usable = !matches!(name, b"" | b"." | b"..") && !name.contains(&0);
            usable.then(|| item.entry(name))
        });
        Ok(entries.collect())
    }

    /// Looks up an item. `None` when it is not there.
    fn find(&self, path: &[u8], props: &str) -> io::Result<Option<Found>> {
        let (mut reply, mut answer) = self.ask(encoded(path, false), 0, props)?;
        // For folders some servers want the slash at the end.
        if elsewhere(&reply).is_some_and(|there| there.ends_with('/')) {
            (reply, answer) = self.ask(encoded(path, true), 0, props)?;
        }
        if let Some(there) = elsewhere(&reply) {
            return Err(moved(there));
        }
        match check(&reply) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
            Ok(()) if reply.status != 207 => return Err(no_dav()),
            Ok(()) => {}
        }
        let found = multistatus(&answer)?.into_iter().next();
        Ok(found.filter(|item| item.status.is_none_or(|status| status < 300)))
    }

    pub fn stat(&self, path: &[u8]) -> io::Result<Option<Entry>> {
        let name = trimmed(path).rsplit(|&b| b == b'/').next();
        let found = self.find(path, ITEM)?;
        Ok(found.map(|item| item.entry(name.unwrap_or_default())))
    }

    fn target(&self, path: &[u8]) -> io::Result<(String, bool)> {
        let there = self.find(path, ITEM)?.ok_or(ErrorKind::NotFound)?;
        let is_folder = there.props.is_folder;
        Ok((encoded(path, is_folder), is_folder))
    }

    /// Reads a file without its first `from` bytes. `tag` tells whether it is
    /// still the same file when this is done again.
    pub fn read(
        &self,
        path: &[u8],
        from: u64,
        tag: &mut Option<String>,
        each: &mut Sink,
    ) -> io::Result<()> {
        self.read_target(encoded(path, false), from, tag, each)
    }

    pub(crate) fn read_target(
        &self,
        target: String,
        from: u64,
        tag: &mut Option<String>,
        each: &mut Sink,
    ) -> io::Result<()> {
        let mut headers = vec![("Accept-Encoding", "identity".to_owned())];
        if from > 0 {
            headers.push(("Range", format!("bytes={from}-")));
        }
        let mut request = Request {
            method: "GET",
            target,
            headers,
            body: Body::None,
        };
        let mut skip = None;
        let mut come = 0u64;
        let reply = self.0.send(&mut request, &mut |reply, piece| {
            let skip = match &mut skip {
                Some(skip) => skip,
                none => none.insert(first(reply, from, tag)?),
            };
            come += piece.len() as u64;
            let skipped = (*skip).min(piece.len() as u64);
            *skip -= skipped;
            match &piece[skipped as usize..] {
                [] => Ok(()),
                piece => each(piece),
            }
        })?;
        if reply.status == 416 && from > 0 {
            // Nothing is left to read.
            return Ok(());
        }
        if let Some(there) = elsewhere(&reply) {
            return Err(moved(there));
        }
        check(&reply)?;
        let length = reply.header("Content-Length").and_then(|l| l.parse().ok());
        if length.is_some_and(|length: u64| length != come) {
            let text = "The connection was lost.";
            return Err(io::Error::new(ErrorKind::ConnectionAborted, text));
        }
        Ok(())
    }

    /// Writes a file; a `new` one must not be there yet.
    pub fn write(
        &self,
        path: &[u8],
        size: u64,
        modified: Option<SystemTime>,
        new: bool,
        from: &mut dyn Contents,
    ) -> io::Result<()> {
        let mut headers = vec![("Content-Type", "application/octet-stream".to_owned())];
        if new {
            headers.push(("If-None-Match", "*".to_owned()));
        }
        // Not in the standard, but known to several servers.
        if let Some(Ok(age)) = modified.map(|time| time.duration_since(UNIX_EPOCH)) {
            headers.push(("X-OC-Mtime", age.as_secs().to_string()));
        }
        let body = Body::File(from, size);
        let (reply, _) = self.with("PUT", encoded(path, false), headers, body)?;
        check(&reply)
    }

    pub fn make_folder(&self, path: &[u8]) -> io::Result<()> {
        let (reply, _) = self.simple("MKCOL", encoded(path, true))?;
        match reply.status {
            405 => Err(ErrorKind::AlreadyExists.into()),
            _ => check(&reply),
        }
    }

    /// Deletes an item with all that is in it. Gives what is still there.
    pub fn delete(&self, path: &[u8]) -> io::Result<Vec<(Vec<u8>, io::Error)>> {
        let (target, _) = self.target(path)?;
        let (reply, answer) = self.simple("DELETE", target)?;
        check(&reply)?;
        if reply.status != 207 {
            return Ok(Vec::new());
        }
        let failed = multistatus(&answer)?.into_iter().filter_map(|item| {
            let status = item.status.filter(|status| *status >= 300)?;
            Some((item.path, refusal(status)))
        });
        Ok(failed.collect())
    }

    /// The same, but of folders only empty ones.
    pub fn remove(&self, path: &[u8]) -> io::Result<()> {
        let (target, is_folder) = self.target(path)?;
        if is_folder && !self.list(path)?.is_empty() {
            return Err(ErrorKind::DirectoryNotEmpty.into());
        }
        let (reply, _) = self.simple("DELETE", target)?;
        check(&reply)
    }

    /// Copies a file on the server, over what is at `to`. `Unsupported` when it
    /// cannot do that.
    pub fn copy(&self, path: &[u8], to: &[u8]) -> io::Result<()> {
        let headers = vec![
            (
                "Destination",
                format!("{}{}", self.0.origin(), encoded(to, false)),
            ),
            ("Overwrite", "T".to_owned()),
            ("Depth", "0".to_owned()),
        ];
        let (reply, _) = self.with("COPY", encoded(path, false), headers, Body::None)?;
        match reply.status {
            405 | 501 => Err(ErrorKind::Unsupported.into()),
            207 => Err(io::Error::other("The server could not copy it.")),
            _ => check(&reply),
        }
    }

    /// Renames or moves an item. With `replace` a file at `to` goes.
    pub fn rename(&self, path: &[u8], to: &[u8], replace: bool) -> io::Result<()> {
        let (target, is_folder) = self.target(path)?;
        if replace && self.find(to, ITEM)?.is_some_and(|old| old.props.is_folder) {
            // The server would delete it with all that is in it.
            return Err(ErrorKind::IsADirectory.into());
        }
        let overwrite = if replace { "T" } else { "F" };
        let headers = vec![
            (
                "Destination",
                format!("{}{}", self.0.origin(), encoded(to, is_folder)),
            ),
            ("Overwrite", overwrite.to_owned()),
        ];
        let (reply, _) = self.with("MOVE", target, headers, Body::None)?;
        if reply.status == 207 {
            return Err(io::Error::other("The server moved only a part of it."));
        }
        check(&reply)
    }

    /// The free and the whole space for what is in a folder.
    pub fn space(&self, folder: &[u8]) -> io::Result<Option<(u64, u64)>> {
        let props = self.find(folder, SPACE)?.unwrap_or_default().props;
        let both = props.available.zip(props.used);
        Ok(both.and_then(|(free, used)| Some((free, free.checked_add(used)?))))
    }
}

/// How much of an answer is before what was asked for.
fn first(reply: &Reply, from: u64, tag: &mut Option<String>) -> io::Result<u64> {
    let now = reply.header("ETag").map(str::to_owned);
    if from > 0 && tag.is_some() && now.is_some() && *tag != now {
        return Err(io::Error::other(
            "The file on the server was changed while it was read.",
        ));
    }
    *tag = now;
    if reply.status != 206 {
        return Ok(from);
    }
    let range = reply.header("Content-Range").unwrap_or_default();
    match range.strip_prefix(&format!("bytes {from}-")) {
        Some(_) => Ok(0),
        None => Err(io::Error::other(
            "The server sent another part of the file than the one asked for.",
        )),
    }
}

fn elsewhere(reply: &Reply) -> Option<&str> {
    let is_redirection = matches!(reply.status, 301 | 302 | 303 | 307 | 308);
    is_redirection.then(|| reply.header("Location").unwrap_or("another address"))
}

fn moved(there: &str) -> io::Error {
    io::Error::other(format!("The server sends on to {there}. Use that address."))
}

fn no_dav() -> io::Error {
    io::Error::new(
        ErrorKind::Unsupported,
        "The server answers, but not with WebDAV.",
    )
}

/// A date such as `Sun, 06 Nov 1994 08:49:37 GMT`.
pub(crate) fn date(text: &str) -> Option<SystemTime> {
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let mut words = text.split_once(',')?.1.split_whitespace();
    let day: i64 = words.next()?.parse().ok()?;
    let month = words.next().filter(|month| month.len() == 3)?;
    let month = MONTHS.find(month).filter(|at| at % 3 == 0)? as i64 / 3 + 1;
    let year: i64 = words.next()?.parse().ok()?;
    let mut clock = words
        .next()?
        .split(':')
        .map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    if !(1..=31).contains(&day) || !(1601..10_000).contains(&year) {
        return None;
    }
    // Years that begin in March, so that a leap day is their last.
    let year = if month <= 2 { year - 1 } else { year };
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = 365 * year + year / 4 - year / 100 + year / 400 + of_year - 719_468;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    match u64::try_from(seconds) {
        Ok(after) => UNIX_EPOCH.checked_add(Duration::from_secs(after)),
        Err(_) => UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs())),
    }
}

/// The path in an address, which may be a whole one.
fn path_of(href: &str) -> Vec<u8> {
    let href = href.trim();
    let path = match href.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("", |at| &rest[at..]),
        None => href,
    };
    // A slash that is a part of a name would make another path of it.
    let parts = path.split('/').map(|part| {
        let mut part = decoded(part);
        if part.contains(&b'/') {
            part.clear();
        }
        part
    });
    trimmed(&parts.collect::<Vec<_>>().join(&b'/')).to_vec()
}

struct Element {
    /// Without its prefix; empty when it is not from WebDAV itself.
    name: String,
    /// The prefix and whether it stands for WebDAV.
    spaces: Vec<(String, bool)>,
}

pub(crate) fn garbled() -> io::Error {
    io::Error::new(
        ErrorKind::Unsupported,
        "The answer of the server cannot be read.",
    )
}

/// Reads the answer with what is known of several items.
pub fn multistatus(answer: &[u8]) -> io::Result<Vec<Found>> {
    let text = std::str::from_utf8(answer).map_err(|_| garbled())?;
    let mut rest = text.trim_start_matches('\u{feff}');
    let mut open: Vec<Element> = Vec::new();
    let mut found: Vec<Found> = Vec::new();
    let (mut said, mut props, mut status) = (String::new(), Props::default(), None);
    let mut is_multistatus = false;
    while let Some(at) = rest.find('<') {
        plain(&rest[..at], &mut said);
        rest = &rest[at..];
        let skipped = [("<!--", "-->"), ("<?", "?>"), ("<![CDATA[", "]]>")];
        if let Some((start, end)) = skipped.iter().find(|(start, _)| rest.starts_with(start)) {
            let length = rest[start.len()..].find(end).ok_or_else(garbled)?;
            if start.ends_with('[') {
                said.push_str(&rest[start.len()..start.len() + length]);
            }
            rest = &rest[start.len() + length + end.len()..];
            continue;
        }
        if rest.starts_with("<!") {
            return Err(garbled());
        }
        let tag = Tag::read(&mut rest).ok_or_else(garbled)?;
        if !tag.closes {
            if open.len() > 100 {
                return Err(garbled());
            }
            let name = tag.name_in(&open);
            match &name[..] {
                "multistatus" if open.is_empty() => is_multistatus = true,
                "response" => found.push(Found::default()),
                "propstat" => (props, status) = (Props::default(), None),
                "collection" if parent(&open, 0) == "resourcetype" => props.is_folder = true,
                _ => {}
            }
            said.clear();
            open.push(Element {
                name,
                spaces: tag.spaces,
            });
        }
        if tag.closes || tag.is_empty {
            let closed = open.pop().ok_or_else(garbled)?;
            let above = parent(&open, 0);
            let number = || said.trim().parse().ok();
            match (&closed.name[..], above) {
                ("href", "response") => {
                    if let Some(item) = found.last_mut() {
                        item.path = path_of(&said);
                    }
                }
                ("status", "propstat") => status = code(&said),
                ("status", "response") => {
                    if let Some(item) = found.last_mut() {
                        item.status = code(&said);
                    }
                }
                ("propstat", _) => {
                    let known = status.is_none_or(|status| (200..300).contains(&status));
                    if let Some(item) = found.last_mut().filter(|_| known) {
                        item.props = std::mem::take(&mut props);
                    }
                }
                ("getcontentlength", "prop") => props.size = number(),
                ("getlastmodified", "prop") => props.modified = date(&said),
                ("quota-available-bytes", "prop") => props.available = number(),
                ("quota-used-bytes", "prop") => props.used = number(),
                _ => {}
            }
            said.clear();
        }
    }
    match is_multistatus && open.is_empty() {
        true => Ok(found),
        false => Err(garbled()),
    }
}

fn parent(open: &[Element], up: usize) -> &str {
    let above = open.len().checked_sub(up + 1).and_then(|at| open.get(at));
    above.map_or("", |element| &element.name)
}

/// The number in `HTTP/1.1 200 OK`.
fn code(status: &str) -> Option<u16> {
    status.split_whitespace().nth(1)?.parse().ok()
}

/// Adds text to `said`, with the characters that stand behind an `&`.
pub(crate) fn plain(mut text: &str, said: &mut String) {
    while let Some(at) = text.find('&') {
        said.push_str(&text[..at]);
        text = &text[at..];
        let end = text.find(';').filter(|end| *end < 12);
        let known = end.and_then(|end| match &text[1..end] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            code => {
                let number = code.strip_prefix('#')?;
                let number = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16),
                    None => number.parse(),
                };
                char::from_u32(number.ok()?)
            }
        });
        match (known, end) {
            (Some(known), Some(end)) => {
                said.push(known);
                text = &text[end + 1..];
            }
            _ => {
                said.push('&');
                text = &text[1..];
            }
        }
    }
    said.push_str(text);
}

pub(crate) struct Tag<'a> {
    pub(crate) name: &'a str,
    spaces: Vec<(String, bool)>,
    /// Whether it is the end of an element, or all of an empty one.
    pub(crate) closes: bool,
    pub(crate) is_empty: bool,
}

impl<'a> Tag<'a> {
    /// Reads from the `<` to behind the `>`.
    pub(crate) fn read(rest: &mut &'a str) -> Option<Self> {
        let mut quote = None;
        let end = rest.char_indices().find(|&(_, c)| {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(open), c) if open == c => quote = None,
                (None, '>') => return true,
                _ => {}
            }
            false
        });
        let end = end?.0;
        let inner = &rest[1..end];
        *rest = &rest[end + 1..];
        let closes = inner.starts_with('/');
        let is_empty = !closes && inner.ends_with('/');
        let inner = inner.trim_matches('/').trim_end();
        let name_end = inner.find(char::is_whitespace).unwrap_or(inner.len());
        let (name, mut words) = inner.split_at(name_end);
        let mut spaces = Vec::new();
        while let Some((key, value)) = words.split_once('=') {
            let value = value.trim_start();
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            let (value, after) = value[1..].split_once(quote)?;
            words = after;
            let key = key.trim();
            let prefix = match key.strip_prefix("xmlns:") {
                None if key == "xmlns" => "",
                Some(prefix) => prefix,
                None => continue,
            };
            spaces.push((prefix.to_owned(), value == "DAV:"));
        }
        (!name.is_empty()).then_some(Self {
            name,
            spaces,
            closes,
            is_empty,
        })
    }

    fn name_in(&self, open: &[Element]) -> String {
        let (prefix, name) = self.name.split_once(':').unwrap_or(("", self.name));
        let above = open.iter().rev().flat_map(|element| &element.spaces);
        let known = self.spaces.iter().chain(above);
        let is_dav = known
            .into_iter()
            .find(|(known, _)| known == prefix)
            .is_some_and(|(_, is_dav)| *is_dav);
        match is_dav {
            true => name.to_owned(),
            false => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Gives prepared answers, and remembers what was asked.
    #[derive(Default)]
    struct Prepared {
        answers: RefCell<Vec<(u16, &'static str, String)>>,
        asked: RefCell<Vec<String>>,
    }

    impl Prepared {
        fn new(answers: &[(u16, &'static str, &str)]) -> Self {
            let mut answers: Vec<_> = answers
                .iter()
                .map(|(status, headers, text)| (*status, *headers, (*text).to_owned()))
                .collect();
            answers.reverse();
            Self {
                answers: RefCell::new(answers),
                ..Self::default()
            }
        }
    }

    impl Http for Prepared {
        fn origin(&self) -> String {
            "https://nas:5006".to_owned()
        }

        fn send(
            &self,
            request: &mut Request,
            each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
        ) -> io::Result<Reply> {
            let mut asked = format!("{} {}", request.method, request.target);
            for (name, value) in &request.headers {
                if !name.starts_with("Content") && !name.starts_with("Accept") {
                    asked.push_str(&format!(" {name}={value}"));
                }
            }
            if let Body::File(from, size) = &mut request.body {
                let mut text = String::new();
                from.read_to_string(&mut text)?;
                asked.push_str(&format!(" {size}:{text}"));
            }
            self.asked.borrow_mut().push(asked);
            let (status, headers, text) = self.answers.borrow_mut().pop().expect("an answer");
            let headers = headers.split('|').filter_map(|h| h.split_once('='));
            let reply = Reply {
                status,
                headers: headers.map(|(n, v)| (n.into(), v.into())).collect(),
                ..Reply::default()
            };
            if status < 300 {
                for piece in text.as_bytes().chunks(4) {
                    each(&reply, piece)?;
                }
            }
            Ok(reply)
        }
    }

    const FILE: &str =
        "<multistatus xmlns='DAV:'><response><href>/x</href></response></multistatus>";
    const FOLDER: &str = "<multistatus xmlns='DAV:'><response><href>/x/</href><propstat><prop>\
                          <resourcetype><collection/></resourcetype></prop>\
                          <status>HTTP/1.1 200 OK</status></propstat></response></multistatus>";

    fn names(entries: &[Entry]) -> Vec<String> {
        let name = |e: &Entry| e.name().to_string_lossy().into_owned();
        entries.iter().map(name).collect()
    }

    #[test]
    fn addresses_keep_every_name() {
        let name = "/a b/Übung 100%/x#y?.txt".as_bytes();
        let target = encoded(name, false);
        assert_eq!(target, "/a%20b/%C3%9Cbung%20100%25/x%23y%3F.txt");
        assert_eq!(decoded(&target), name);
        assert_eq!(encoded(b"/", false), "/");
        assert_eq!(encoded(b"/a//b/", true), "/a/b/");
        assert_eq!(decoded("%zz%4"), b"%zz%4");
        assert_eq!(decoded("%é"), "%é".as_bytes());
        assert_eq!(path_of("https://nas/a%2Fb/c%20d/"), b"//c d");
    }

    #[test]
    fn dates_and_passwords_are_as_in_the_standard() {
        let seconds = |text| {
            let time = date(text)?;
            time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
        };
        assert_eq!(seconds("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(
            seconds("Thu, 29 Feb 2024 00:00:00 GMT"),
            Some(1_709_164_800)
        );
        assert_eq!(seconds("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        for bad in [
            "",
            "yesterday",
            "Sun, 06 Nob 1994 08:49:37 GMT",
            "Sun, 6 Nov",
        ] {
            assert_eq!(date(bad), None, "{bad}");
        }
        assert_eq!(
            basic("Aladdin", "open sesame"),
            "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="
        );
        assert_eq!(basic("a", "bc"), "Basic YTpiYw==");
        assert_eq!(basic("ab", "c"), "Basic YWI6Yw==");
        assert_eq!(basic("a", "b"), "Basic YTpi");
    }

    #[test]
    fn a_folder_is_listed_without_itself() {
        let answer = "<?xml version=\"1.0\"?><!-- x --><D:multistatus xmlns:D=\"DAV:\" \
            xmlns:o='other'><D:response><D:href>/dav/my%20files/</D:href><D:propstat><D:prop>\
            <D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK\
            </D:status></D:propstat></D:response>\
            <D:response><D:href>https://nas/dav/my%20files/a&amp;b.txt</D:href><D:propstat>\
            <D:prop><o:getcontentlength>9</o:getcontentlength><D:getcontentlength>42\
            </D:getcontentlength><D:getlastmodified>Sun, 06 Nov 1994 08:49:37 GMT\
            </D:getlastmodified><D:owner><D:href>/me</D:href></D:owner><D:resourcetype/></D:prop>\
            <D:status>HTTP/1.1 200 OK</D:status></D:propstat><D:propstat><D:prop>\
            <D:getcontentlength/></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat>\
            </D:response>\
            <D:response><D:href>/dav/my%20files/.sub</D:href><D:propstat><D:prop>\
            <D:resourcetype><D:collection/></D:resourcetype></D:prop>\
            <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\
            <D:response><D:href>/dav/my%20files/..</D:href></D:response></D:multistatus>";
        let http = Prepared::new(&[(207, "", answer)]);
        let entries = Client(&http).list(b"/dav/my files").unwrap();
        assert_eq!(names(&entries), ["a&b.txt", ".sub"]);
        assert!(entries[0].size() == 42 && !entries[0].is_dir());
        assert!(entries[0].modified().is_some());
        assert!(entries[1].is_dir() && entries[1].attributes().hidden);
        assert_eq!(*http.asked.borrow(), ["PROPFIND /dav/my%20files/ Depth=1"]);

        // Behind a proxy that calls it something else.
        let http = Prepared::new(&[(207, "", answer)]);
        assert_eq!(Client(&http).list(b"/").unwrap().len(), 2);
    }

    #[test]
    fn what_is_no_list_is_an_error() {
        let whole = FOLDER.as_bytes();
        assert_eq!(multistatus(whole).unwrap().len(), 1);
        for end in 0..whole.len() {
            assert!(multistatus(&whole[..end]).is_err(), "{end}");
        }
        for bad in [
            "<html><body></body></html>",
            "<!DOCTYPE x [<!ENTITY a 'b'>]><multistatus xmlns='DAV:'/>",
            "<multistatus/>",
            "</a>",
            "<a b=c/>",
        ] {
            assert!(multistatus(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(multistatus("<a>".repeat(200).as_bytes()).is_err());
        assert!(
            multistatus(b"<multistatus xmlns='DAV:'/>")
                .unwrap()
                .is_empty()
        );
        let http = Prepared::new(&[
            (200, "", "<html></html>"),
            (302, "Location=https://nas/login", ""),
            (404, "", ""),
        ]);
        let error = |path: &[u8]| Client(&http).list(path).unwrap_err();
        assert_eq!(error(b"/").kind(), ErrorKind::Unsupported);
        assert!(error(b"/").to_string().contains("https://nas/login"));
        assert_eq!(error(b"/").kind(), ErrorKind::NotFound);
    }

    #[test]
    fn a_folder_is_found_with_a_slash_if_need_be() {
        let http = Prepared::new(&[
            (301, "Location=http://nas/x/", ""),
            (207, "", FOLDER),
            (404, "", ""),
        ]);
        assert!(Client(&http).stat(b"/x").unwrap().unwrap().is_dir());
        assert_eq!(
            *http.asked.borrow(),
            ["PROPFIND /x Depth=0", "PROPFIND /x/ Depth=0"]
        );
        assert!(Client(&http).stat(b"/x").unwrap().is_none());
    }

    #[test]
    fn reading_goes_on_where_it_was() {
        let http = Prepared::new(&[
            (
                206,
                "Content-Range=bytes 3-9/10|ETag=a|Content-Length=7",
                "3456789",
            ),
            (200, "ETag=a", "0123456789"),
            (206, "Content-Range=bytes 0-9/10", "0123456789"),
            (206, "Content-Range=bytes 3-9/10|ETag=b", "3456789"),
            (416, "", ""),
            (200, "Content-Length=10", "012"),
        ]);
        let mut tag = None;
        let mut read = |from: u64| {
            let mut text = Vec::new();
            let result = Client(&http).read(b"/x", from, &mut tag, &mut |piece| {
                text.extend_from_slice(piece);
                Ok(())
            });
            result.map(|()| String::from_utf8(text).unwrap())
        };
        assert_eq!(read(3).unwrap(), "3456789");
        assert_eq!(read(3).unwrap(), "3456789", "from a server without ranges");
        assert!(read(3).is_err(), "another part");
        assert_eq!(read(3).unwrap(), "3456789", "no tag before");
        assert_eq!(read(10).unwrap(), "");
        assert_eq!(read(0).unwrap_err().kind(), ErrorKind::ConnectionAborted);
        let http = Prepared::new(&[(206, "Content-Range=bytes 3-9/10|ETag=b", "3456789")]);
        let mut tag = Some("a".to_owned());
        let read = Client(&http).read(b"/x", 3, &mut tag, &mut |_| Ok(()));
        assert!(read.unwrap_err().to_string().contains("changed"));
    }

    #[test]
    fn nothing_is_replaced_by_mistake() {
        let http = Prepared::new(&[
            (412, "", ""),
            (207, "", FILE),
            (412, "", ""),
            (207, "", FILE),
            (207, "", FOLDER),
            (207, "", FOLDER),
            (207, "", FOLDER),
            (405, "", ""),
        ]);
        let client = Client(&http);
        let mut from = io::Cursor::new(b"abc".to_vec());
        let time = Some(UNIX_EPOCH + Duration::from_secs(5));
        let kind = |result: io::Result<()>| result.unwrap_err().kind();
        let written = client.write(b"/x", 3, time, true, &mut from);
        assert_eq!(kind(written), ErrorKind::AlreadyExists);
        let renamed = client.rename(b"/x", b"/y z", false);
        assert_eq!(kind(renamed), ErrorKind::AlreadyExists);
        assert_eq!(
            kind(client.rename(b"/x", b"/f", true)),
            ErrorKind::IsADirectory
        );
        // The list has only the folder itself, so it is empty.
        assert_eq!(kind(client.remove(b"/x")), ErrorKind::Unsupported);
        assert_eq!(
            *http.asked.borrow(),
            [
                "PUT /x If-None-Match=* X-OC-Mtime=5 3:abc",
                "PROPFIND /x Depth=0",
                "MOVE /x Destination=https://nas:5006/y%20z Overwrite=F",
                "PROPFIND /x Depth=0",
                "PROPFIND /f Depth=0",
                "PROPFIND /x Depth=0",
                "PROPFIND /x/ Depth=1",
                "DELETE /x/",
            ]
        );
    }

    #[test]
    fn what_was_not_deleted_is_told() {
        let answer = "<d:multistatus xmlns:d='DAV:'><d:response><d:href>/x/locked</d:href>\
                      <d:status>HTTP/1.1 423 Locked</d:status></d:response></d:multistatus>";
        let space = "<multistatus xmlns='DAV:'><response><href>/</href><propstat><prop>\
                     <quota-available-bytes>70</quota-available-bytes><quota-used-bytes>30\
                     </quota-used-bytes></prop></propstat></response></multistatus>";
        let unlimited = space.replace("70", "-3");
        let http = Prepared::new(&[
            (207, "", FOLDER),
            (207, "", answer),
            (207, "", space),
            (207, "", &unlimited),
            (405, "", ""),
        ]);
        let failed = Client(&http).delete(b"/x").unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, b"/x/locked");
        assert!(failed[0].1.to_string().contains("locked"));
        assert_eq!(Client(&http).space(b"/").unwrap(), Some((70, 100)));
        assert_eq!(Client(&http).space(b"/").unwrap(), None);
        let made = Client(&http).make_folder(b"/x").unwrap_err();
        assert_eq!(made.kind(), ErrorKind::AlreadyExists);
    }
}
