//! RAR archives. The index is read here, from the headers in the file;
//! unpacking is left to the `UnRAR.exe` or `Rar.exe` of an installed WinRAR.
//!
//! That program only ever writes to a pipe. It gets no folder to unpack to,
//! so an archive cannot make it create files anywhere, and what comes
//! through the pipe is checked against the size and checksum in the index.
//! Its own listing is not used: older versions replace letters that are not
//! in the console's code page.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::entry::Attributes;
use crate::packed::{CHUNK, Each, Item, Run, Sink, encrypted, unsupported_kind};
use crate::zip::{LocalTime, crc32, damaged, decode_name, u16_at, u32_at, u64_at};

const SIGNATURE: &[u8] = b"Rar!\x1a\x07";
/// The format's own limit for a RAR 5 header.
const MAX_HEADER: u64 = 2 * 1024 * 1024;
const MAX_FILES: usize = 4_000_000;
/// Names on one command line, in UTF-16 units; Windows takes 32,767.
const MAX_NAMES: usize = 24_000;

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Plain,
    Encrypted,
    /// The same contents as another file in the archive.
    SameAs(String),
    Unknown,
}

#[derive(Debug, Clone)]
pub(crate) struct Packed {
    /// As the program knows it, with backslashes.
    name: String,
    pub size: u64,
    /// `None` when the archive has another kind of checksum.
    pub crc: Option<u32>,
    state: State,
}

/// The files of an archive in their order, which is the order they are
/// unpacked in.
#[derive(Debug, Default)]
pub(crate) struct Files {
    list: Vec<Packed>,
    solid: bool,
    /// The program prints something else than `list` when asked for all.
    odd: bool,
    /// Older versions of files, which are not shown.
    pub versions: usize,
}

pub(crate) fn is_rar(start: &[u8]) -> bool {
    start.starts_with(SIGNATURE)
}

struct Headers {
    file: BufReader<File>,
    at: u64,
    len: u64,
}

impl Headers {
    fn read(&mut self, count: u64) -> io::Result<Vec<u8>> {
        if count > MAX_HEADER || count > self.len - self.at {
            return Err(damaged("it ends too early"));
        }
        let mut bytes = vec![0; count as usize];
        self.file.read_exact(&mut bytes)?;
        self.at += count;
        Ok(bytes)
    }

    fn skip(&mut self, count: u64) -> io::Result<()> {
        if count > self.len - self.at {
            return Err(damaged("it ends too early"));
        }
        self.file
            .seek_relative(i64::try_from(count).map_err(io::Error::other)?)?;
        self.at += count;
        Ok(())
    }
}

/// Reads the headers of an archive of `len` bytes from its start.
pub(crate) fn read_index(
    file: File,
    len: u64,
    local: LocalTime,
    each: &mut Each,
) -> io::Result<Files> {
    let mut headers = Headers {
        file: BufReader::with_capacity(CHUNK, file),
        at: 0,
        len,
    };
    let mut files = Files::default();
    let start = headers.read(7)?;
    if start[6] == 0 {
        read_4(&mut headers, &mut files, local, each)?;
    } else if start[6] == 1 && headers.read(1)? == [0] {
        read_5(&mut headers, &mut files, each)?;
    } else {
        return Err(io::Error::other(
            "This RAR archive has a format that is not known here.",
        ));
    }
    Ok(files)
}

fn volume() -> io::Error {
    io::Error::other("This is one part of an archive in several files, which cannot be opened.")
}

fn locked() -> io::Error {
    io::Error::other("The names in this archive are protected with a password.")
}

impl Files {
    pub fn crc(&self, order: u32) -> Option<u32> {
        let file = self.list.get(order as usize)?;
        file.crc.filter(|_| file.state == State::Plain)
    }

    fn add(&mut self, file: Packed) -> io::Result<u32> {
        if self.list.len() >= MAX_FILES {
            return Err(io::Error::other(
                "The archive holds too many files to be opened.",
            ));
        }
        self.odd |= file.state != State::Plain;
        self.list.push(file);
        Ok(self.list.len() as u32 - 1)
    }
}

fn windows_attributes(bits: u64) -> Attributes {
    Attributes {
        read_only: bits & 1 != 0,
        hidden: bits & 2 != 0,
        system: bits & 4 != 0,
        reparse_point: bits & 0x400 != 0,
        archive: bits & 0x20 != 0,
    }
}

// ----- RAR 5 ---------------------------------------------------------------

/// Takes values from the start of a header.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn bytes(&mut self, count: u64) -> io::Result<&'a [u8]> {
        let parts = usize::try_from(count)
            .ok()
            .and_then(|count| self.0.split_at_checked(count));
        let (taken, rest) = parts.ok_or_else(|| damaged("a header is too short"))?;
        self.0 = rest;
        Ok(taken)
    }

    /// Seven bits per byte, the lowest first.
    fn number(&mut self) -> io::Result<u64> {
        let mut value = 0;
        for shift in (0..70).step_by(7) {
            let byte = self.bytes(1)?[0];
            value |= u64::from(byte & 0x7F).checked_shl(shift).unwrap_or(0);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(damaged("a header cannot be read"))
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32_at(self.bytes(4)?, 0))
    }
}

fn read_5(headers: &mut Headers, files: &mut Files, each: &mut Each) -> io::Result<()> {
    while headers.at < headers.len {
        let sum = u32_at(&headers.read(4)?, 0);
        // The size of the header is a number of up to three bytes.
        let mut raw = Vec::new();
        while raw.last().is_none_or(|b| b & 0x80 != 0) {
            if raw.len() == 3 {
                return Err(damaged("a header cannot be read"));
            }
            raw.extend(headers.read(1)?);
        }
        let size = Fields(&raw).number()?;
        raw.extend(headers.read(size)?);
        if crc32(0, &raw) != sum {
            return Err(damaged("a header has a wrong checksum"));
        }
        let mut fields = Fields(&raw[raw.len() - size as usize..]);
        let kind = fields.number()?;
        let flags = fields.number()?;
        let extra = if flags & 1 != 0 { fields.number()? } else { 0 };
        let data = if flags & 2 != 0 { fields.number()? } else { 0 };
        match kind {
            1 => {
                let flags = fields.number()?;
                if flags & 1 != 0 {
                    return Err(volume());
                }
                files.solid = flags & 4 != 0;
            }
            2 => file_5(fields, extra, files, each)?,
            4 => return Err(locked()),
            5 => return Ok(()),
            _ => {}
        }
        headers.skip(data)?;
    }
    // Without the block for the end it may have been cut off between files.
    Err(damaged("it ends too early"))
}

fn from_filetime(ticks: u64) -> Option<SystemTime> {
    let since = ticks.checked_sub(116_444_736_000_000_000)?;
    UNIX_EPOCH.checked_add(Duration::from_nanos(since.checked_mul(100)?))
}

fn from_unix(seconds: u32) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds.into()))
}

fn file_5(mut fields: Fields, extra: u64, files: &mut Files, each: &mut Each) -> io::Result<()> {
    let main = (fields.0.len() as u64)
        .checked_sub(extra)
        .ok_or_else(|| damaged("a header is too short"))?;
    let mut head = Fields(fields.bytes(main)?);
    let flags = head.number()?;
    let folder = flags & 1 != 0;
    let size = head.number()?;
    let bits = head.number()?;
    let mut modified = if flags & 2 != 0 {
        from_unix(head.u32()?)
    } else {
        None
    };
    let crc = if flags & 4 != 0 {
        Some(head.u32()?)
    } else {
        None
    };
    head.number()?;
    let unix = head.number()? == 1;
    let len = head.number()?;
    let name = String::from_utf8_lossy(head.bytes(len)?).into_owned();
    let mut attributes = match unix {
        true => Attributes::default(),
        false => windows_attributes(bits),
    };
    let mut state = match flags & 8 {
        0 => State::Plain,
        _ => State::Unknown,
    };
    while !fields.0.is_empty() {
        let len = fields.number()?;
        let mut record = Fields(fields.bytes(len)?);
        match record.number()? {
            1 => state = State::Encrypted,
            3 => {
                let flags = record.number()?;
                if flags & 2 != 0 {
                    modified = if flags & 1 != 0 {
                        from_unix(record.u32()?)
                    } else {
                        from_filetime(u64_at(record.bytes(8)?, 0))
                    };
                }
            }
            4 => {
                files.versions += 1;
                files.odd = true;
                return Ok(());
            }
            5 => {
                let kind = record.number()?;
                record.number()?;
                let len = record.number()?;
                let target = String::from_utf8_lossy(record.bytes(len)?).replace('/', "\\");
                match kind {
                    4 | 5 => state = State::SameAs(target),
                    _ => {
                        attributes.reparse_point = true;
                        state = State::Unknown;
                    }
                }
            }
            _ => {}
        }
    }
    let order = if folder {
        0
    } else {
        files.add(Packed {
            name: name.replace('/', "\\"),
            size,
            crc,
            state,
        })?
    };
    each(Item {
        name,
        folder,
        size,
        modified,
        attributes,
        order,
    })
}

// ----- RAR 1.5 to 4 --------------------------------------------------------

fn read_4(
    headers: &mut Headers,
    files: &mut Files,
    local: LocalTime,
    each: &mut Each,
) -> io::Result<()> {
    // The block for the end is missing in old archives.
    while headers.at < headers.len {
        let mut raw = headers.read(7)?;
        let (kind, flags, size) = (raw[2], u16_at(&raw, 3), u64::from(u16_at(&raw, 5)));
        let rest = size
            .checked_sub(7)
            .ok_or_else(|| damaged("a header is too short"))?;
        raw.extend(headers.read(rest)?);
        let checked = matches!(kind, 0x74 | 0x7A | 0x7B);
        if checked && crc32(0, &raw[2..]) as u16 != u16_at(&raw, 0) {
            return Err(damaged("a header has a wrong checksum"));
        }
        let mut data = 0;
        if flags & 0x8000 != 0 || matches!(kind, 0x74 | 0x7A) {
            data = u64::from(u32_at(Fields(&raw[7..]).bytes(4)?, 0));
        }
        match kind {
            0x73 => {
                if flags & 1 != 0 {
                    return Err(volume());
                }
                if flags & 0x80 != 0 {
                    return Err(locked());
                }
                files.solid = flags & 8 != 0;
            }
            0x74 | 0x7A => {
                if flags & 0x100 != 0 && raw.len() >= 36 {
                    data |= u64::from(u32_at(&raw, 32)) << 32;
                }
                if kind == 0x74 {
                    file_4(&raw, flags, files, local, each)?;
                }
            }
            0x7B => return Ok(()),
            0x72..=0x7A => {}
            _ => return Err(damaged("a header cannot be read")),
        }
        headers.skip(data)?;
    }
    Ok(())
}

fn file_4(
    raw: &[u8],
    flags: u16,
    files: &mut Files,
    local: LocalTime,
    each: &mut Each,
) -> io::Result<()> {
    let mut fields = Fields(raw);
    let head = fields.bytes(32)?;
    let mut size = u64::from(u32_at(head, 11));
    let host = head[15];
    let crc = u32_at(head, 16);
    let (time, date) = (u16_at(head, 20), u16_at(head, 22));
    let bits = u32_at(head, 28);
    if flags & 0x100 != 0 {
        fields.u32()?;
        size |= u64::from(fields.u32()?) << 32;
    }
    let raw_name = fields.bytes(u16_at(head, 26).into())?;
    if flags & 0x400 != 0 {
        fields.bytes(8)?;
    }
    if flags & 0x800 != 0 {
        files.versions += 1;
        files.odd = true;
        return Ok(());
    }
    let name = match raw_name.iter().position(|&b| b == 0) {
        Some(end) if flags & 0x200 != 0 => wide_name(&raw_name[..end], &raw_name[end + 1..])
            .ok_or_else(|| damaged("a name cannot be read"))?,
        _ => decode_name(raw_name, None),
    };
    let mut modified = local([
        1980 + (date >> 9),
        date >> 5 & 15,
        date & 31,
        time >> 11,
        time >> 5 & 63,
        (time & 31) * 2,
    ]);
    if flags & 0x1000 != 0 {
        modified = modified.and_then(|t| t.checked_add(finer(&mut fields)?));
    }
    let unix = host == 3;
    let folder = flags & 0xE0 == 0xE0 || !unix && bits & 0x10 != 0;
    let mut attributes = match unix {
        true => Attributes::default(),
        false => windows_attributes(bits.into()),
    };
    let link = unix && bits & 0xF000 == 0xA000;
    attributes.reparse_point |= link;
    let state = match () {
        () if flags & 4 != 0 => State::Encrypted,
        // Parts of other files, though this is no volume.
        () if link || flags & 3 != 0 => State::Unknown,
        () => State::Plain,
    };
    let order = if folder {
        0
    } else {
        files.add(Packed {
            name: name.replace('/', "\\"),
            size,
            crc: Some(crc),
            state,
        })?
    };
    each(Item {
        name,
        folder,
        size,
        modified,
        attributes,
        order,
    })
}

/// What the two seconds of the usual time leave out.
fn finer(fields: &mut Fields) -> Option<Duration> {
    let bits = u16_at(fields.bytes(2).ok()?, 0) >> 12;
    let mut ticks = 0u64;
    if bits & 8 != 0 {
        let count = usize::from(bits & 3);
        for (i, &byte) in fields.bytes(count as u64).ok()?.iter().enumerate() {
            ticks |= u64::from(byte) << ((i + 3 - count) * 8);
        }
        if bits & 4 != 0 {
            ticks += 10_000_000;
        }
    }
    Some(Duration::from_nanos(ticks * 100))
}

/// A name in Unicode, kept as its differences from the plain one.
fn wide_name(plain: &[u8], packed: &[u8]) -> Option<String> {
    let mut bytes = packed.iter().copied();
    let high = u16::from(bytes.next()?) << 8;
    let mut wide: Vec<u16> = Vec::new();
    'all: while let Some(flags) = bytes.next() {
        for shift in [6, 4, 2, 0] {
            let Some(byte) = bytes.next() else { break 'all };
            match flags >> shift & 3 {
                0 => wide.push(byte.into()),
                1 => wide.push(high | u16::from(byte)),
                2 => wide.push(u16::from(byte) | u16::from(bytes.next()?) << 8),
                _ => {
                    let other = byte & 0x80 != 0;
                    let add = if other { bytes.next()? } else { 0 };
                    let above = if other { high } else { 0 };
                    for _ in 0..(byte & 0x7F) + 2 {
                        let same = *plain.get(wide.len())?;
                        wide.push(above | u16::from(same.wrapping_add(add)));
                    }
                }
            }
        }
    }
    Some(String::from_utf16_lossy(&wide))
}

// ----- Unpacking -----------------------------------------------------------

/// The program to unpack with, from what the settings say: WinRAR's folder,
/// or one of its programs.
pub fn program(setting: &str) -> Option<PathBuf> {
    let path = Path::new(setting.trim().trim_matches('"').trim());
    if !path.is_absolute() {
        return None;
    }
    let folder = match path.file_name() {
        // The one with windows prints nothing.
        Some(name) if name.eq_ignore_ascii_case("winrar.exe") => path.parent()?,
        _ if path.is_file() => return Some(path.to_path_buf()),
        _ => path,
    };
    ["UnRAR.exe", "Rar.exe"]
        .iter()
        .map(|name| folder.join(name))
        .find(|path| path.is_file())
}

/// `Rar.exe`, which can also pack, in the folder that is set.
pub fn packer(setting: &str) -> Option<PathBuf> {
    let found = program(setting)?.with_file_name("Rar.exe");
    found.is_file().then_some(found)
}

/// Checks all checksums in an archive.
pub(crate) fn test(program: &Path, archive: &Path, go_on: &dyn Fn() -> bool) -> io::Result<()> {
    let mut command = Command::new(program);
    command
        .args(["t", "-cfg-", "-inul", "-p-", "-y", "--"])
        .arg(archive)
        .env_remove("RAR")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return match status.success() {
                true => Ok(()),
                false => Err(io::Error::other("The new archive is not as it should be.")),
            };
        }
        if !go_on() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(crate::packed::stopped());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Prints `names`, or everything when empty, one after another.
fn start(program: &Path, archive: &Path, names: &[&str]) -> io::Result<Run> {
    let mut command = Command::new(program);
    // Print; no settings of the user's own; no messages; no question for
    // a password; names that begin with "@" are no lists.
    command
        .args(["p", "-cfg-", "-inul", "-p-", "-@", "--"])
        .arg(archive)
        .args(names)
        .env_remove("RAR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|error| {
        let name = program.display();
        io::Error::new(error.kind(), format!("{name} cannot be started: {error}"))
    })?;
    let output = child.stdout.take();
    Run::start(Some(child), move |pieces| match output {
        Some(mut output) => pieces.send_all(&mut output),
        None => Ok(()),
    })
}

/// Unpacks file number `order` alone. Only when this succeeds were all the
/// pieces right.
pub(crate) fn unpack(
    program: Option<&Path>,
    archive: &Path,
    files: &Files,
    order: u32,
    each: &mut Sink,
) -> io::Result<()> {
    let missing = || damaged("this file is not in it");
    let mut file = files.list.get(order as usize).ok_or_else(missing)?;
    if let State::SameAs(name) = &file.state {
        let first = |f: &&Packed| f.name == *name && !matches!(f.state, State::SameAs(_));
        file = files.list.iter().find(first).ok_or_else(missing)?;
    }
    match file.state {
        State::Plain => {}
        State::Encrypted => {
            return Err(encrypted());
        }
        _ => {
            return Err(unsupported_kind());
        }
    }
    let program = program.ok_or_else(|| {
        io::Error::other(
            "RAR archives are unpacked with WinRAR. Enter its folder in the settings file \
             (Edit settings file in the menu), for example:\nwinrar=C:\\Program Files\\WinRAR",
        )
    })?;
    if file.size == 0 {
        return Ok(());
    }
    let mut run = start(program, archive, &[&file.name])?;
    let crc = run.take(file.size, each)?;
    let status = run.finish(each)?;
    let whole = crc.is_some() && file.crc.is_none_or(|right| crc == Some(right));
    match status {
        Some(status) if whole && status.success() => Ok(()),
        None => Err(damaged("the size of this file is not as recorded")),
        Some(status) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "WinRAR could not unpack this file (code {}). The archive is damaged, or needs \
                 a newer WinRAR.",
                status.code().unwrap_or(-1)
            ),
        )),
    }
}

/// Unpacks many files of one archive with few starts of the program, when
/// they are asked for in their order.
#[derive(Debug, Default)]
pub(crate) struct Stream {
    archive: PathBuf,
    /// The files that will be asked for, in order.
    wanted: Vec<u32>,
    /// What the program still prints.
    coming: VecDeque<u32>,
    run: Option<Run>,
}

impl Stream {
    pub fn new(archive: PathBuf, mut wanted: Vec<u32>) -> Self {
        wanted.sort_unstable();
        Self {
            archive,
            wanted,
            coming: VecDeque::new(),
            run: None,
        }
    }

    /// Starts the program for `order` and some that follow; `false` when
    /// that is not worth it, or not safe.
    fn begin(&mut self, program: &Path, files: &Files, order: u32) -> io::Result<bool> {
        self.run = None;
        self.coming.clear();
        let file = |n: u32| files.list.get(n as usize);
        // The checksum tells whether the pieces were divided right.
        let fits = |n: &u32| {
            file(*n).is_some_and(|f| {
                f.state == State::Plain && f.crc.is_some() && !f.name.contains(['*', '?'])
            })
        };
        let from = self.wanted.partition_point(|&n| n < order);
        let wanted: Vec<u32> = self.wanted[from..].iter().copied().filter(fits).collect();
        if wanted.len() < 2 || wanted[0] != order {
            return Ok(false);
        }
        let bytes = |n: u32| file(n).map_or(0, |f| f.size);
        let all = files
            .list
            .iter()
            .fold(0, |sum: u64, f| sum.saturating_add(f.size));
        let sum = wanted
            .iter()
            .fold(0u64, |sum, &n| sum.saturating_add(bytes(n)));
        let mut names = Vec::new();
        if !files.odd && (files.solid || sum >= all / 2) {
            self.coming.extend(0..files.list.len() as u32);
        } else {
            let mut length = 0;
            for n in wanted {
                let Some(file) = file(n) else { break };
                length += file.name.encode_utf16().count() + 3;
                if length > MAX_NAMES && !names.is_empty() {
                    break;
                }
                names.push(file.name.as_str());
                self.coming.push_back(n);
            }
        }
        self.run = Some(start(program, &self.archive, &names)?);
        Ok(true)
    }

    /// Unpacks `order`. `false`: it did not work this way, and what `each`
    /// got is worthless. An error comes from `each`.
    pub fn next(
        &mut self,
        program: &Path,
        files: &Files,
        order: u32,
        each: &mut Sink,
    ) -> io::Result<bool> {
        if self.run.is_none() || !self.coming.contains(&order) {
            // Failing to start is reported by unpacking the file alone.
            if !self.begin(program, files, order).unwrap_or(false) {
                return Ok(false);
            }
        }
        let Some(mut run) = self.run.take() else {
            return Ok(false);
        };
        while let Some(next) = self.coming.pop_front() {
            let Some(file) = files.list.get(next as usize) else {
                break;
            };
            if next != order {
                if !run.skip(file.size, each)? {
                    break;
                }
                continue;
            }
            let right = run
                .take(file.size, each)?
                .is_some_and(|crc| Some(crc) == file.crc);
            if right && !self.coming.is_empty() {
                self.run = Some(run);
            }
            return Ok(right);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::Archives;
    use crate::job::Answer;
    use crate::loader::StdEnumerator;
    use crate::packed::tests::{Temp, tree, unpack_all};
    use crate::zip::Archive;
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    fn index(temp: &Temp, bytes: &[u8]) -> io::Result<Archive> {
        let path = temp.0.join("a.rar");
        std::fs::write(&path, bytes).unwrap();
        Archive::open(&path, |t| {
            Some(UNIX_EPOCH + Duration::from_secs(t[0].into()))
        })
    }

    fn number(mut value: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        while value > 0x7F {
            bytes.push(value as u8 | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    }

    /// A RAR 5 block from its fields, extra area and data.
    fn block_5(kind: u64, fields: &[u8], extra: &[u8], data: &[u8]) -> Vec<u8> {
        let mut head = number(kind);
        head.extend(number(3));
        head.extend(number(extra.len() as u64));
        head.extend(number(data.len() as u64));
        head.extend(fields);
        head.extend(extra);
        let mut raw = number(head.len() as u64);
        raw.extend(head);
        let mut block = crc32(0, &raw).to_le_bytes().to_vec();
        block.extend(raw);
        block.extend(data);
        block
    }

    fn record(kind: u64, fields: &[u8]) -> Vec<u8> {
        let mut body = number(kind);
        body.extend(fields);
        let mut record = number(body.len() as u64);
        record.extend(body);
        record
    }

    fn member_5(name: &str, folder: bool, extra: &[u8], data: &[u8]) -> Vec<u8> {
        let mut fields = number(4 | u64::from(folder));
        fields.extend(number(data.len() as u64));
        fields.extend(number(1));
        fields.extend(crc32(0, data).to_le_bytes());
        fields.extend([0, 0]);
        fields.extend(number(name.len() as u64));
        fields.extend(name.as_bytes());
        block_5(2, &fields, extra, data)
    }

    fn archive_5(main: u64, members: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = b"Rar!\x1a\x07\x01\x00".to_vec();
        bytes.extend(block_5(1, &number(main), &[], &[]));
        bytes.extend(members.concat());
        bytes.extend(block_5(5, &[0], &[], &[]));
        bytes
    }

    fn block_4(kind: u8, flags: u16, rest: &[u8], data: &[u8]) -> Vec<u8> {
        let mut body = vec![kind];
        body.extend(flags.to_le_bytes());
        body.extend((rest.len() as u16 + 7).to_le_bytes());
        body.extend(rest);
        let mut block = (crc32(0, &body) as u16).to_le_bytes().to_vec();
        block.extend(body);
        block.extend(data);
        block
    }

    fn member_4(name: &[u8], flags: u16, tail: &[u8], data: &[u8]) -> Vec<u8> {
        let mut rest = (data.len() as u32).to_le_bytes().to_vec();
        rest.extend((data.len() as u32).to_le_bytes());
        rest.push(2);
        rest.extend(crc32(0, data).to_le_bytes());
        rest.extend(((2024u32 - 1980) << 25 | 7 << 21 | 15 << 16u32).to_le_bytes());
        rest.extend([29, 0x30]);
        rest.extend((name.len() as u16).to_le_bytes());
        rest.extend(0x20u32.to_le_bytes());
        rest.extend(name);
        rest.extend(tail);
        block_4(0x74, flags | 0x8000, &rest, data)
    }

    fn archive_4(main: u16, members: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = b"Rar!\x1a\x07\x00".to_vec();
        bytes.extend(block_4(0x73, main, &[0; 6], &[]));
        bytes.extend(members.concat());
        bytes.extend(block_4(0x7B, 0x4000, &[], &[]));
        bytes
    }

    fn rar_of(archive: &Archive) -> &Files {
        match &archive.packed {
            Some(crate::packed::Files::Rar(files)) => files,
            _ => panic!("no RAR archive"),
        }
    }

    fn names(archive: &Archive, inside: &str) -> String {
        let mut names = Vec::new();
        archive
            .list(Path::new(inside), &mut |e| {
                names.push(e.name().to_string_lossy().into_owned());
                std::ops::ControlFlow::Continue(())
            })
            .unwrap();
        names.sort();
        names.join(" ")
    }

    fn sample_5() -> Vec<u8> {
        let ticks = 116_444_736_000_000_000u64 + 77 * 10_000_000;
        let mut time = number(2);
        time.extend(ticks.to_le_bytes());
        let mut same = number(5);
        same.extend(number(0));
        same.extend(number(9));
        same.extend(b"docs/one\xC3");
        archive_5(
            0,
            &[
                member_5("docs", true, &[], &[]),
                member_5("docs/Grüße 中文.txt", false, &record(3, &time), b"hello"),
                member_5("../evil", false, &[], b"no"),
                member_5("C:/evil", false, &[], b"no"),
                member_5("old.txt", false, &record(4, &[0, 1]), b"old"),
                member_5("secret", false, &record(1, &[0]), b"?"),
                member_5("copy", false, &record(5, &same), b""),
                member_5("link", false, &record(5, &[2, 0, 1, b'x']), b""),
            ],
        )
    }

    #[test]
    fn a_rar_5_index_is_read() {
        let temp = Temp::new("five");
        let archive = index(&temp, &sample_5()).unwrap();
        assert_eq!(names(&archive, ""), "copy docs link secret");
        assert_eq!(names(&archive, "docs"), "Grüße 中文.txt");
        let entry = archive.entry(Path::new("DOCS/grüße 中文.TXT")).unwrap();
        assert_eq!(entry.size(), 5);
        assert_eq!(entry.modified(), Some(UNIX_EPOCH + Duration::from_secs(77)));
        assert!(entry.attributes().read_only);
        let link = archive.entry(Path::new("link")).unwrap();
        assert!(link.attributes().reparse_point);
        assert_eq!((archive.unsafe_names, archive.duplicates), (2, 1));
        let files = rar_of(&archive);
        assert!(files.odd && !files.solid);
        assert_eq!(files.crc(0), Some(crc32(0, b"hello")));
    }

    #[test]
    fn a_rar_4_index_is_read() {
        let temp = Temp::new("four");
        // "ab" as it is, then 0x4E2D in full, then "cd" from the plain name.
        let wide = b"ab?cd\0\x4E\x0B\x61\x62\x2D\x4E\x00";
        let archive = index(
            &temp,
            &archive_4(
                8,
                &[
                    member_4(b"docs\\one.txt", 0x1000, &[0, 0xF0, 1, 2, 3], b"one"),
                    member_4(wide, 0x200, &[], b"wide"),
                    member_4(b"Gr\x81n", 0, &[], b"oem"),
                    member_4(b"dir", 0xE0, &[], b""),
                    member_4(b"old", 0x800, &[], b"old"),
                    member_4(b"pw", 4, &[], b"??"),
                ],
            ),
        )
        .unwrap();
        assert_eq!(names(&archive, ""), "Grün ab中cd dir docs pw");
        let one = archive.entry(Path::new("docs/one.txt")).unwrap();
        let finer = Duration::from_nanos(0x03_02_01 * 100);
        assert_eq!(
            one.modified(),
            Some(UNIX_EPOCH + Duration::from_secs(2025) + finer)
        );
        assert!(archive.entry(Path::new("dir")).unwrap().is_dir());
        assert!(rar_of(&archive).solid);
    }

    #[test]
    fn what_cannot_be_opened_says_why() {
        let temp = Temp::new("refused");
        let error = |bytes: &[u8]| index(&temp, bytes).unwrap_err().to_string();
        assert!(error(&archive_5(1, &[])).contains("several files"));
        assert!(error(&archive_4(1, &[])).contains("several files"));
        assert!(error(&archive_4(0x80, &[])).contains("password"));
        let mut locked = b"Rar!\x1a\x07\x01\x00".to_vec();
        locked.extend(block_5(4, &[0, 0, 15], &[], &[]));
        assert!(error(&locked).contains("password"));
        let whole = sample_5();
        assert!(error(&whole[..whole.len() - 12]).contains("damaged"));
        assert!(error(b"Rar!\x1a\x07\x02\x00").contains("format"));
        // No header may claim more than there is.
        let mut huge = b"Rar!\x1a\x07\x01\x00".to_vec();
        let mut head = number(2);
        head.extend(number(2));
        head.extend(number(u64::MAX));
        let mut raw = number(head.len() as u64);
        raw.extend(head);
        huge.extend(crc32(0, &raw).to_le_bytes());
        huge.extend(raw);
        assert!(error(&huge).contains("damaged"));
    }

    #[test]
    fn altered_headers_do_no_harm() {
        let temp = Temp::new("altered");
        let four = archive_4(
            0,
            &[member_4(b"a?\0\x4E\xC3\x80\x01", 0x1200, &[0, 0xF0], b"x")],
        );
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 1) as usize
        };
        let path = temp.0.join("a.rar");
        for round in 0..3000 {
            // Whole blocks of noise with a right checksum reach the furthest.
            let noise: Vec<u8> = (0..next() % 60).map(|_| next() as u8).collect();
            let bytes = match round % 3 {
                0 => archive_5(0, &[block_5(2, &noise, &[], &[])]),
                1 => archive_4(0, &[block_4(0x74, next() as u16, &noise, &[])]),
                _ => {
                    let mut bytes = four.clone();
                    let at = next() % bytes.len();
                    bytes[at] = next() as u8;
                    bytes
                }
            };
            std::fs::File::create(&path)
                .unwrap()
                .write_all(&bytes)
                .unwrap();
            let _ = Archive::open(&path, |_| None);
        }
    }

    #[test]
    fn without_winrar_the_contents_say_what_to_do() {
        let temp = Temp::new("without");
        index(&temp, &sample_5()).unwrap();
        let archives = Archives::new(Arc::new(StdEnumerator), |_| None);
        let error = |name: &str| {
            let path = temp.0.join("a.rar").join(name);
            let content = archives.content(&path, &AtomicBool::new(false));
            content.unwrap_err().to_string()
        };
        assert!(error("docs/Grüße 中文.txt").contains("winrar="));
        assert!(error("secret").contains("password"));
        assert!(error("link").contains("not supported"));
        assert_eq!(program(""), None);
        assert_eq!(program("UnRAR.exe"), None, "never from the search path");
        assert_eq!(program(&temp.0.display().to_string()), None);
        std::fs::write(temp.0.join("Rar.exe"), "").unwrap();
        let rar = Some(temp.0.join("Rar.exe"));
        assert_eq!(program(&format!("\"{}\\\"", temp.0.display())), rar);
        assert_eq!(
            program(&temp.0.join("WinRAR.exe").display().to_string()),
            rar
        );
    }

    // ----- With a real WinRAR ----------------------------------------------

    fn winrar() -> String {
        std::env::var("FERRUM_WINRAR").expect("FERRUM_WINRAR is the folder of WinRAR")
    }

    fn pack(temp: &Temp, archive: &str, switches: &[&str], what: &str) {
        let status = Command::new(Path::new(&winrar()).join("Rar.exe"))
            .args(["a", "-cfg-", "-inul", "-r"])
            .args(switches)
            .arg("--")
            .arg(temp.0.join(archive))
            .arg(what)
            .current_dir(temp.0.join("src"))
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    #[ignore = "needs WinRAR; run with FERRUM_WINRAR set to its folder"]
    fn real_archives_unpack_to_what_was_packed() {
        let temp = Temp::new("real");
        let src = temp.0.join("src");
        for folder in ["docs/deep/none", "many"] {
            std::fs::create_dir_all(src.join(folder)).unwrap();
        }
        for (name, text) in [
            ("docs/Grüße 中文.txt", "umlaut"),
            ("docs/empty", ""),
            ("a [1].txt", "brackets"),
            ("@x.txt", "at"),
            ("-y.txt", "dash"),
        ] {
            std::fs::write(src.join(name), text).unwrap();
        }
        for i in 0..600 {
            let text = format!("file {i} ").repeat(i % 97);
            std::fs::write(src.join(format!("many/some longer name {i}.txt")), text).unwrap();
        }
        std::fs::write(src.join("docs/deep/big.bin"), vec![7; 3_000_000]).unwrap();
        let mut expected = Vec::new();
        tree(&src, &src, &mut expected);
        for (name, switches) in [
            ("five.rar", &["-ma5"][..]),
            ("four.rar", &["-ma4"]),
            ("solid.rar", &["-ma5", "-s"]),
            ("solid4.rar", &["-ma4", "-s"]),
            ("same.rar", &["-ma5", "-oi:1"]),
        ] {
            pack(&temp, name, switches, "*");
            let started = Instant::now();
            let to = name.replace(".rar", "");
            let report = unpack_all(&temp, &winrar(), name, &to, &[]);
            println!("{name}: {:?}", started.elapsed());
            assert!(report.is_clean(), "{name}: {report:?}");
            let mut found = Vec::new();
            tree(&temp.0.join(&to), &temp.0.join(&to), &mut found);
            assert_eq!(found, expected, "{name}");
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "one start for many"
            );
        }
    }

    #[test]
    #[ignore = "needs WinRAR; run with FERRUM_WINRAR set to its folder"]
    fn a_real_damaged_archive_loses_only_the_damaged_file() {
        let temp = Temp::new("damaged");
        let src = temp.0.join("src");
        std::fs::create_dir_all(&src).unwrap();
        for i in 0..8 {
            std::fs::write(src.join(format!("{i}.txt")), format!("marker{i} text")).unwrap();
        }
        // Stored, so that the damage is easy to place; BLAKE2 has no CRC-32.
        for switches in [
            &["-ma5", "-m0"][..],
            &["-ma4", "-m0"],
            &["-ma5", "-m0", "-htb"],
        ] {
            let path = temp.0.join("a.rar");
            let _ = std::fs::remove_file(&path);
            pack(&temp, "a.rar", switches, "*");
            let mut bytes = std::fs::read(&path).unwrap();
            let at = bytes.windows(7).position(|w| w == b"marker3").unwrap();
            bytes[at] ^= 1;
            std::fs::write(&path, bytes).unwrap();
            let to = format!("out{}", switches.concat());
            let report = unpack_all(&temp, &winrar(), "a.rar", &to, &[Answer::Skip]);
            assert!(!report.is_clean());
            let mut found = Vec::new();
            tree(&temp.0.join(&to), &temp.0.join(&to), &mut found);
            let names: Vec<_> = found.iter().map(|(name, _)| name.as_str()).collect();
            let expected = ["0", "1", "2", "4", "5", "6", "7"].map(|n| format!("{n}.txt"));
            assert_eq!(names, expected);
            for n in expected {
                let same = std::fs::read(src.join(&n)).unwrap();
                assert_eq!(std::fs::read(temp.0.join(&to).join(&n)).unwrap(), same);
            }
        }
    }

    #[test]
    #[ignore = "needs WinRAR; run with FERRUM_WINRAR set to its folder"]
    fn a_long_unpacking_can_be_stopped() {
        let temp = Temp::new("stop");
        std::fs::create_dir_all(temp.0.join("src")).unwrap();
        std::fs::write(temp.0.join("src/big"), vec![0; 200_000_000]).unwrap();
        pack(&temp, "a.rar", &["-ma5"], "*");
        let archives = Archives::new(Arc::new(StdEnumerator), |_| None);
        archives.set_winrar(&winrar());
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(60));
                cancel.store(true, Ordering::Relaxed);
            });
            let started = Instant::now();
            let content = archives.content(&temp.0.join("a.rar/big"), &cancel);
            assert_eq!(content.unwrap_err().kind(), io::ErrorKind::Interrupted);
            assert!(started.elapsed() < Duration::from_secs(2));
        });
    }
}
