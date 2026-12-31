//! Servers reached over SSH or with WebDAV: which there are, and how their files are named
//! here.
//!
//! A file on a server has an address such as `\\ssh:\web\etc\hosts`, see
//! [`device`]. Names on servers are bytes and may have characters that a path
//! here cannot have. Those become characters of a range that Unicode leaves
//! free, U+F000 to U+F0FF, as Windows does for Linux files, too, and turn into
//! the same bytes again.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::jobs::fileops::name_problem;
use crate::panel::entry::{Attributes, Entry, EntryKind, Rights};
use crate::remote::device;
use crate::remote::sftp::{Attrs, Item, Kind};

/// How a server is spoken to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Protocol {
    #[default]
    Sftp,
    /// WebDAV over HTTPS.
    Webdav,
    /// WebDAV over HTTP, where everyone on the way can read along.
    WebdavPlain,
    /// Buckets of S3 and services like it. The host is the bucket, and the user
    /// the profile of the AWS CLI; both may be empty.
    S3,
}

impl Protocol {
    pub const ALL: [Self; 4] = [Self::Sftp, Self::Webdav, Self::WebdavPlain, Self::S3];

    pub fn is_web(self) -> bool {
        matches!(self, Self::Webdav | Self::WebdavPlain)
    }

    /// In the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Self::Sftp => "sftp",
            Self::Webdav => "webdav",
            Self::WebdavPlain => "webdav-http",
            Self::S3 => "s3",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Sftp => "SFTP (files over SSH)",
            Self::Webdav => "WebDAV (HTTPS)",
            Self::WebdavPlain => "WebDAV (HTTP, not encrypted)",
            Self::S3 => "S3 (with the AWS CLI)",
        }
    }

    /// The port where none is given.
    pub fn port(self) -> u16 {
        match self {
            Self::Sftp => 22,
            Self::Webdav | Self::S3 => 443,
            Self::WebdavPlain => 80,
        }
    }
}

/// A server from the settings, or from the user's `.ssh\config`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Server {
    pub protocol: Protocol,
    /// As in menus and addresses.
    pub name: String,
    /// The address, or a name from `.ssh\config`.
    pub host: String,
    pub user: String,
    /// Empty for the usual one.
    pub port: String,
    /// The file with the private key; empty for the usual ones.
    pub key: String,
    /// Where to start; empty for the user's home folder.
    pub folder: String,
}

impl Server {
    /// One that is only named, as in a typed address: `name` or `user@name`.
    pub fn named(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            host: name.to_owned(),
            ..Self::default()
        }
    }

    /// Whoever pastes a whole address as the browser has it means its parts.
    fn take_apart(&mut self) {
        let host = std::mem::take(&mut self.host);
        let (scheme, rest) = match host.split_once("://") {
            Some((scheme, rest)) => (scheme.to_lowercase(), rest),
            None => (String::new(), &host[..]),
        };
        let is_s3 = self.protocol == Protocol::S3;
        match &scheme[..] {
            // The address of a bucket for browsers has its name somewhere.
            "http" | "https" if is_s3 => {
                self.host = host;
                return;
            }
            "s3" => self.protocol = Protocol::S3,
            "https" | "davs" | "webdavs" => self.protocol = Protocol::Webdav,
            "http" | "dav" | "webdav" => self.protocol = Protocol::WebdavPlain,
            "sftp" | "ssh" => self.protocol = Protocol::Sftp,
            "" if self.protocol.is_web() || is_s3 => {}
            _ => {
                self.host = host;
                return;
            }
        }
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let (place, path) = rest.split_once('/').unwrap_or((rest, ""));
        let place = match place.rsplit_once('@') {
            Some((user, place)) => {
                if self.user.is_empty() {
                    let user = user.split(':').next().unwrap_or_default();
                    self.user =
                        String::from_utf8_lossy(&crate::remote::dav::decoded(user)).into_owned();
                }
                place
            }
            None => place,
        };
        let is_port = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
        self.host = match place.rsplit_once(':').filter(|(_, port)| is_port(port)) {
            // Without the brackets it is an address of the newer kind.
            Some((host, port)) if !host.contains(':') || host.ends_with(']') => {
                if self.port.is_empty() {
                    port.clone_into(&mut self.port);
                }
                host.to_owned()
            }
            _ => place.to_owned(),
        };
        if self.folder.is_empty() && !path.is_empty() {
            let path = crate::remote::dav::decoded(path);
            self.folder = format!("/{}", String::from_utf8_lossy(&path));
        }
    }

    /// Without spaces around, and with a name.
    pub fn tidy(mut self) -> Self {
        let parts = [
            &mut self.name,
            &mut self.host,
            &mut self.user,
            &mut self.port,
            &mut self.key,
            &mut self.folder,
        ];
        for text in parts {
            *text = text.trim().to_owned();
        }
        self.take_apart();
        if self.protocol == Protocol::S3 {
            // They would come back as those of another protocol.
            self.port.clear();
            self.key.clear();
        }
        if self.name.is_empty() {
            self.name.clone_from(&self.host);
        }
        if self.name.is_empty() && self.protocol == Protocol::S3 {
            self.name = match self.user.is_empty() {
                true => "S3".to_owned(),
                false => self.user.clone(),
            };
        }
        self.name = device::usable_name(&self.name);
        self
    }

    /// What is wrong with it. What starts with a dash would be an option to
    /// the program that gets it.
    pub fn problem(&self) -> Option<&'static str> {
        self.wrong().map(|(_, problem)| problem)
    }

    /// The same with the number of the part, in the order of the struct.
    pub fn wrong(&self) -> Option<(u16, &'static str)> {
        let one_word = |text: &str| !text.starts_with('-') && !text.contains(char::is_whitespace);
        let all = [
            &self.name,
            &self.host,
            &self.user,
            &self.port,
            &self.key,
            &self.folder,
        ];
        let barred = |text: &&String| text.contains(['|', '\r', '\n']);
        let is_s3 = self.protocol == Protocol::S3;
        if is_s3 && (!one_word(&self.host) || self.host.contains(['/', ':'])) {
            Some((1, "Type only the name of the bucket, without an address."))
        } else if is_s3 && self.user.starts_with('-') {
            Some((2, "The name of a profile does not start with a dash."))
        } else if is_s3 && self.host.is_empty() && !self.folder.is_empty() {
            Some((1, "Type the bucket that the first folder is in."))
        } else if self.host.is_empty() && !is_s3 {
            Some((1, "Type the address of the server."))
        } else if !one_word(&self.host) {
            Some((
                1,
                "The address of a server has no spaces and does not start with a dash.",
            ))
        } else if self.host.contains('/') {
            Some((
                1,
                "The address of a server has no slashes. A folder goes below.",
            ))
        } else if !one_word(&self.user) && self.protocol == Protocol::Sftp {
            Some((
                2,
                "The name of a user has no spaces and does not start with a dash.",
            ))
        } else if !self.port.is_empty() && !self.port.parse::<u16>().is_ok_and(|port| port > 0) {
            Some((3, "The port is a number from 1 to 65535."))
        } else {
            let part = (0..).zip(all).find(|(_, text)| barred(text));
            part.map(|(part, _)| (part, "The character | cannot be used here."))
        }
    }

    /// For the settings file.
    pub fn to_line(&self) -> String {
        let parts = [
            &self.name,
            &self.host,
            &self.user,
            &self.port,
            &self.key,
            &self.folder,
        ];
        let line = parts.map(String::as_str).join(" | ");
        line.trim_end_matches([' ', '|']).to_owned()
    }

    pub fn parse(protocol: Protocol, line: &str) -> Option<Self> {
        let mut parts = line.split('|').map(str::to_owned);
        let mut next = || parts.next().unwrap_or_default();
        let server = Self {
            protocol,
            name: next(),
            host: next(),
            user: next(),
            port: next(),
            key: next(),
            folder: next(),
        }
        .tidy();
        server.problem().is_none().then_some(server)
    }

    /// Where a panel goes first; `None` for the home folder.
    pub fn start(&self) -> Option<PathBuf> {
        let mut folder = self.folder.trim().to_owned();
        if self.protocol == Protocol::S3 && !self.host.is_empty() {
            folder = format!("/{}/{folder}", self.host);
        }
        (!folder.is_empty()).then(|| path_at(self.root(), folder.as_bytes()))
    }

    /// Its address here.
    pub fn root(&self) -> PathBuf {
        match self.protocol {
            Protocol::Webdav | Protocol::WebdavPlain => {
                device::root_at(device::Kind::WebDav, &self.name)
            }
            Protocol::S3 => device::root_at(device::Kind::S3, &self.name),
            Protocol::Sftp => device::root_at(device::Kind::Ssh, &self.name),
        }
    }

    /// The port to connect to.
    pub fn port(&self) -> u16 {
        self.port.parse().unwrap_or(self.protocol.port())
    }

    /// The address and port, for what is known of a certificate.
    pub fn place(&self) -> String {
        format!("{}:{}", self.host.to_lowercase(), self.port())
    }
}

/// The hosts that an OpenSSH config file names, without patterns. `read` gives
/// the text of a file, and of all that match a pattern, for `Include`.
pub fn hosts_in(config: &str, read: &dyn Fn(&str) -> Vec<String>) -> Vec<Server> {
    let mut found = Vec::new();
    collect(config, read, 0, &mut found);
    found
}

fn collect(config: &str, read: &dyn Fn(&str) -> Vec<String>, depth: u8, found: &mut Vec<Server>) {
    for line in config.lines().map(str::trim) {
        let end = line.find(|c: char| c.is_whitespace() || c == '=');
        let Some((word, rest)) = end.map(|end| line.split_at(end)) else {
            continue;
        };
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        if word.eq_ignore_ascii_case("include") && depth < 8 {
            for pattern in words(rest) {
                for text in read(&pattern) {
                    collect(&text, read, depth + 1, found);
                }
            }
        }
        if !word.eq_ignore_ascii_case("host") {
            continue;
        }
        for name in words(rest) {
            let server = Server::named(&name).tidy();
            let is_new = !found.iter().any(|known| known.name == server.name);
            if is_new && !name.contains(['*', '?', '!']) && server.problem().is_none() {
                found.push(server);
            }
        }
    }
}

/// Splits at spaces outside of quotes, up to a comment.
fn words(text: &str) -> Vec<String> {
    let (mut words, mut word, mut quoted) = (Vec::new(), String::new(), false);
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted && word.is_empty() => break,
            c if c.is_whitespace() && !quoted => words.push(std::mem::take(&mut word)),
            c => word.push(c),
        }
    }
    words.push(word);
    words.retain(|word| !word.is_empty());
    words
}

const STAND_IN: u32 = 0xF000;

/// The name of a file on a server as it is in paths here.
pub fn shown_name(name: &[u8]) -> String {
    let stand_in = |byte: u8| char::from_u32(STAND_IN + u32::from(byte)).unwrap_or('_');
    let mut shown = String::new();
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            // "a:b" would be a path on drive A.
            let drive = c == ':' && shown.len() == 1 && shown.as_bytes()[0].is_ascii_alphabetic();
            if (STAND_IN..STAND_IN + 256).contains(&c.into()) {
                shown.extend(c.encode_utf8(&mut [0; 4]).bytes().map(stand_in));
            } else if drive || c == '\\' || c < ' ' {
                shown.push(stand_in(c as u8));
            } else {
                shown.push(c);
            }
        }
        shown.extend(chunk.invalid().iter().copied().map(stand_in));
    }
    shown
}

/// The other way round. Others of these characters stay as they are, so that
/// no name can turn into a path.
pub fn remote_name(shown: &str) -> Vec<u8> {
    let mut name = Vec::new();
    let stands_in = |byte: u8| matches!(byte, b':' | b'\\' | 1..32 | 128..);
    for c in shown.chars() {
        match u32::from(c).checked_sub(STAND_IN) {
            Some(byte @ 0..256) if stands_in(byte as u8) => name.push(byte as u8),
            _ => name.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    name
}

/// A path with the characters that Windows does not allow, where they can be
/// read.
pub fn readable(shown: &str) -> String {
    let real = |c| match u32::from(c).checked_sub(STAND_IN) {
        Some(0x3A) => ':',
        Some(0x5C) => '\\',
        _ => c,
    };
    shown.chars().map(real).collect()
}

/// A name as it would be typed: with the colons that a path here cannot have.
/// [`typed_name`] is the way back.
pub fn as_typed(shown: &str) -> String {
    let colon = |c| u32::from(c) == STAND_IN + 0x3A;
    shown.replace(colon, ":")
}

/// A typed name for an item on a server, as it is in paths here. Servers allow
/// more than Windows does.
pub fn typed_name(typed: &str) -> Result<String, String> {
    let name = remote_name(typed);
    if matches!(&name[..], b"" | b"." | b"..") {
        return Err("Type a name.".to_owned());
    }
    if typed.contains(['/', '\\', '\0']) {
        return Err(format!(
            "A name on a server cannot contain / or \\: {typed}"
        ));
    }
    if name.len() > 255 {
        return Err("This name is too long.".to_owned());
    }
    Ok(shown_name(&name))
}

/// Whether a file here can have the name, and the same one.
pub fn fits_here(shown: &OsStr) -> bool {
    let shown = shown.to_string_lossy();
    let is_stand_in = |c| (STAND_IN..STAND_IN + 256).contains(&u32::from(c));
    name_problem(&shown).is_none() && !shown.contains(is_stand_in)
}

/// The nearest name that a file here can have.
pub fn name_here(shown: &OsStr) -> String {
    let shown = shown.to_string_lossy();
    let is_stand_in = |c| (STAND_IN..STAND_IN + 256).contains(&u32::from(c));
    let mut name = device::usable_name(&shown.replace(is_stand_in, "_"));
    if name.ends_with(['.', ' ']) {
        name.pop();
        name.push('_');
    }
    match name_problem(&name) {
        // One that is reserved, such as "aux.c".
        Some(_) => format!("_{name}"),
        None => name,
    }
}

/// Names and numbers from `/etc/passwd` or `/etc/group`: root, those that
/// people have, and then the many that belong to programs.
pub fn accounts(file: &[u8]) -> Vec<(String, u32)> {
    let text = String::from_utf8_lossy(file);
    let account = |line: &str| {
        let mut fields = line.split(':');
        let name = fields
            .next()
            .filter(|n| !n.is_empty() && !n.starts_with(['#', '+', '-']))?;
        Some((name.to_owned(), fields.nth(1)?.parse().ok()?))
    };
    let mut found: Vec<(String, u32)> = text.lines().filter_map(account).collect();
    let rank = |id: u32| match id {
        0 => 0,
        // "nobody" has one of the last numbers.
        1000..60_000 => 1,
        _ => 2,
    };
    found.sort_by_cached_key(|(name, id)| (rank(*id), name.to_lowercase()));
    found
}

/// What cannot be copied like a file or a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Odd {
    LinkToFolder,
    /// A link that leads nowhere, or where we may not look.
    BrokenLink,
    /// A device, a pipe or a socket.
    Special,
}

/// Tells what is odd about an item on a server. A link to a file is not: it
/// can be read and written like the file.
pub fn odd(entry: &Entry) -> Option<Odd> {
    let rights = entry.rights()?;
    let kind = |mode| {
        let mode = Some(mode);
        let attrs = Attrs {
            mode,
            ..Attrs::default()
        };
        attrs.kind()
    };
    if kind(rights.mode) != Kind::Link {
        return (kind(rights.mode) == Kind::Other).then_some(Odd::Special);
    }
    match kind(rights.there) {
        _ if rights.there == 0 => Some(Odd::BrokenLink),
        Kind::Folder => Some(Odd::LinkToFolder),
        Kind::Other => Some(Odd::Special),
        Kind::Link | Kind::File => None,
    }
}

/// The path on the server that an address stands for.
pub fn remote_path(path: &Path) -> Vec<u8> {
    let below = device::name_of(path).and_then(|_| {
        let below = path.strip_prefix(device::root_of(path)).ok()?;
        Some(below.to_string_lossy().into_owned())
    });
    let mut remote = Vec::new();
    for name in below.iter().flat_map(|below| below.split('\\')) {
        if !name.is_empty() {
            remote.push(b'/');
            remote.extend(remote_name(name));
        }
    }
    if remote.is_empty() {
        remote.push(b'/');
    }
    remote
}

/// The address of a path on the server with SSH called `name`.
pub fn local_path(name: &str, remote: &[u8]) -> PathBuf {
    path_at(device::root_at(device::Kind::Ssh, name), remote)
}

/// The address of a path on the server with this address.
pub fn path_at(root: PathBuf, remote: &[u8]) -> PathBuf {
    let mut path = root;
    for part in remote.split(|&b| b == b'/') {
        if !matches!(part, b"" | b"." | b"..") {
            path.push(shown_name(part));
        }
    }
    path
}

/// An item of a folder as panels have it. A link is what it leads to.
pub fn entry(item: &Item) -> Entry {
    let is_link = item.attrs.kind() == Kind::Link;
    let there: &Attrs = item.target.as_ref().unwrap_or(&item.attrs);
    let kind = match there.kind() {
        Kind::Folder => EntryKind::Directory,
        _ => EntryKind::File,
    };
    let size = match kind {
        EntryKind::Directory => 0,
        EntryKind::File => there.size.unwrap_or(0),
    };
    let attributes = Attributes {
        hidden: item.name.starts_with(b"."),
        reparse_point: is_link,
        ..Attributes::default()
    };
    let name = shown_name(&item.name);
    let entry = Entry::new(name.into(), kind, size, there.modified(), attributes).exact();
    let Some(mode) = item.attrs.mode else {
        return entry;
    };
    let numbers = item.attrs.owner.unwrap_or_default();
    let (user, group) = item
        .owner
        .clone()
        .unwrap_or_else(|| (numbers.0.to_string(), numbers.1.to_string()));
    // Some servers tell no kind; there it is something all the same.
    let there = match (is_link, item.target) {
        (false, _) => mode,
        (true, Some(target)) => target.mode.filter(|&m| m != 0).unwrap_or(0o100_000),
        (true, None) => 0,
    };
    entry.with_rights(Rights {
        mode,
        there,
        user,
        group,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_of_people_come_first() {
        let file = b"root:x:0:0:root:/root:/bin/sh\nbin:x:2:2::/:\n# x:y:3\nnina:x:1026:100:\n\
            nobody:x:65534:65534:\nanna:x:1027:100\n+::::\nbroken\nx:y:z\n";
        let found = accounts(file);
        let names: Vec<_> = found.iter().map(|(n, id)| (n.as_str(), *id)).collect();
        assert_eq!(
            names,
            [
                ("root", 0),
                ("anna", 1027),
                ("nina", 1026),
                ("bin", 2),
                ("nobody", 65534)
            ]
        );
    }

    #[test]
    fn every_name_finds_its_way_back() {
        let names: [&[u8]; 9] = [
            b"plain.txt",
            "Übung €".as_bytes(),
            b"a:b",
            b"12:30 log",
            b"back\\slash",
            b"\xFF\xFEodd",
            b"new\nline",
            "\u{F05C} itself".as_bytes(),
            b"*?\"<>| ",
        ];
        for name in names {
            let shown = shown_name(name);
            assert_eq!(remote_name(&shown), name, "{shown}");
            let path = local_path("web", &[b"/etc/", name].concat());
            assert_eq!(remote_path(&path), [b"/etc/", name].concat(), "{path:?}");
            assert_eq!(path.parent(), Some(local_path("web", b"/etc").as_path()));
        }
        assert_eq!(shown_name(b"12:30 log"), "12:30 log");
        // A file from here must not turn into a path there.
        let sly = remote_name("\u{F02E}\u{F02E}\u{F02F}x\u{F000}");
        assert!(!sly.contains(&b'/') && !sly.contains(&0));
    }

    #[test]
    fn names_are_changed_only_as_far_as_needed() {
        let here = |name: &[u8]| {
            let shown = shown_name(name);
            let name = name_here(OsStr::new(&shown));
            assert!(fits_here(OsStr::new(&name)), "{name}");
            assert_eq!(fits_here(OsStr::new(&shown)), name == shown);
            name
        };
        assert_eq!(here(b"12:30 log.txt"), "12_30 log.txt");
        assert_eq!(here(b"back\\slash"), "back_slash");
        assert_eq!(here(b"end. "), "end._");
        assert_eq!(here(b"aux.c"), "_aux.c");
        assert_eq!(here(b"\xFFodd"), "_odd");
        assert_eq!(here("Übung.txt".as_bytes()), "Übung.txt");
    }

    #[test]
    fn a_server_has_a_root_and_folders() {
        let root = device::root_at(device::Kind::Ssh, "web");
        assert_eq!(remote_path(&root), b"/");
        assert_eq!(local_path("web", b"/"), root);
        let hosts = local_path("web", b"/etc/hosts");
        assert_eq!(hosts, Path::new(r"\\ssh:\web\etc\hosts"));
        assert!(device::is_on(&hosts) && device::abilities(&hosts).far);
        assert_eq!(device::name_of(&hosts).as_deref(), Some("web"));
        assert!(!device::abilities(&device::root("Pixel")).far);
        let up = crate::panel::location::resolve_input(Some(&hosts), r"..\..\..\var");
        assert_eq!(up, Some(local_path("web", b"/var")));
        let typed = crate::panel::location::resolve_input(Some(&hosts), "/srv/a");
        assert_eq!(typed, Some(local_path("web", b"/srv/a")));
    }

    #[test]
    fn servers_are_lines_in_the_settings() {
        let parse = |line: &str| Server::parse(Protocol::Sftp, line);
        let full = Server {
            protocol: Protocol::Sftp,
            name: "Web".into(),
            host: "web.example.com".into(),
            user: "ann".into(),
            port: "2222".into(),
            key: r"D:\keys\web key".into(),
            folder: "/var/www".into(),
        };
        assert_eq!(parse(&full.to_line()), Some(full.clone()));
        assert_eq!(full.start(), Some(local_path("Web", b"/var/www")));
        let short = parse("| 10.0.0.7").unwrap();
        assert_eq!(short.name, "10.0.0.7");
        assert_eq!(short.to_line(), "10.0.0.7 | 10.0.0.7");
        assert_eq!(short.start(), None);
        for bad in [
            "name",
            "a | -oProxyCommand=x",
            "a | b | -x",
            "a | b | c | 70000",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        let wrong = |port: &str, folder: &str| {
            let (port, folder) = (port.to_owned(), folder.to_owned());
            let server = Server {
                port,
                folder,
                ..Server::named("web")
            };
            server.wrong().map(|(part, _)| part)
        };
        assert_eq!(wrong("22", "/a"), None);
        assert_eq!([wrong("0", ""), wrong("", "/a|b")], [Some(3), Some(5)]);
    }

    #[test]
    fn a_whole_address_goes_to_its_parts() {
        let parts = |protocol, host: &str| {
            let host = host.to_owned();
            let server = Server {
                protocol,
                host,
                ..Server::default()
            }
            .tidy();
            assert_eq!(server.problem(), None, "{server:?}");
            let place = format!(
                "{} {}@{}",
                server.protocol.key(),
                server.user,
                server.place()
            );
            (place, server.folder)
        };
        let sftp = |host| parts(Protocol::Sftp, host);
        assert_eq!(
            sftp("https://ann:pw@Cloud.example/dav/my%20files/?x=1"),
            (
                "webdav ann@cloud.example:443".into(),
                "/dav/my files/".into()
            )
        );
        assert_eq!(
            sftp("http://nas:5005"),
            ("webdav-http @nas:5005".into(), "".into())
        );
        assert_eq!(sftp("sftp://bob@web/srv").0, "sftp bob@web:22");
        assert_eq!(sftp("ann@web").0, "sftp @ann@web:22", "ssh.exe knows it");
        assert_eq!(parts(Protocol::Webdav, "nas:5006/a").0, "webdav @nas:5006");
        assert_eq!(
            parts(Protocol::Webdav, "https://[::1]:8/").0,
            "webdav @[::1]:8"
        );
        let slash = Server {
            host: "web/a".into(),
            ..Server::default()
        };
        assert!(slash.tidy().problem().is_some());
        let web = Server::parse(Protocol::Webdav, "Files | nas | | | | /a b").unwrap();
        assert_eq!(web.start().unwrap(), Path::new(r"\\dav:\Files\a b"));
        assert_eq!(remote_path(&web.start().unwrap()), b"/a b");
        assert!(device::abilities(&web.root()).far && !device::is_ssh(&web.root()));
        assert_eq!(device::root_of(&web.start().unwrap()), web.root());
    }

    #[test]
    fn hosts_come_from_the_config_file() {
        let config = "# mine\nHost web db1\n  HostName 10.0.0.1\nHost *.example.com !bad *\n\
                      host = \"quoted\" # note\nMatch user x\nInclude more/*\nHost web -bad\n";
        let read = |pattern: &str| {
            assert_eq!(pattern, "more/*");
            vec!["Host inner\n".to_owned()]
        };
        let hosts = hosts_in(config, &read);
        let names: Vec<_> = hosts.iter().map(|server| &server.name[..]).collect();
        assert_eq!(names, ["web", "db1", "quoted", "inner"]);
        // A file that includes itself.
        assert!(hosts_in("Include x", &|_| vec!["Include x".to_owned()]).is_empty());
    }

    #[test]
    fn items_become_entries() {
        let attrs = |mode| Attrs {
            size: Some(5),
            mode: Some(mode),
            owner: Some((0, 33)),
            modified: Some(1),
        };
        let item = |name: &str, mode, target| Item {
            name: name.into(),
            attrs: attrs(mode),
            owner: Some(("root".into(), "www-data".into())),
            target,
        };
        let file = entry(&item(".profile", 0o100_640, None));
        assert!(file.attributes().hidden && !file.is_dir() && file.size() == 5);
        assert_eq!(file.attributes_text(), "rw-r----- root www-data");
        let link = entry(&item("log", 0o120_777, Some(attrs(0o040_755))));
        assert!(link.is_dir() && link.attributes().reparse_point);
        assert_eq!(link.attributes_text(), "rwxrwxrwx root www-data");
        assert!(!entry(&item("gone", 0o120_777, None)).is_dir());
        let mut unnamed = item("tool", 0o104_755, None);
        unnamed.owner = None;
        assert_eq!(entry(&unnamed).attributes_text(), "rwsr-xr-x 0 33");
    }

    #[test]
    fn typed_names_may_be_what_servers_allow() {
        assert_eq!(typed_name("aux: 1?").as_deref(), Ok("aux: 1?"));
        let drive = typed_name("a:b").unwrap();
        assert_eq!(remote_name(&drive), b"a:b");
        assert!(Path::new(&drive).components().count() == 1);
        // As it was offered, with a backslash in it.
        let odd = shown_name(br"x\y");
        assert_eq!(typed_name(&odd), Ok(odd.clone()));
        for wrong in ["", "..", "a/b", r"a\b", &"x".repeat(256)] {
            assert!(typed_name(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_connection_to_s3_has_a_bucket_and_a_profile() {
        let of = |line: &str| Server::parse(Protocol::S3, line);
        let photos = of("Mine | photos | work | | | 2024/may").unwrap();
        assert_eq!(photos.root(), device::root_at(device::Kind::S3, "Mine"));
        let start = photos.start().unwrap();
        assert_eq!(start, photos.root().join(r"photos\2024\may"));
        assert_eq!(device::Shown::shown(&*start), "s3://Mine/photos/2024/may");
        assert_eq!(
            device::typed("S3://Mine/photos/2024/may"),
            Some(start.clone())
        );
        assert!(device::abilities(&start).far && device::kind(&start) == Some(device::Kind::S3));
        assert!(!device::abilities(&start).permissions);
        assert_eq!(Server::parse(Protocol::S3, &photos.to_line()), Some(photos));
        // Without a bucket all of them are shown.
        let all = of("| | work").unwrap();
        assert_eq!((&all.name[..], all.start()), ("work", None));
        assert_eq!(of("").unwrap().name, "S3");
        assert_eq!(Server::parse(Protocol::S3, &all.to_line()), Some(all));
        // A pasted address has both.
        let pasted = Server {
            host: "s3://photos/2024/".to_owned(),
            ..Server::default()
        };
        let pasted = pasted.tidy();
        assert_eq!(pasted.protocol, Protocol::S3);
        assert_eq!((&pasted.host[..], &pasted.folder[..]), ("photos", "/2024/"));
        assert!(of("a | https://photos.s3.amazonaws.com/x").is_none());
        assert!(of("a | photos | --debug").is_none());
        assert!(of("a | | work | | | x").is_none());
    }
}
