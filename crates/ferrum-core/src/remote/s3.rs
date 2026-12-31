//! Files in the buckets of S3 and of services that work like it: what is asked
//! of them over HTTP, how that is signed, and what the answers mean. The
//! requests themselves are made by the platform, see [`Store`].
//!
//! A bucket has no folders, only keys with slashes in them. What is before a
//! slash is shown as a folder. An empty one is a key that ends with a slash,
//! as other programs make them, too.

use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::archive::rar_key::Hmac;
use crate::panel::entry::{Attributes, Entry, EntryKind};
use crate::remote::dav::{self, Body, Http, Reply, Request, Tag, encoded};
use crate::remote::device::{Contents, Sink};
use crate::remote::servers::shown_name;
use crate::remote::sftp::carry::is_lost;

/// Makes signed requests.
pub trait Store: Sync {
    /// The target of the request is the key with a slash before it, and a query.
    /// Without a `bucket` it is for the service itself. An answer that is a
    /// refusal has its text.
    fn send(
        &self,
        bucket: &str,
        request: &mut Request,
        each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
    ) -> io::Result<Reply>;
}

/// What signs requests. It may be good for some hours only.
#[derive(Clone, PartialEq, Eq)]
pub struct Keys {
    id: String,
    secret: String,
    token: Option<String>,
    until: Option<SystemTime>,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keys").finish_non_exhaustive()
    }
}

impl Keys {
    /// Reads what `aws configure export-credentials --format process` says.
    pub fn parse(text: &str) -> Option<Self> {
        let parts = strings(text)?;
        let part = |name: &str| {
            let mut parts = parts.iter();
            let found = parts.find(|(key, _)| key == name);
            found
                .map(|(_, value)| value.clone())
                .filter(|v| !v.is_empty())
        };
        Some(Self {
            id: part("AccessKeyId")?,
            secret: part("SecretAccessKey")?,
            token: part("SessionToken"),
            until: part("Expiration").and_then(|date| iso_date(&date)),
        })
    }

    /// Whether they are good for some minutes more.
    pub fn are_fresh(&self, now: SystemTime) -> bool {
        self.until
            .is_none_or(|until| until > now + Duration::from_secs(300))
    }
}

/// The names and texts of a flat JSON object. Other values are left out.
fn strings(json: &str) -> Option<Vec<(String, String)>> {
    let mut rest = json.trim().strip_prefix('{')?;
    let mut found = Vec::new();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if rest.starts_with('}') {
            return Some(found);
        }
        let key = quoted(&mut rest)?;
        rest = rest.trim_start().strip_prefix(':')?.trim_start();
        if rest.starts_with('"') {
            found.push((key, quoted(&mut rest)?));
        } else {
            rest = &rest[rest.find([',', '}'])?..];
        }
    }
}

fn quoted(rest: &mut &str) -> Option<String> {
    let inner = rest.strip_prefix('"')?;
    let mut text = String::new();
    let mut chars = inner.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => {
                *rest = &inner[at + 1..];
                return Some(text);
            }
            '\\' => match chars.next()?.1 {
                'n' => text.push('\n'),
                't' => text.push('\t'),
                'r' => text.push('\r'),
                'u' => {
                    let code = inner.get(at + 2..at + 6)?;
                    text.push(char::from_u32(u32::from_str_radix(code, 16).ok()?)?);
                    chars.nth(3)?;
                }
                other => text.push(other),
            },
            c => text.push(c),
        }
    }
    None
}

/// Where requests go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// Comes before the target of each request.
    pub path: String,
}

impl Address {
    /// The host as it is in the request, with the port if it is not the usual one.
    pub fn name(&self) -> String {
        match (self.secure, self.port) {
            (true, 443) | (false, 80) => self.host.clone(),
            _ => format!("{}:{}", self.host, self.port),
        }
    }
}

/// The address for a bucket, or for the service itself when it has no name.
/// `endpoint` is that of another service than Amazon's. `None` when it cannot
/// be read.
pub fn address(endpoint: Option<&str>, region: &str, bucket: &str) -> Option<Address> {
    let below = |path: &str| match bucket {
        "" => path.to_owned(),
        _ => format!("{path}{}", encoded(bucket.as_bytes(), false)),
    };
    if let Some(endpoint) = endpoint {
        let (scheme, rest) = endpoint.trim().split_once("://")?;
        let secure = match &scheme.to_lowercase()[..] {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        let (place, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (host, port) = match place.rsplit_once(':') {
            Some((host, port)) if !port.ends_with(']') => (host, port.parse().ok()?),
            _ => (place, if secure { 443 } else { 80 }),
        };
        let path = match path.trim_matches('/') {
            "" => String::new(),
            path => format!("/{path}"),
        };
        return (!host.is_empty()).then(|| Address {
            secure,
            host: host.to_owned(),
            port,
            path: below(&path),
        });
    }
    let end = match region.starts_with("cn-") {
        true => "amazonaws.com.cn",
        false => "amazonaws.com",
    };
    let service = format!("s3.{region}.{end}");
    // The certificate is only for names without more dots.
    let is_plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    let own_host = !bucket.is_empty() && bucket.bytes().all(is_plain);
    Some(Address {
        secure: true,
        host: match own_host {
            true => format!("{bucket}.{service}"),
            false => service,
        },
        port: 443,
        path: if own_host { String::new() } else { below("") },
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The headers that prove who sends a request, whose target is already the
/// whole one. See "Signature Version 4" of Amazon.
pub fn signature(
    request: &Request,
    host: &str,
    region: &str,
    keys: &Keys,
    now: SystemTime,
) -> Vec<(&'static str, String)> {
    let stamp = compact_date(now);
    let day = &stamp[..8];
    let sum = match &request.body {
        Body::None => hex(&Sha256::digest(b"")),
        Body::Text(text) => hex(&Sha256::digest(text.as_bytes())),
        // It would have to be read twice. HTTPS keeps it whole.
        Body::File(..) => "UNSIGNED-PAYLOAD".to_owned(),
    };
    let mut added = vec![
        ("x-amz-content-sha256", sum.clone()),
        ("x-amz-date", stamp.clone()),
    ];
    if let Some(token) = &keys.token {
        added.push(("x-amz-security-token", token.clone()));
    }
    let own = request.headers.iter().chain(&added);
    let own = own.filter(|(name, _)| name.starts_with("x-amz-"));
    let mut signed: Vec<(&str, &str)> = own.map(|(name, value)| (*name, value.trim())).collect();
    signed.push(("host", host));
    signed.sort_unstable();
    let names: Vec<&str> = signed.iter().map(|(name, _)| *name).collect();
    let names = names.join(";");
    let lines: String = signed.iter().map(|(n, v)| format!("{n}:{v}\n")).collect();
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((&request.target, ""));
    let method = request.method;
    let canonical = format!("{method}\n{path}\n{query}\n{lines}\n{names}\n{sum}");
    let scope = format!("{day}/{region}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mut key = Hmac::new(format!("AWS4{}", keys.secret).as_bytes()).of(day.as_bytes());
    for part in [region, "s3", "aws4_request"] {
        key = Hmac::new(&key).of(part.as_bytes());
    }
    let proof = hex(&Hmac::new(&key).of(to_sign.as_bytes()));
    added.push((
        "Authorization",
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={proof}",
            keys.id
        ),
    ));
    added
}

/// Such as `20130524T000000Z`.
fn compact_date(time: SystemTime) -> String {
    let seconds = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, clock) = (seconds / 86_400, seconds % 86_400);
    // Years that begin in March, so that a leap day is their last.
    let days = days + 719_468;
    let era = days / 146_097;
    let of_era = days % 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        clock / 3600,
        clock / 60 % 60,
        clock % 60
    )
}

/// A date such as `2009-10-12T17:50:30.000Z`, in whole seconds as everywhere
/// else in the answers.
fn iso_date(text: &str) -> Option<SystemTime> {
    let (day, clock) = text.trim().split_once('T')?;
    let mut day = day.splitn(3, '-').map(|part| part.parse::<u32>().ok());
    let (year, month, day) = (day.next()??, day.next()??, day.next()??);
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = months.get(usize::try_from(month).ok()?.checked_sub(1)?)?;
    let zone = clock
        .get(8..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let there = dav::date(&format!("x, {day} {month} {year} {} GMT", &clock[..8]))?;
    let (sign, offset) = match zone {
        "" | "Z" | "z" => return Some(there),
        _ => zone.split_at_checked(1)?,
    };
    let (hours, minutes) = offset.split_once(':')?;
    let hours: u64 = hours.parse().ok()?;
    let offset = Duration::from_secs(hours * 3600 + minutes.parse::<u64>().ok()? * 60);
    match sign {
        "+" => there.checked_sub(offset),
        "-" => there.checked_add(offset),
        _ => None,
    }
}

/// Calls `on` with each text in an answer, and the names of the elements that
/// it is in, the innermost last.
fn walk(answer: &[u8], on: &mut dyn FnMut(&[&str], &str)) -> io::Result<()> {
    let text = std::str::from_utf8(answer).map_err(|_| dav::garbled())?;
    let mut rest = text.trim_start_matches('\u{feff}');
    let mut open: Vec<&str> = Vec::new();
    let mut said = String::new();
    while let Some(at) = rest.find('<') {
        dav::plain(&rest[..at], &mut said);
        rest = &rest[at..];
        if rest.starts_with("<?") || rest.starts_with("<!--") {
            rest = &rest[rest.find('>').ok_or_else(dav::garbled)? + 1..];
            continue;
        }
        if rest.starts_with("<!") {
            return Err(dav::garbled());
        }
        let tag = Tag::read(&mut rest).ok_or_else(dav::garbled)?;
        if !tag.closes {
            if open.len() > 30 {
                return Err(dav::garbled());
            }
            said.clear();
            open.push(tag.name);
        }
        if tag.closes || tag.is_empty {
            if open.is_empty() {
                return Err(dav::garbled());
            }
            on(&open, &said);
            open.pop();
            said.clear();
        }
    }
    match open.is_empty() {
        true => Ok(()),
        false => Err(dav::garbled()),
    }
}

/// The text of the first element with this name.
pub fn told(answer: &[u8], name: &str) -> Option<String> {
    let mut found = None;
    let _ = walk(answer, &mut |open, said| {
        if found.is_none() && open.last() == Some(&name) {
            found = Some(said.to_owned());
        }
    });
    found
}

/// Why something was refused.
fn refusal(reply: &Reply, bucket: &str) -> io::Error {
    let code = told(&reply.text, "Code").unwrap_or_default();
    let message = told(&reply.text, "Message").unwrap_or_default();
    refused(&code, &message, reply.status, bucket)
}

fn refused(code: &str, message: &str, status: u16, bucket: &str) -> io::Error {
    let (kind, text) = match (code, status) {
        ("NoSuchBucket", _) => (
            ErrorKind::NotFound,
            format!("There is no bucket called {bucket}. Check its name in the connection."),
        ),
        ("NoSuchKey" | "NoSuchUpload", _) => return ErrorKind::NotFound.into(),
        ("InvalidObjectState", _) => (
            ErrorKind::Other,
            "This file is in an archive of S3, such as Glacier. It has to be restored there \
             before it can be read."
                .to_owned(),
        ),
        ("RequestTimeTooSkewed", _) => (
            ErrorKind::Other,
            "The clock of this computer is wrong by more than 15 minutes, so S3 refuses \
             everything. Set it right."
                .to_owned(),
        ),
        ("InvalidAccessKeyId" | "SignatureDoesNotMatch", _) => (
            ErrorKind::PermissionDenied,
            "S3 does not accept the access key of this AWS profile. Check the profile, and \
             whether it belongs to this service."
                .to_owned(),
        ),
        ("ExpiredToken" | "InvalidToken" | "TokenRefreshRequired", _) => (
            ErrorKind::PermissionDenied,
            "The sign-in of this AWS profile has expired. Sign in again, such as with: aws sso \
             login"
                .to_owned(),
        ),
        ("AccessDenied" | "AllAccessDisabled", _) | ("", 403) => (
            ErrorKind::PermissionDenied,
            match message {
                "" | "Access Denied" => {
                    "S3 does not allow this to the user or role of this AWS profile.".to_owned()
                }
                more => format!("S3 does not allow this: {more}"),
            },
        ),
        ("PreconditionFailed" | "ConditionalRequestConflict", _) | (_, 412) => {
            return ErrorKind::AlreadyExists.into();
        }
        ("NotImplemented", _) | ("", 405 | 501) => (
            ErrorKind::Unsupported,
            "This service does not offer that.".to_owned(),
        ),
        ("SlowDown" | "ServiceUnavailable", _) | ("", 429 | 503) => (
            ErrorKind::ResourceBusy,
            "The service is busy. Try again later.".to_owned(),
        ),
        ("", _) => return dav::refusal(status),
        (code, _) => (ErrorKind::Other, format!("{message} ({code})")),
    };
    io::Error::new(kind, text)
}

/// A bucket and a key, from a path such as `/bucket/folder/file`.
fn parts(path: &[u8]) -> (String, &[u8]) {
    let path = path.strip_prefix(b"/").unwrap_or(path);
    let end = path.iter().rposition(|&b| b != b'/').map_or(0, |at| at + 1);
    let path = &path[..end];
    let cut = path.iter().position(|&b| b == b'/');
    let (bucket, key) = match cut {
        Some(cut) => (&path[..cut], &path[cut + 1..]),
        None => (path, &b""[..]),
    };
    (String::from_utf8_lossy(bucket).into_owned(), key)
}

/// The key of a folder's own marker, which all in it begin with.
fn as_folder(key: &[u8]) -> Vec<u8> {
    let mut key = key.to_vec();
    if !key.is_empty() {
        key.push(b'/');
    }
    key
}

/// The target for a key. Unlike in paths, no slash of it may get lost.
fn target(key: &[u8], query: &[(&str, &str)]) -> String {
    let key: Vec<String> = key.split(|&b| b == b'/').map(escaped).collect();
    let mut target = format!("/{}", key.join("/"));
    let mut sorted = query.to_vec();
    sorted.sort_unstable();
    for (at, (name, value)) in sorted.into_iter().enumerate() {
        target.push(if at == 0 { '?' } else { '&' });
        target.push_str(&format!("{name}={}", escaped(value.as_bytes())));
    }
    target
}

fn escaped(bytes: &[u8]) -> String {
    let mut text = String::new();
    for &byte in bytes {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                text.push(char::from(byte));
            }
            _ => text.push_str(&format!("%{byte:02X}")),
        }
    }
    text
}

/// What browsers are told that a file is. Without it they would offer to save
/// each page and picture of a website that is kept in a bucket.
fn kind_of(key: &[u8]) -> &'static str {
    let name = String::from_utf8_lossy(key).to_lowercase();
    match name.rsplit_once('.').map_or("", |(_, end)| end) {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "md" => "text/markdown",
        "json" => "application/json",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "wasm" => "application/wasm",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// One part of a file that goes up in several.
struct Slice<'a> {
    from: &'a mut dyn Contents,
    start: u64,
    size: u64,
    at: u64,
}

impl Read for Slice<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = usize::try_from(self.size - self.at).unwrap_or(usize::MAX);
        let most = buf.len().min(left);
        let count = self.from.read(&mut buf[..most])?;
        self.at += count as u64;
        Ok(count)
    }
}

impl Seek for Slice<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Start(at) = to else {
            return Err(ErrorKind::Unsupported.into());
        };
        self.at = at.min(self.size);
        self.from.seek(SeekFrom::Start(self.start + self.at))?;
        Ok(self.at)
    }
}

/// One bucket as a server that can be read from as others can.
struct Bucket<'a>(&'a dyn Store, &'a str);

impl Http for Bucket<'_> {
    fn origin(&self) -> String {
        String::new()
    }

    fn send(
        &self,
        request: &mut Request,
        each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
    ) -> io::Result<Reply> {
        let reply = self.0.send(self.1, request, each)?;
        match reply.status {
            // Nothing is left to read there.
            200..300 | 416 => Ok(reply),
            _ => Err(refusal(&reply, self.1)),
        }
    }
}

/// What is under a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum There {
    File(u64),
    Folder,
}

/// Larger files go up in parts of at least this size, so that a break costs
/// only the last one.
const PART: u64 = 32 << 20;
/// No more parts than this.
const PARTS: u64 = 10_000;
/// Larger files are copied in parts of this size there.
const COPY_AT_ONCE: u64 = 5 << 30;
const COPY_PART: u64 = 1 << 30;
/// Tries for a part after the connection was lost, with longer and longer
/// pauses between them.
const TRIES: u32 = 6;
const PAUSE: Duration = match cfg!(test) {
    true => Duration::from_millis(1),
    false => Duration::from_secs(1),
};
/// So many files of a folder are renamed at a time.
const WORKERS: usize = 8;

#[allow(missing_debug_implementations)]
pub struct Client<'a>(pub &'a dyn Store);

impl Client<'_> {
    fn ask(
        &self,
        method: &'static str,
        bucket: &str,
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
        let reply = self.0.send(bucket, &mut request, &mut |_, piece| {
            if answer.len() + piece.len() > 64 << 20 {
                return Err(io::Error::other("The answer of the server is too long."));
            }
            answer.extend_from_slice(piece);
            Ok(())
        })?;
        if !(200..300).contains(&reply.status) {
            return Err(refusal(&reply, bucket));
        }
        // What takes long begins with "all is well", and may still fail.
        if method != "GET" && answer.windows(7).any(|w| w == b"<Error>") {
            let part = |name| told(&answer, name).unwrap_or_default();
            // Single failures of a deletion are not one of all of it.
            if !answer.windows(13).any(|w| w == b"<DeleteResult") {
                return Err(refused(&part("Code"), &part("Message"), 500, bucket));
            }
        }
        Ok((reply, answer))
    }

    /// The buckets of the user.
    fn buckets(&self) -> io::Result<Vec<Entry>> {
        let asked = self.ask("GET", "", "/".to_owned(), Vec::new(), Body::None);
        let (_, answer) = asked.map_err(|error| match error.kind() {
            ErrorKind::PermissionDenied => io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "{error}\nThe list of buckets cannot be read. Type a bucket in the \
                         connection."
                ),
            ),
            _ => error,
        })?;
        let (mut found, mut name) = (Vec::new(), String::new());
        walk(&answer, &mut |open, said| match open {
            [.., "Bucket", "Name"] => said.clone_into(&mut name),
            [.., "Bucket", "CreationDate"] => {
                found.push(folder(name.as_bytes(), iso_date(said)));
                name.clear();
            }
            [.., "Bucket"] if !name.is_empty() => {
                found.push(folder(std::mem::take(&mut name).as_bytes(), None));
            }
            _ => {}
        })?;
        Ok(found)
    }

    /// Gives `each` the keys that begin with `prefix`, page by page, with their
    /// sizes and dates. With `flat` only up to the next slash; those that go on
    /// after it come once, without a size.
    fn keys(
        &self,
        bucket: &str,
        prefix: &[u8],
        flat: bool,
        most: usize,
        each: &mut dyn FnMut(Vec<Key>) -> bool,
    ) -> io::Result<()> {
        let start = String::from_utf8_lossy(prefix).into_owned();
        let most = most.to_string();
        let mut next: Option<String> = None;
        loop {
            let mut query = vec![
                ("list-type", "2"),
                ("encoding-type", "url"),
                ("max-keys", &most),
                ("prefix", &start),
            ];
            if flat {
                query.push(("delimiter", "/"));
            }
            if let Some(next) = &next {
                query.push(("continuation-token", next));
            }
            let target = target(b"", &query);
            let (_, answer) = self.ask("GET", bucket, target, Vec::new(), Body::None)?;
            let (mut found, mut key) = (Vec::new(), Key::default());
            let (mut more, mut token, mut coded) = (false, None, false);
            walk(&answer, &mut |open, said| match open {
                [_, "EncodingType"] => coded = said == "url",
                [_, "IsTruncated"] => more = said == "true",
                [_, "NextContinuationToken"] => token = Some(said.to_owned()),
                [_, "Contents", "Key"] => said.as_bytes().clone_into(&mut key.key),
                [_, "Contents", "Size"] => key.size = said.trim().parse().ok(),
                [_, "Contents", "LastModified"] => key.modified = iso_date(said),
                [_, "Contents"] => found.push(std::mem::take(&mut key)),
                [_, "CommonPrefixes", "Prefix"] => found.push(Key {
                    key: said.as_bytes().to_vec(),
                    ..Key::default()
                }),
                _ => {}
            })?;
            if coded {
                for key in &mut found {
                    let text = String::from_utf8_lossy(&key.key).replace('+', " ");
                    key.key = dav::decoded(&text);
                }
            }
            if !each(found) || !more || token.is_none() || token == next {
                return Ok(());
            }
            next = token;
        }
    }

    /// Gives `each` what is in a folder.
    pub fn list(&self, path: &[u8], each: &mut dyn FnMut(Entry) -> bool) -> io::Result<()> {
        let (bucket, key) = parts(path);
        if bucket.is_empty() {
            self.buckets()?.into_iter().all(each);
            return Ok(());
        }
        let prefix = as_folder(key);
        let mut any = prefix.is_empty();
        self.keys(&bucket, &prefix, true, 1000, &mut |keys| {
            any |= !keys.is_empty();
            keys.into_iter().all(|found| {
                let name = found.key.strip_prefix(&prefix[..]).unwrap_or_default();
                let (name, is_folder) = match name.strip_suffix(b"/") {
                    Some(name) => (name, true),
                    None => (name, false),
                };
                if matches!(name, b"" | b"." | b"..") || name.contains(&0) {
                    return true;
                }
                each(match is_folder {
                    true => folder(name, None),
                    false => file(name, found.size.unwrap_or(0), found.modified),
                })
            })
        })?;
        match any {
            true => Ok(()),
            false => Err(ErrorKind::NotFound.into()),
        }
    }

    /// Whether something begins with the folder's key.
    fn is_folder(&self, bucket: &str, key: &[u8]) -> io::Result<bool> {
        let mut any = false;
        self.keys(bucket, &as_folder(key), false, 1, &mut |keys| {
            any |= !keys.is_empty();
            false
        })?;
        Ok(any)
    }

    /// The size and date of a file.
    fn head(&self, bucket: &str, key: &[u8]) -> io::Result<Option<(u64, Option<SystemTime>)>> {
        let asked = self.ask("HEAD", bucket, target(key, &[]), Vec::new(), Body::None);
        let reply = match asked {
            Ok((reply, _)) => reply,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) if is_lost(&error) => return Err(error),
            Err(error) => {
                // These answers say nothing more. That of a list does.
                self.is_folder(bucket, key)?;
                return Err(error);
            }
        };
        let size = reply.header("Content-Length").and_then(|s| s.parse().ok());
        let modified = reply.header("Last-Modified").and_then(dav::date);
        Ok(Some((size.unwrap_or(0), modified)))
    }

    pub fn stat(&self, path: &[u8]) -> io::Result<Option<Entry>> {
        let (bucket, key) = parts(path);
        if bucket.is_empty() {
            return Ok(Some(folder(b"", None)));
        }
        if key.is_empty() {
            // A bucket that cannot be read fails here.
            return match self.is_folder(&bucket, key) {
                Ok(_) => Ok(Some(folder(bucket.as_bytes(), None))),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            };
        }
        let name = key.rsplit(|&b| b == b'/').next().unwrap_or_default();
        if let Some((size, modified)) = self.head(&bucket, key)? {
            return Ok(Some(file(name, size, modified)));
        }
        let is_folder = self.is_folder(&bucket, key)?;
        Ok(is_folder.then(|| folder(name, None)))
    }

    /// What is to be changed. A file and a folder may share a name there; then
    /// nobody can say which of them is meant.
    fn there(&self, bucket: &str, key: &[u8]) -> io::Result<There> {
        if key.is_empty() {
            let text = "Buckets are made, renamed and deleted where the service is managed, not \
                        here.";
            return Err(io::Error::new(ErrorKind::PermissionDenied, text));
        }
        match (self.head(bucket, key)?, self.is_folder(bucket, key)?) {
            (Some((size, _)), false) => Ok(There::File(size)),
            (None, true) => Ok(There::Folder),
            (None, false) => Err(ErrorKind::NotFound.into()),
            (Some(_), true) => Err(io::Error::other(
                "A file and a folder have this name there. It has to be changed with another \
                 program.",
            )),
        }
    }

    /// Reads a file without its first `from` bytes, see [`dav::Client::read`].
    pub fn read(
        &self,
        path: &[u8],
        from: u64,
        tag: &mut Option<String>,
        each: &mut Sink,
    ) -> io::Result<()> {
        let (bucket, key) = parts(path);
        dav::Client(&Bucket(self.0, &bucket)).read_target(target(key, &[]), from, tag, each)
    }

    /// Writes a file; a `new` one must not be there yet. It appears when all of
    /// it has arrived.
    pub fn write(
        &self,
        path: &[u8],
        size: u64,
        new: bool,
        from: &mut dyn Contents,
    ) -> io::Result<()> {
        let (bucket, key) = parts(path);
        if key.is_empty() {
            let text = "Files are in buckets there. Open one first.";
            return Err(io::Error::new(ErrorKind::PermissionDenied, text));
        }
        let kind = ("Content-Type", kind_of(key).to_owned());
        if size > PART {
            return self.write_parts(&bucket, key, size, new, from);
        }
        self.unless_there(new, &mut |mut headers| {
            headers.push(kind.clone());
            let body = Body::File(&mut *from, size);
            self.ask("PUT", &bucket, target(key, &[]), headers, body)
                .map(drop)
        })
    }

    /// Lets the service refuse to replace something. Some do not know that
    /// question; then what the caller has seen has to do.
    fn unless_there(
        &self,
        new: bool,
        act: &mut dyn FnMut(Vec<(&'static str, String)>) -> io::Result<()>,
    ) -> io::Result<()> {
        if !new {
            return act(Vec::new());
        }
        match act(vec![("If-None-Match", "*".to_owned())]) {
            Err(error) if error.kind() == ErrorKind::Unsupported => act(Vec::new()),
            done => done,
        }
    }

    fn write_parts(
        &self,
        bucket: &str,
        key: &[u8],
        size: u64,
        new: bool,
        from: &mut dyn Contents,
    ) -> io::Result<()> {
        let part = size.div_ceil(PARTS).next_multiple_of(1 << 20).max(PART);
        self.in_parts(bucket, key, new, &mut |upload| {
            let mut tags = Vec::new();
            for (number, start) in (1..).zip((0..size).step_by(part as usize)) {
                let number = number.to_string();
                let query = [("partNumber", &number[..]), ("uploadId", upload)];
                let mut tries = 0;
                let tag = loop {
                    let mut slice = Slice {
                        from: &mut *from,
                        start,
                        size: part.min(size - start),
                        at: 0,
                    };
                    let size = slice.size;
                    let body = Body::File(&mut slice, size);
                    let sent = self.ask("PUT", bucket, target(key, &query), Vec::new(), body);
                    match sent {
                        Ok((reply, _)) => break reply.header("ETag").map(str::to_owned),
                        Err(error) if is_lost(&error) && tries < TRIES => {
                            tries += 1;
                            for _ in 0..1 << tries.min(4) {
                                std::thread::sleep(PAUSE);
                                // Whoever gives the file can stop the wait here.
                                let _ = from.read(&mut [])?;
                            }
                        }
                        Err(error) => return Err(error),
                    }
                };
                tags.push(tag.ok_or_else(dav::garbled)?);
            }
            Ok(tags)
        })
    }

    /// Makes a file of parts that `each` sends. It gives their tags.
    fn in_parts(
        &self,
        bucket: &str,
        key: &[u8],
        new: bool,
        each: &mut dyn FnMut(&str) -> io::Result<Vec<String>>,
    ) -> io::Result<()> {
        let kind = vec![("Content-Type", kind_of(key).to_owned())];
        let begin = target(key, &[("uploads", "")]);
        let (_, answer) = self.ask("POST", bucket, begin, kind, Body::None)?;
        let upload = told(&answer, "UploadId").ok_or_else(dav::garbled)?;
        let end = target(key, &[("uploadId", &upload)]);
        let done = each(&upload).and_then(|tags| {
            let mut text = "<CompleteMultipartUpload>".to_owned();
            for (number, tag) in (1..).zip(&tags) {
                let tag = tag.replace('&', "&amp;").replace('<', "&lt;");
                text.push_str(&format!(
                    "<Part><PartNumber>{number}</PartNumber><ETag>{tag}</ETag></Part>"
                ));
            }
            text.push_str("</CompleteMultipartUpload>");
            self.unless_there(new, &mut |mut headers| {
                headers.push(("Content-Type", "application/xml".to_owned()));
                let body = Body::Text(&text);
                self.ask("POST", bucket, end.clone(), headers, body)
                    .map(drop)
            })
        });
        if done.is_err() {
            // Unseen parts would cost money for ever.
            let _ = self.ask("DELETE", bucket, end, Vec::new(), Body::None);
        }
        done
    }

    pub fn make_folder(&self, path: &[u8]) -> io::Result<()> {
        let (bucket, key) = parts(path);
        match self.there(&bucket, key) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(_) => return Err(ErrorKind::AlreadyExists.into()),
        }
        self.mark(&bucket, &as_folder(key))
    }

    /// Makes the key that stands for a folder.
    fn mark(&self, bucket: &str, folder: &[u8]) -> io::Result<()> {
        let nothing = Body::File(&mut io::empty(), 0);
        self.ask("PUT", bucket, target(folder, &[]), Vec::new(), nothing)
            .map(drop)
    }

    /// A folder is there as long as something is in it. When the last is gone
    /// it must not vanish under the user.
    fn keep_parent(&self, bucket: &str, key: &[u8]) {
        let Some(end) = key.iter().rposition(|&b| b == b'/') else {
            return;
        };
        if matches!(self.is_folder(bucket, &key[..end]), Ok(false)) {
            // Nothing is lost without it, and it may not be allowed.
            let _ = self.mark(bucket, &key[..=end]);
        }
    }

    fn drop_key(&self, bucket: &str, key: &[u8]) -> io::Result<()> {
        self.ask("DELETE", bucket, target(key, &[]), Vec::new(), Body::None)
            .map(drop)
    }

    /// Deletes a file, or a folder with nothing in it.
    pub fn remove(&self, path: &[u8]) -> io::Result<()> {
        let (bucket, key) = parts(path);
        if self.there(&bucket, key)? != There::Folder {
            self.drop_key(&bucket, key)?;
            self.keep_parent(&bucket, key);
            return Ok(());
        }
        let own = as_folder(key);
        let mut more = false;
        self.keys(&bucket, &own, false, 2, &mut |keys| {
            more |= keys.iter().any(|found| found.key != own);
            false
        })?;
        match more {
            true => return Err(ErrorKind::DirectoryNotEmpty.into()),
            false => self.drop_key(&bucket, &own)?,
        }
        self.keep_parent(&bucket, key);
        Ok(())
    }

    /// Deletes an item with all that is in it. Gives what is still there.
    pub fn delete(
        &self,
        path: &[u8],
        go_on: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<Vec<(Vec<u8>, io::Error)>> {
        let (bucket, key) = parts(path);
        if self.there(&bucket, key)? != There::Folder {
            self.drop_key(&bucket, key)?;
            self.keep_parent(&bucket, key);
            return Ok(Vec::new());
        }
        let own = as_folder(key);
        let full = |key: &[u8]| [b"/", bucket.as_bytes(), b"/", key].concat();
        let (mut failed, mut broken, mut done) = (Vec::new(), None, 0);
        // What is deleted meanwhile does not disturb the list.
        self.keys(&bucket, &own, false, 1000, &mut |keys| {
            if !go_on(done) {
                return false;
            }
            done += keys.len() as u64;
            // Some services have real folders, which must be empty first.
            let keys: Vec<Vec<u8>> = keys.into_iter().rev().map(|key| key.key).collect();
            match self.drop_keys(&bucket, &keys) {
                Ok(more) => failed.extend(more),
                Err(error) => broken = Some(error),
            }
            broken.is_none()
        })?;
        self.keep_parent(&bucket, key);
        match broken {
            Some(error) => Err(error),
            None => Ok(failed.into_iter().map(|(k, e)| (full(&k), e)).collect()),
        }
    }

    /// Deletes up to 1000 keys. Gives those that are still there.
    fn drop_keys(&self, bucket: &str, keys: &[Vec<u8>]) -> io::Result<Vec<(Vec<u8>, io::Error)>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let in_xml = |key: &[u8]| {
            let key = String::from_utf8_lossy(key).into_owned();
            let mut text = String::new();
            for c in key.chars() {
                match c {
                    '&' => text.push_str("&amp;"),
                    '<' => text.push_str("&lt;"),
                    '>' => text.push_str("&gt;"),
                    c if c < ' ' => text.push_str(&format!("&#{};", u32::from(c))),
                    c => text.push(c),
                }
            }
            text
        };
        let mut text = "<Delete><Quiet>true</Quiet>".to_owned();
        for key in keys {
            text.push_str(&format!("<Object><Key>{}</Key></Object>", in_xml(key)));
        }
        text.push_str("</Delete>");
        let sum = dav::base64(&Sha256::digest(text.as_bytes()));
        let headers = vec![
            ("Content-Type", "application/xml".to_owned()),
            ("x-amz-checksum-sha256", sum),
        ];
        let all = target(b"", &[("delete", "")]);
        let asked = self.ask("POST", bucket, all, headers, Body::Text(&text));
        let answer = match asked {
            Ok((_, answer)) => answer,
            Err(error) if matches!(error.kind(), ErrorKind::Unsupported | ErrorKind::Other) => {
                // Not every service can do it for many, or wants another sum.
                let mut failed = Vec::new();
                for key in keys {
                    if let Err(error) = self.drop_key(bucket, key) {
                        if is_lost(&error) {
                            return Err(error);
                        }
                        failed.push((key.clone(), error));
                    }
                }
                return Ok(failed);
            }
            Err(error) => return Err(error),
        };
        let mut failed = Vec::new();
        let (mut key, mut code, mut message) = (Vec::new(), String::new(), String::new());
        walk(&answer, &mut |open, said| match open {
            [.., "Error", "Key"] => said.as_bytes().clone_into(&mut key),
            [.., "Error", "Code"] => said.clone_into(&mut code),
            [.., "Error", "Message"] => said.clone_into(&mut message),
            [.., "Error"] => {
                let error = refused(&code, &message, 500, bucket);
                failed.push((std::mem::take(&mut key), error));
            }
            _ => {}
        })?;
        Ok(failed)
    }

    /// Lets the service copy a file, over what is at `to`.
    pub fn copy(
        &self,
        path: &[u8],
        to: &[u8],
        size: u64,
        told: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let ((from, key), (bucket, to)) = (parts(path), parts(to));
        self.copy_key((&from, key), (&bucket, to), size, told)
    }

    fn copy_key(
        &self,
        (from, key): (&str, &[u8]),
        (bucket, to): (&str, &[u8]),
        size: u64,
        told: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let stopped = || io::Error::other("Stopped.");
        if !told(0) {
            return Err(stopped());
        }
        let source = ("x-amz-copy-source", format!("/{from}{}", target(key, &[])));
        if size <= COPY_AT_ONCE {
            let place = target(to, &[]);
            return self
                .ask("PUT", bucket, place, vec![source], Body::None)
                .map(drop);
        }
        self.in_parts(bucket, to, false, &mut |upload| {
            let mut tags = Vec::new();
            for (number, start) in (1..).zip((0..size).step_by(COPY_PART as usize)) {
                let number = number.to_string();
                let query = [("partNumber", &number[..]), ("uploadId", upload)];
                let end = (start + COPY_PART).min(size);
                let range = format!("bytes={start}-{}", end - 1);
                let headers = vec![source.clone(), ("x-amz-copy-source-range", range)];
                let place = target(to, &query);
                let (_, answer) = self.ask("PUT", bucket, place, headers, Body::None)?;
                tags.push(self::told(&answer, "ETag").ok_or_else(dav::garbled)?);
                if !told(end) {
                    return Err(stopped());
                }
            }
            Ok(tags)
        })
    }

    /// Gives an item another name, by copying it there. With `replace` a file at
    /// `to` goes. The old one stays until all copies are there.
    pub fn rename(&self, path: &[u8], to: &[u8], replace: bool) -> io::Result<()> {
        let ((from, key), (bucket, to)) = (parts(path), parts(to));
        let what = self.there(&from, key)?;
        match self.there(&bucket, to) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(There::File(_)) if replace && what != There::Folder => {}
            Ok(_) => return Err(ErrorKind::AlreadyExists.into()),
        }
        if let There::File(size) = what {
            self.copy_key((&from, key), (&bucket, to), size, &mut |_| true)?;
            self.drop_key(&from, key)?;
            self.keep_parent(&from, key);
            return Ok(());
        }
        let (own, target) = (as_folder(key), as_folder(to));
        let mut all: Vec<Key> = Vec::new();
        self.keys(&from, &own, false, 1000, &mut |keys| {
            all.extend(keys);
            true
        })?;
        let new = |key: &Key| [&target[..], &key.key[own.len()..]].concat();
        let (next, stop) = (AtomicUsize::new(0), AtomicBool::new(false));
        let failed = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..WORKERS.min(all.len()) {
                scope.spawn(|| {
                    while let Some(key) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let (source, place) = ((&from[..], &key.key[..]), new(key));
                        let size = key.size.unwrap_or(0);
                        let copied = match size {
                            // Not every service copies what stands for a folder.
                            0 if key.key.ends_with(b"/") => self.mark(&bucket, &place),
                            _ => self.copy_key(source, (&bucket, &place), size, &mut |_| true),
                        };
                        if let Err(error) = copied {
                            stop.store(true, Ordering::Relaxed);
                            *failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
                        }
                    }
                });
            }
        });
        let failed = failed.into_inner().unwrap_or_else(PoisonError::into_inner);
        let (mut gone, result) = match failed {
            // Nothing was there before, so all of it is ours.
            Some(error) => (
                (&bucket, all.iter().map(new).collect::<Vec<_>>()),
                Err(error),
            ),
            None => (
                (&from, all.into_iter().map(|key| key.key).collect()),
                Ok(()),
            ),
        };
        let mut left = 0;
        gone.1.reverse();
        for keys in gone.1.chunks(1000) {
            left += self.drop_keys(gone.0, keys)?.len();
        }
        if result.is_ok() {
            self.keep_parent(&from, key);
        }
        match (result, left) {
            (Ok(()), 1..) => Err(io::Error::other(format!(
                "It has its new name, but {left} files are still under the old one, too."
            ))),
            (result, _) => result,
        }
    }
}

#[derive(Debug, Default)]
struct Key {
    key: Vec<u8>,
    size: Option<u64>,
    modified: Option<SystemTime>,
}

fn item(name: &[u8], kind: EntryKind, size: u64, modified: Option<SystemTime>) -> Entry {
    let attributes = Attributes {
        hidden: name.starts_with(b"."),
        ..Attributes::default()
    };
    Entry::new(shown_name(name).into(), kind, size, modified, attributes).exact()
}

fn folder(name: &[u8], modified: Option<SystemTime>) -> Entry {
    item(name, EntryKind::Directory, 0, modified)
}

fn file(name: &[u8], size: u64, modified: Option<SystemTime>) -> Entry {
    item(name, EntryKind::File, size, modified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn keys() -> Keys {
        Keys::parse(
            r#"{"Version": 1, "AccessKeyId": "AKIAIOSFODNN7EXAMPLE",
                "SecretAccessKey": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"}"#,
        )
        .unwrap()
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// The examples of Amazon's own description.
    #[test]
    fn requests_are_signed_as_amazon_does() {
        let now = at(1_369_353_600);
        assert_eq!(compact_date(now), "20130524T000000Z");
        assert_eq!(compact_date(at(951_782_400)), "20000229T000000Z");
        let examples = [
            (
                "/?lifecycle=",
                "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543",
            ),
            (
                "/?max-keys=2&prefix=J",
                "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7",
            ),
        ];
        for (target, proof) in examples {
            let request = Request {
                method: "GET",
                target: target.to_owned(),
                headers: Vec::new(),
                body: Body::None,
            };
            let host = "examplebucket.s3.amazonaws.com";
            let added = signature(&request, host, "us-east-1", &keys(), now);
            let (name, value) = added.last().unwrap();
            assert_eq!(*name, "Authorization");
            let end =
                format!("SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={proof}");
            assert!(value.ends_with(&end), "{value}");
        }
    }

    #[test]
    fn keys_are_read_and_not_shown() {
        let text = "{\"Version\": 1, \"AccessKeyId\": \"A\", \"SecretAccessKey\": \"B\\/\\u0041\\\"\",\n \
                    \"SessionToken\": \"C\", \"Expiration\": \"2030-01-02T05:04:05+02:00\"}";
        let keys = Keys::parse(text).unwrap();
        assert_eq!((&keys.id[..], &keys.secret[..]), ("A", "B/A\""));
        assert_eq!(keys.token.as_deref(), Some("C"));
        let until = iso_date("2030-01-02T03:04:05Z").unwrap();
        assert_eq!(keys.until, Some(until));
        assert!(keys.are_fresh(until - Duration::from_secs(301)));
        assert!(!keys.are_fresh(until - Duration::from_secs(299)));
        assert_eq!(format!("{keys:?}"), "Keys { .. }");
        for bad in ["", "{", "{\"AccessKeyId\": \"A\"}", "{\"AccessKeyId", "[]"] {
            assert!(Keys::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(
            iso_date("2009-10-12T17:50:30.000Z"),
            Some(at(1_255_369_830))
        );
        assert_eq!(iso_date("2009-13-12T17:50:30Z"), None);
        assert_eq!(iso_date("nonsense"), None);
    }

    #[test]
    fn buckets_have_their_addresses() {
        let of = |endpoint, region, bucket| {
            let address = address(endpoint, region, bucket).unwrap();
            let scheme = if address.secure { "https" } else { "http" };
            format!("{scheme}://{}{}", address.name(), address.path)
        };
        let central = "eu-central-1";
        assert_eq!(
            of(None, central, ""),
            "https://s3.eu-central-1.amazonaws.com"
        );
        assert_eq!(
            of(None, central, "photos"),
            "https://photos.s3.eu-central-1.amazonaws.com"
        );
        assert_eq!(
            of(None, central, "my.photos"),
            "https://s3.eu-central-1.amazonaws.com/my.photos"
        );
        assert_eq!(
            of(None, "cn-north-1", "a"),
            "https://a.s3.cn-north-1.amazonaws.com.cn"
        );
        let own = Some("http://127.0.0.1:8333/");
        assert_eq!(of(own, central, "a"), "http://127.0.0.1:8333/a");
        assert_eq!(of(own, central, ""), "http://127.0.0.1:8333");
        let own = Some("https://x.example.com/s3");
        assert_eq!(of(own, central, "a"), "https://x.example.com/s3/a");
        for bad in ["x.example.com", "ftp://x", "https://", "https://x:port"] {
            assert!(address(Some(bad), central, "a").is_none(), "{bad}");
        }
    }

    /// Gives prepared answers, and remembers what was asked.
    struct Prepared {
        answers: Mutex<Vec<(u16, &'static str, String)>>,
        asked: Mutex<Vec<String>>,
    }

    impl Prepared {
        fn new(answers: &[(u16, &'static str, &str)]) -> Self {
            let answers = answers.iter().rev();
            let answers = answers.map(|(s, h, t)| (*s, *h, (*t).to_owned())).collect();
            Self {
                answers: Mutex::new(answers),
                asked: Mutex::default(),
            }
        }

        fn asked(&self) -> Vec<String> {
            assert!(self.answers.lock().unwrap().is_empty(), "too few requests");
            std::mem::take(&mut *self.asked.lock().unwrap())
        }
    }

    impl Store for Prepared {
        fn send(
            &self,
            bucket: &str,
            request: &mut Request,
            each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
        ) -> io::Result<Reply> {
            let mut asked = format!("{} {bucket}{}", request.method, request.target);
            for (name, value) in &request.headers {
                if name.starts_with("x-amz-copy") || name.starts_with("If-") || *name == "Range" {
                    asked.push_str(&format!(" {name}={value}"));
                }
            }
            match &mut request.body {
                Body::None => {}
                Body::Text(text) => asked.push_str(&format!(" {text}")),
                Body::File(from, size) => {
                    from.seek(SeekFrom::Start(0))?;
                    let sent = io::copy(from, &mut io::sink())?;
                    assert_eq!(sent, *size);
                    asked.push_str(&format!(" {size} bytes"));
                }
            }
            self.asked.lock().unwrap().push(asked);
            let answer = self.answers.lock().unwrap().pop();
            let (status, headers, text) = answer.expect("one more answer");
            if status == 0 {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            let headers = headers.lines().filter_map(|line| line.split_once(": "));
            let mut reply = Reply {
                status,
                headers: headers.map(|(n, v)| (n.into(), v.into())).collect(),
                ..Reply::default()
            };
            match status {
                200..300 => each(&reply, text.as_bytes())?,
                _ => reply.text = text.into_bytes(),
            }
            Ok(reply)
        }
    }

    fn page(inner: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?>\n<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/\">\
             <EncodingType>url</EncodingType>{inner}</ListBucketResult>"
        )
    }

    const NONE: (u16, &str, &str) = (404, "", "");

    #[test]
    fn folders_are_listed_page_by_page() {
        let first = page(
            "<IsTruncated>true</IsTruncated><NextContinuationToken>a/b+c=</NextContinuationToken>\
             <Contents><Key>my+dir/</Key><Size>0</Size></Contents>\
             <Contents><Key>my+dir/%C3%BC%2B1.txt</Key><LastModified>2009-10-12T17:50:30.000Z\
             </LastModified><Size>5</Size><Owner><ID>7</ID></Owner></Contents>",
        );
        let second = page(
            "<IsTruncated>false</IsTruncated><CommonPrefixes><Prefix>my+dir/sub/</Prefix>\
             </CommonPrefixes><CommonPrefixes><Prefix>my+dir//</Prefix></CommonPrefixes>",
        );
        let store = Prepared::new(&[(200, "", &first), (200, "", &second)]);
        let mut found = Vec::new();
        let list = Client(&store).list(b"/b/my dir", &mut |entry| {
            let name = entry.name().to_string_lossy().into_owned();
            found.push((name, entry.is_dir(), entry.size(), entry.modified()));
            true
        });
        list.unwrap();
        assert_eq!(
            found,
            [
                ("ü+1.txt".to_owned(), false, 5, Some(at(1_255_369_830))),
                ("sub".to_owned(), true, 0, None),
            ]
        );
        let asked = store.asked();
        let start = "GET b/?";
        let rest = "delimiter=%2F&encoding-type=url&list-type=2&max-keys=1000&prefix=my%20dir%2F";
        assert_eq!(asked[0], format!("{start}{rest}"));
        assert_eq!(
            asked[1],
            format!("{start}continuation-token=a%2Fb%2Bc%3D&{rest}")
        );

        // Nothing begins with it: there is no such folder. A bucket may be empty.
        let store = Prepared::new(&[(200, "", &page("")), (200, "", &page(""))]);
        let missing = Client(&store).list(b"/b/none", &mut |_| true).unwrap_err();
        assert_eq!(missing.kind(), ErrorKind::NotFound);
        Client(&store).list(b"/b", &mut |_| true).unwrap();
    }

    #[test]
    fn buckets_are_folders() {
        let text = "<ListAllMyBucketsResult><Buckets><Bucket><Name>a</Name><CreationDate>\
                    2009-10-12T17:50:30.000Z</CreationDate></Bucket><Bucket><Name>b.c</Name>\
                    </Bucket></Buckets><Owner><ID>me</ID></Owner></ListAllMyBucketsResult>";
        let store = Prepared::new(&[(200, "", text)]);
        let mut names = Vec::new();
        let list = Client(&store).list(b"/", &mut |entry| {
            assert!(entry.is_dir());
            names.push(entry.name().to_owned());
            true
        });
        list.unwrap();
        assert_eq!(names, ["a", "b.c"]);
        assert_eq!(store.asked(), ["GET /"]);
        // They are not for this program to make or delete.
        let store = Prepared::new(&[]);
        for done in [
            Client(&store).make_folder(b"/new"),
            Client(&store).remove(b"/a"),
            Client(&store).delete(b"/a", &mut |_| true).map(drop),
            Client(&store).rename(b"/a", b"/c", false),
            Client(&store).write(b"/file", 0, true, &mut io::empty()),
        ] {
            assert_eq!(done.unwrap_err().kind(), ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn a_large_file_goes_up_in_parts() {
        let size = PART * 2 + 5;
        let mut file = Cursor::new(vec![7u8; size as usize]);
        let begun = "<X><UploadId>u/1</UploadId></X>";
        let done = [
            (200, "", begun),
            (200, "ETag: \"1\"", ""),
            // The connection breaks once.
            (0, "", ""),
            (200, "ETag: \"2\"", ""),
            (200, "ETag: \"3\"", ""),
            (200, "", "<CompleteMultipartUploadResult/>"),
        ];
        let store = Prepared::new(&done);
        Client(&store)
            .write(b"/b/x.PNG", size, true, &mut file)
            .unwrap();
        let part =
            |n: u8, size: u64| format!("PUT b/x.PNG?partNumber={n}&uploadId=u%2F1 {size} bytes");
        let end = "POST b/x.PNG?uploadId=u%2F1 If-None-Match=* <CompleteMultipartUpload>\
                   <Part><PartNumber>1</PartNumber><ETag>\"1\"</ETag></Part>\
                   <Part><PartNumber>2</PartNumber><ETag>\"2\"</ETag></Part>\
                   <Part><PartNumber>3</PartNumber><ETag>\"3\"</ETag></Part>\
                   </CompleteMultipartUpload>";
        let asked = [
            "POST b/x.PNG?uploads=".to_owned(),
            part(1, PART),
            part(2, PART),
            part(2, PART),
            part(3, 5),
            end.to_owned(),
        ];
        assert_eq!(store.asked(), asked);

        // What fails leaves no parts behind, also when it says "200" first.
        let error = "<?xml version=\"1.0\"?><Error><Code>InternalError</Code>\
                     <Message>Try again.</Message></Error>";
        let store = Prepared::new(&[
            (200, "", begun),
            (200, "ETag: \"1\"", ""),
            (200, "ETag: \"2\"", ""),
            (200, "ETag: \"3\"", ""),
            (200, "", error),
            (204, "", ""),
        ]);
        let failed = Client(&store).write(b"/b/x", size, true, &mut file);
        assert_eq!(
            failed.unwrap_err().to_string(),
            "Try again. (InternalError)"
        );
        assert_eq!(store.asked().last().unwrap(), "DELETE b/x?uploadId=u%2F1");
        assert_eq!(kind_of(b"dir.png/x"), "application/octet-stream");
    }

    #[test]
    fn a_new_file_replaces_nothing() {
        let taken = "<Error><Code>PreconditionFailed</Code></Error>";
        let unknown = "<Error><Code>NotImplemented</Code></Error>";
        let store = Prepared::new(&[(412, "", taken), (501, "", unknown), (200, "", "")]);
        let write = || Client(&store).write(b"/b/a", 2, true, &mut Cursor::new(b"ab"));
        assert_eq!(write().unwrap_err().kind(), ErrorKind::AlreadyExists);
        // Not every service knows how to look.
        write().unwrap();
        let first = "PUT b/a If-None-Match=* 2 bytes";
        assert_eq!(store.asked(), [first, first, "PUT b/a 2 bytes"]);
    }

    #[test]
    fn renaming_a_folder_copies_first_and_deletes_then() {
        let one = page("<Contents><Key>d/a</Key><Size>0</Size></Contents>");
        let gone = "<DeleteResult></DeleteResult>";
        let store = Prepared::new(&[
            NONE,
            (200, "", &one),
            NONE,
            (200, "", &page("")),
            (200, "", &one),
            (200, "", "<CopyObjectResult/>"),
            (200, "", gone),
        ]);
        Client(&store).rename(b"/b/d", b"/b/e f", false).unwrap();
        let asked = store.asked();
        assert_eq!(asked[5], "PUT b/e%20f/a x-amz-copy-source=/b/d/a");
        let text = "<Delete><Quiet>true</Quiet><Object><Key>d/a</Key></Object></Delete>";
        assert_eq!(asked[6], format!("POST b/?delete= {text}"));

        // When a copy fails, the copies go, and the old ones stay.
        let refused = "<Error><Code>AccessDenied</Code></Error>";
        let store = Prepared::new(&[
            NONE,
            (200, "", &one),
            NONE,
            (200, "", &page("")),
            (200, "", &one),
            (403, "", refused),
            (200, "", gone),
        ]);
        let failed = Client(&store).rename(b"/b/d", b"/b/e", false).unwrap_err();
        assert_eq!(failed.kind(), ErrorKind::PermissionDenied);
        assert!(store.asked()[6].contains("<Key>e/a</Key>"));
    }

    #[test]
    fn deleting_the_last_file_leaves_its_folder() {
        let store = Prepared::new(&[
            (200, "Content-Length: 3", ""),
            (200, "", &page("")),
            (204, "", ""),
            (200, "", &page("")),
            (200, "", ""),
        ]);
        Client(&store).remove(b"/b/d/a").unwrap();
        let asked = store.asked();
        assert_eq!(
            (&asked[0][..], &asked[2][..]),
            ("HEAD b/d/a", "DELETE b/d/a")
        );
        assert_eq!(asked[4], "PUT b/d/ 0 bytes");
        // Only empty folders are removed like this.
        let two = page("<Contents><Key>d/</Key></Contents><Contents><Key>d/a</Key></Contents>");
        let store = Prepared::new(&[NONE, (200, "", &two), (200, "", &two)]);
        let full = Client(&store).remove(b"/b/d").unwrap_err();
        assert_eq!(full.kind(), ErrorKind::DirectoryNotEmpty);
        // Some of many may stay.
        let left = "<DeleteResult><Error><Key>d/a</Key><Code>AccessDenied</Code>\
                    <Message>Access Denied</Message></Error></DeleteResult>";
        let store = Prepared::new(&[
            NONE,
            (200, "", &two),
            (200, "", &two),
            (200, "", left),
            (200, "", &two),
        ]);
        let failed = Client(&store).delete(b"/b/d", &mut |_| true).unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, b"/b/d/a");
        assert_eq!(failed[0].1.kind(), ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_very_large_file_is_copied_in_parts() {
        let part = "<CopyPartResult><ETag>&quot;1&quot;</ETag></CopyPartResult>";
        let mut answers = vec![(200, "", "<X><UploadId>u</UploadId></X>")];
        answers.extend([(200, "", part); 6]);
        answers.push((200, "", "<X/>"));
        let store = Prepared::new(&answers);
        let mut last = 0;
        let mut told = |bytes| {
            last = bytes;
            true
        };
        let size = COPY_AT_ONCE + 1;
        Client(&store)
            .copy(b"/b/a", b"/c/a", size, &mut told)
            .unwrap();
        assert_eq!(last, size);
        let asked = store.asked();
        assert!(
            asked[6].contains(&format!("bytes={0}-{0}", 5u64 << 30)),
            "{}",
            asked[6]
        );
        let stopped = Client(&store).copy(b"/b/a", b"/c/a", 1, &mut |_| false);
        assert!(stopped.is_err() && store.asked().is_empty());
    }

    #[test]
    fn refusals_say_what_to_do() {
        let of = |code: &str, status| refused(code, "Its own words.", status, "photos");
        assert!(
            of("NoSuchBucket", 404)
                .to_string()
                .contains("called photos")
        );
        assert!(
            of("ExpiredToken", 400)
                .to_string()
                .contains("aws sso login")
        );
        assert!(
            of("RequestTimeTooSkewed", 403)
                .to_string()
                .contains("clock")
        );
        assert!(
            of("AccessDenied", 403)
                .to_string()
                .contains("Its own words.")
        );
        assert_eq!(of("NoSuchKey", 404).kind(), ErrorKind::NotFound);
        let missing = "<Error><Code>NoSuchBucket</Code></Error>";
        let store = Prepared::new(&[(404, "", missing)]);
        assert!(Client(&store).stat(b"/nowhere").unwrap().is_none());
        assert_eq!(of("Odd", 400).to_string(), "Its own words. (Odd)");
        assert_eq!(of("", 404).kind(), ErrorKind::NotFound);
        // The answer about one file has no words, but that of a list has.
        let error = "<Error><Code>ExpiredToken</Code></Error>";
        let store = Prepared::new(&[(400, "", ""), (400, "", error)]);
        let failed = Client(&store).stat(b"/b/a").unwrap_err().to_string();
        assert!(failed.contains("expired"), "{failed}");
    }

    #[test]
    fn reading_goes_on_where_it_was() {
        let store = Prepared::new(&[
            (
                206,
                "Content-Range: bytes 2-4/5\nContent-Length: 3\nETag: x",
                "llo",
            ),
            (416, "", ""),
            (404, "", "<Error><Code>NoSuchKey</Code></Error>"),
        ]);
        let read = |from| {
            let mut text = Vec::new();
            let done = Client(&store).read(b"/b/a", from, &mut None, &mut |piece| {
                text.extend_from_slice(piece);
                Ok(())
            });
            done.map(|()| text)
        };
        assert_eq!(read(2).unwrap(), b"llo");
        assert_eq!(read(5).unwrap(), b"");
        assert_eq!(read(0).unwrap_err().kind(), ErrorKind::NotFound);
        assert_eq!(store.asked()[0], "GET b/a Range=bytes=2-");
    }
}
