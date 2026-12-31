//! Files where there is only a shell, such as in a container.
//!
//! One shell runs all the time and gets its commands on its input. Each is a
//! single compound command, so the shell has read all of it before it starts,
//! and what follows on the input can be the contents of a file. After each the
//! shell prints a mark that nobody else knows, with the result. Only what both
//! GNU and busybox have is used.

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::ops::{ControlFlow, Range};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::remote::device::{Duplicate, Sink};
use crate::remote::sftp::{Attrs, Failed, Item, Kind, Modes};

/// Kind and permissions, size, date, numbers and names of the owner, and the
/// name between slashes: in the folder it is `./name`, and has no other.
const FORMAT: &str = "%f %s %Y %u %g %U %G //%n//";
const RECORD_END: &[u8] = b"//\n";

/// What the shell ends a command with to say more than that it failed.
const GONE: i32 = 41;
const DENIED: i32 = 43;
const IS_FOLDER: i32 = 45;
/// It cannot be done there, but perhaps in another way.
const NO_PROGRAM: i32 = 46;
/// The contents of a file did not get through. The shell ends, or it would take
/// the rest for commands.
const HALF: i32 = 99;

const PIECE: usize = 64 << 10;
/// So much of a message is kept.
const MESSAGE: usize = 64 << 10;

/// How to write a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// There must be none yet.
    New,
    /// The same, and only the owner can read it.
    Private,
    /// A file that is there gets the contents, and stays the same one.
    Over,
}

/// What a long command tells while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    /// Its number, to end it with [`Client::stop`].
    Began(u32),
    /// The size of what it makes.
    Has(u64),
}

/// An error makes the shell unusable, and the command goes on.
pub type Told<'a> = dyn FnMut(News) -> io::Result<()> + 'a;

/// What is smaller is copied before anybody could want to stop it.
const LONG: u64 = 16 << 20;

/// A shell that is ready for commands.
#[allow(missing_debug_implementations)]
pub struct Client {
    input: Box<dyn Write + Send>,
    output: Box<dyn Read + Send>,
    /// What comes before a result.
    mark: Vec<u8>,
    /// Read, but not used yet.
    buffer: Vec<u8>,
    broken: bool,
    folder: Vec<u8>,
}

impl Client {
    /// Takes over a shell that has just been started. The `secret` must be
    /// letters and numbers that no file can hold by chance. If there is no
    /// shell the error is what was said instead.
    pub fn new(
        input: impl Write + Send + 'static,
        output: impl Read + Send + 'static,
        secret: &str,
    ) -> io::Result<Self> {
        let mut client = Self {
            input: Box::new(input),
            output: Box::new(output),
            mark: format!("\n{secret} ").into_bytes(),
            buffer: Vec::new(),
            broken: false,
            folder: Vec::new(),
        };
        let said = client.run(
            b"for p in stat cat head tail mv rm mkdir rmdir chmod touch df; do \
              command -v $p >/dev/null 2>&1 || echo \"!$p\"; done; stat -c %f /; pwd",
        )?;
        let said = String::from_utf8_lossy(&said);
        if let Some(missing) = said.lines().find_map(|line| line.strip_prefix('!')) {
            return Err(unsuitable(missing));
        }
        let mut lines = said.lines();
        let mode = lines.next().and_then(|m| u32::from_str_radix(m, 16).ok());
        if mode.is_none_or(|mode| mode & 0o170_000 != 0o040_000) {
            return Err(unsuitable("stat"));
        }
        client.folder = lines.next().unwrap_or("/").as_bytes().to_vec();
        Ok(client)
    }

    /// The folder that the shell started in.
    pub fn folder(&self) -> &[u8] {
        &self.folder
    }

    /// Whether the shell has ended or cannot be used any more.
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Whether the shell still answers.
    pub fn is_alive(&mut self) -> bool {
        self.run(b":").is_ok()
    }

    fn send(&mut self, script: &[u8]) -> io::Result<()> {
        let mark = String::from_utf8_lossy(&self.mark[1..self.mark.len() - 1]).into_owned();
        let mut whole = b"{ ( ".to_vec();
        whole.extend_from_slice(script);
        whole.extend_from_slice(
            format!(
                "\n) 2>&1; r=$?; printf '\\n%s %s\\n' {mark} $r; if [ $r = {HALF} ]; then exit; \
                 fi; }}\n"
            )
            .as_bytes(),
        );
        let sent = self
            .input
            .write_all(&whole)
            .and_then(|()| self.input.flush());
        sent.map_err(|error| {
            self.broken = true;
            // What it said last may tell why.
            let _ = self
                .output
                .by_ref()
                .take(4096)
                .read_to_end(&mut self.buffer);
            lost(&self.buffer, Some(error))
        })
    }

    /// Passes on what the shell prints until its mark, and gives the word
    /// after that.
    fn reply(&mut self, each: &mut Sink) -> io::Result<String> {
        let mut piece = vec![0; PIECE];
        loop {
            let (ready, ended) = split(&self.buffer, &self.mark);
            if let Some((after, end)) = ended {
                let word = String::from_utf8_lossy(&self.buffer[after..end]).into_owned();
                let passed = match ready {
                    0 => Ok(()),
                    _ => each(&self.buffer[..ready]),
                };
                self.broken |= passed.is_err();
                passed?;
                self.buffer.drain(..=end);
                return Ok(word);
            }
            let count = match self.output.read(&mut piece) {
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Ok(count) if count > 0 => count,
                other => {
                    self.broken = true;
                    return Err(lost(b"", other.err()));
                }
            };
            if ready > 0 {
                let passed = each(&self.buffer[..ready]);
                self.broken |= passed.is_err();
                passed?;
                self.buffer.drain(..ready);
            }
            self.buffer.extend_from_slice(&piece[..count]);
        }
    }

    /// Runs a script and gives what it printed, or that as an error.
    fn run(&mut self, script: &[u8]) -> io::Result<Vec<u8>> {
        self.send(script)?;
        self.finish()
    }

    fn finish(&mut self) -> io::Result<Vec<u8>> {
        let mut said = Vec::new();
        let word = self.reply(&mut |piece| {
            let room = MESSAGE.saturating_sub(said.len());
            said.extend_from_slice(&piece[..piece.len().min(room)]);
            Ok(())
        });
        let word = word.map_err(|error| {
            // What came instead of the mark may tell why.
            said.extend_from_slice(&self.buffer);
            match said.is_empty() {
                true => error,
                false => lost(&said, None),
            }
        })?;
        match word.parse() {
            Ok(0) => Ok(said),
            Ok(HALF) => {
                self.broken = true;
                Err(failure(HALF, &said))
            }
            Ok(code) => Err(failure(code, &said)),
            Err(_) => {
                self.broken = true;
                Err(ErrorKind::InvalidData.into())
            }
        }
    }

    /// The items of a folder.
    pub fn list(
        &mut self,
        folder: &[u8],
        sink: &mut dyn FnMut(Item) -> ControlFlow<()>,
    ) -> io::Result<()> {
        let there = quoted(folder);
        let script = script(&[
            b"[ -d ",
            &there,
            b" ] || exit 41; cd ",
            &there,
            b" 2>/dev/null && [ -r . ] || exit 43\n",
            // Links first, so that what they lead to is known when they come.
            format!(
                "if command -v find >/dev/null 2>&1; then \
                 find . ! -name . -prune -type l -exec stat -L -c 'L{FORMAT}' {{}} + ; \
                 find . ! -name . -prune -exec stat -c '{FORMAT}' {{}} + ; \
                 else for f in ./* ./.[!.]* ./..?*; do \
                 if [ -L \"$f\" ]; then stat -L -c 'L{FORMAT}' \"$f\"; fi; \
                 if [ -e \"$f\" ] || [ -L \"$f\" ]; then stat -c '{FORMAT}' \"$f\"; fi; \
                 done; fi 2>/dev/null; true"
            )
            .as_bytes(),
        ]);
        self.send(&script)?;
        let mut targets = HashMap::new();
        let mut rest: Vec<u8> = Vec::new();
        let mut done = false;
        let word = self.reply(&mut |piece| {
            rest.extend_from_slice(piece);
            let mut used = 0;
            while let Some(end) = find(&rest[used..], RECORD_END) {
                if let Some(item) = record(&rest[used..used + end], &mut targets).filter(|_| !done)
                {
                    done = sink(item).is_break();
                }
                used += end + RECORD_END.len();
            }
            rest.drain(..used);
            Ok(())
        })?;
        match word.parse() {
            Ok(0) => Ok(()),
            code => Err(failure(code.unwrap_or(1), b"")),
        }
    }

    /// One item; `None` when there is none.
    pub fn stat(&mut self, path: &[u8]) -> io::Result<Option<Item>> {
        let there = quoted(path);
        let format = FORMAT.as_bytes();
        let script = script(&[
            b"[ -e ",
            &there,
            b" ] || [ -L ",
            &there,
            b" ] || exit 41; if [ -L ",
            &there,
            b" ]; then stat -L -c 'L",
            format,
            b"' ",
            &there,
            b" 2>/dev/null; fi; stat -c '",
            format,
            b"' ",
            &there,
        ]);
        let said = match self.run(&script) {
            Err(error) if error.kind() == ErrorKind::NotFound && !self.broken => return Ok(None),
            said => said?,
        };
        let mut targets = HashMap::new();
        let mut from = 0;
        while let Some(end) = find(&said[from..], RECORD_END) {
            if let Some(item) = record(&said[from..from + end], &mut targets) {
                return Ok(Some(item));
            }
            from += end + RECORD_END.len();
        }
        Err(io::Error::new(
            ErrorKind::InvalidData,
            "The answer about this file cannot be read.",
        ))
    }

    /// Reads a file without its first `from` bytes.
    pub fn read(&mut self, path: &[u8], from: u64, each: &mut Sink) -> io::Result<()> {
        let there = quoted(path);
        let command = match from {
            0 => "cat".to_owned(),
            _ => format!("tail -c +{}", from + 1),
        };
        self.send(&script(&[
            b"[ -e ",
            &there,
            b" ] || exit 41; [ ! -d ",
            &there,
            b" ] || exit 45; [ -r ",
            &there,
            b" ] || exit 43; ",
            command.as_bytes(),
            b" ",
            &there,
            b" 2>/dev/null",
        ]))?;
        let word = self.reply(each)?;
        match word.parse() {
            Ok(0) => Ok(()),
            code => Err(failure(code.unwrap_or(1), b"")),
        }
    }

    /// Writes a file of `size` bytes. When it fails a part may be there.
    pub fn write(
        &mut self,
        path: &[u8],
        start: Start,
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Read,
    ) -> io::Result<()> {
        let there = quoted(path);
        let mark = String::from_utf8_lossy(&self.mark[1..self.mark.len() - 1]).into_owned();
        // Busybox does not say why `head` failed, but does so of `cat`.
        let mut script = match start {
            Start::New => b"set -C\n".to_vec(),
            Start::Private => b"set -C; umask 077\n".to_vec(),
            // Linux takes "set user ID" away from what is written to.
            Start::Over => self::script(&[b"m=$(stat -L -c %a ", &there, b" 2>/dev/null)\n"]),
        };
        script.extend_from_slice(
            format!(
                "{{ printf '\\n%s ready\\n' {mark} >&3; head -c {size} || {{ echo x | cat; exit {HALF}; }}; }} 3>&1 >"
            )
            .as_bytes(),
        );
        script.extend_from_slice(&there);
        script.extend_from_slice(b" || exit 1\n");
        if start == Start::Over {
            script.extend(self::script(&[
                b"if [ -n \"$m\" ]; then chmod $m ",
                &there,
                b" 2>/dev/null; fi; true\n",
            ]));
        }
        if let Some(modified) = modified {
            script.extend(touch(&there, modified));
            script.extend_from_slice(b" 2>/dev/null; true");
        }
        self.send(&script)?;
        // The error message comes instead if the file cannot be opened.
        let mut said = Vec::new();
        let word = self.reply(&mut |piece| {
            said.extend_from_slice(piece);
            Ok(())
        })?;
        if word != "ready" {
            return Err(failure(word.parse().unwrap_or(1), &said));
        }
        // From here on the shell waits for exactly so many bytes.
        self.broken = true;
        let mut piece = vec![0; PIECE];
        let mut left = size;
        while left > 0 {
            let most = piece.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let count = match from.read(&mut piece[..most]) {
                Err(error) if error.kind() == ErrorKind::Interrupted && left == size => {
                    return Err(error);
                }
                read => read?,
            };
            if count == 0 {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "The file has become shorter.",
                ));
            }
            if let Err(error) = self.input.write_all(&piece[..count]) {
                // The disk may be full; the shell has said so and ended.
                let said = self.finish().err();
                return Err(said.unwrap_or_else(|| lost(b"", Some(error))));
            }
            left -= count as u64;
        }
        self.input.flush()?;
        self.broken = false;
        self.finish().map(drop)
    }

    /// Copies a file, over what is at `to`.
    pub fn copy(
        &mut self,
        from: &[u8],
        to: &[u8],
        how: Duplicate,
        told: &mut Told,
    ) -> io::Result<()> {
        let (source, target) = (quoted(from), quoted(to));
        let before = script(&[
            b"for p in cp sleep; do command -v $p >/dev/null 2>&1 || exit 46; done\n\
              [ -e ",
            &source,
            b" ] || exit 41; [ ! -d ",
            &source,
            b" ] || exit 45; rm -f ",
            &target,
            b"\n",
        ]);
        let command: &[u8] = if how.owner { b"cp -p " } else { b"cp " };
        let command = script(&[command, &source, b" ", &target]);
        let mut after = Vec::new();
        if let (false, Some(modified)) = (how.owner, how.modified) {
            after.extend_from_slice(b"&& { ");
            after.extend(touch(&target, modified));
            after.extend_from_slice(b" 2>/dev/null; true; }");
        }
        if how.size < LONG {
            return self.run(&script(&[&before, &command, &after])).map(drop);
        }
        match self.long(&before, &command, Some(&target), &after, told)? {
            (0, _) => Ok(()),
            (code, said) => Err(failure(code, &said)),
        }
    }

    /// Runs a command that may take long, and tells the size of the file
    /// `made` meanwhile. Gives how it ended, and what it said.
    fn long(
        &mut self,
        before: &[u8],
        command: &[u8],
        made: Option<&[u8]>,
        after: &[u8],
        told: &mut Told,
    ) -> io::Result<(i32, Vec<u8>)> {
        let size = match made {
            Some(made) => script(&[b"$(stat -c %s ", made, b" 2>/dev/null || echo 0)"]),
            None => b"0".to_vec(),
        };
        // When nobody listens any more the connection is gone.
        self.send(&script(&[
            before,
            b"trap '' PIPE\n",
            command,
            b" & p=$!\nprintf '@p%s;' $p\n\
              while kill -0 $p 2>/dev/null; do sleep 1; \
              printf '@%s;' \"",
            &size,
            b"\" 2>/dev/null || { kill $p; exit 1; }; done\nwait $p ",
            after,
        ]))?;
        let mut said = Vec::new();
        let word = self.reply(&mut |piece| {
            said.extend_from_slice(piece);
            while let Some((news, at)) = news(&said) {
                said.drain(at);
                told(news)?;
            }
            Ok(())
        })?;
        Ok((word.parse().unwrap_or(1), said))
    }

    /// Ends a command that [`News::Began`] has told, and waits for that.
    pub fn stop(&mut self, number: u32) -> io::Result<()> {
        let command = format!(
            "kill {number} 2>/dev/null; for n in 1 2 3 4 5; do \
             kill -0 {number} 2>/dev/null || exit 0; sleep 1; done; kill -9 {number}"
        );
        self.run(command.as_bytes()).map(drop)
    }

    /// Whether two files have the same contents. `Unsupported` without `cmp`.
    pub fn is_same(&mut self, a: &[u8], b: &[u8], told: &mut Told) -> io::Result<bool> {
        let command = script(&[b"cmp -s ", &quoted(a), b" ", &quoted(b)]);
        let before = b"command -v cmp >/dev/null 2>&1 || exit 127\n";
        match self.long(before, &command, None, b"", told)? {
            (0, _) => Ok(true),
            (1, _) => Ok(false),
            (127, _) => Err(ErrorKind::Unsupported.into()),
            (code, said) => Err(failure(code, &said)),
        }
    }

    /// Whether two folders are on the same disk.
    pub fn on_one_disk(&mut self, a: &[u8], b: &[u8]) -> io::Result<bool> {
        let command = script(&[b"stat -L -c %d ", &quoted(a), b" ", &quoted(b)]);
        let said = self.run(&command)?;
        let mut lines = said.split(|&byte| byte == b'\n');
        Ok(lines.next() == lines.next())
    }

    /// Gives a folder the permissions and the date of another.
    pub fn take_after(&mut self, other: &[u8], folder: &[u8], owner: bool) -> io::Result<()> {
        let (other, folder) = (quoted(other), quoted(folder));
        let owned = script(&[
            b"chown \"$(stat -L -c %u:%g ",
            &other,
            b")\" ",
            &folder,
            b" 2>/dev/null; ",
        ]);
        self.run(&script(&[
            if owner { &owned } else { b"" },
            b"chmod \"$(stat -L -c %a ",
            &other,
            b")\" ",
            &folder,
            b" && touch -r ",
            &other,
            b" ",
            &folder,
        ]))
        .map(drop)
    }

    pub fn make_folder(&mut self, path: &[u8]) -> io::Result<()> {
        self.on(b"mkdir ", path)
    }

    /// Removes a file, or a folder that is empty.
    pub fn remove(&mut self, path: &[u8]) -> io::Result<()> {
        let there = quoted(path);
        let command = script(&[
            b"[ -e ",
            &there,
            b" ] || [ -L ",
            &there,
            b" ] || exit 41; if [ -d ",
            &there,
            b" ] && [ ! -L ",
            &there,
            b" ]; then rmdir ",
            &there,
            b"; else rm -f ",
            &there,
            b"; fi",
        ]);
        self.run(&command).map(drop)
    }

    /// Removes an item with all that is in it. Links are not followed.
    pub fn delete(&mut self, path: &[u8]) -> io::Result<Failed> {
        let there = quoted(path);
        let command = script(&[
            b"[ -e ",
            &there,
            b" ] || [ -L ",
            &there,
            b" ] || exit 41; rm -rf ",
            &there,
            b" || exit 1",
        ]);
        self.send(&command)?;
        let mut said = Vec::new();
        let word = self.reply(&mut |piece| {
            let room = MESSAGE.saturating_sub(said.len());
            said.extend_from_slice(&piece[..piece.len().min(room)]);
            Ok(())
        })?;
        match word.parse() {
            Ok(0) => Ok(Failed::new()),
            Ok(1) => Ok(not_removed(path, &said)),
            code => Err(failure(code.unwrap_or(1), &said)),
        }
    }

    /// Renames, also to another disk. Without `replace` nothing may be there;
    /// with it a file there goes, but its owner and permissions stay.
    pub fn rename(&mut self, from: &[u8], to: &[u8], replace: bool) -> io::Result<()> {
        let (source, target) = (quoted(from), quoted(to));
        if !replace {
            let command = script(&[
                b"if [ -e ",
                &target,
                b" ] || [ -L ",
                &target,
                b" ]; then echo 'File exists'; exit 1; fi; mv ",
                &source,
                b" ",
                &target,
            ]);
            return self.run(&command).map(drop);
        }
        let command = script(&[
            b"s=",
            &source,
            b"; t=",
            &target,
            // A link stays, and what it leads to is replaced.
            b"\nif [ -L \"$t\" ]; then t=$(readlink -f \"$t\") || exit 41; fi\n\
              [ ! -d \"$t\" ] || exit 45\n\
              if [ -e \"$t\" ]; then \
              chown \"$(stat -c %u:%g \"$t\")\" \"$s\" 2>/dev/null; \
              chmod \"$(stat -c %a \"$t\")\" \"$s\" 2>/dev/null; fi\n\
              if e=$(mv -f \"$s\" \"$t\" 2>&1); then exit 0; fi\n\
              case $e in *busy*) \
              ", // Docker puts single files in from outside; those cannot be replaced.
            b"cat \"$s\" >\"$t\" && rm -f \"$s\"; exit;; esac\n\
              printf '%s\\n' \"$e\"; exit 1",
        ]);
        self.run(&command).map(drop)
    }

    /// Changes permissions, with `below` also of all that is in a folder.
    pub fn permit(&mut self, path: &[u8], modes: Modes, below: bool) -> io::Result<()> {
        let there = quoted(path);
        let mut command = b"r=0\n".to_vec();
        if let Some(owner) = owner(modes) {
            let owner = owner.as_bytes();
            // A new owner takes away what is special, so that is given again.
            let again: [&[u8]; 5] = [
                b"for f; do m=$(stat -L -c %a \"$f\") && chown ",
                owner,
                b" \"$f\" && chmod $m \"$f\" || r=1; done",
                b"",
                b"",
            ];
            if below {
                let inside: [&[u8]; 3] = [b" -depth ! -type l ! -path ", &there, b" "];
                let inside = inside.concat();
                command.extend(script(&[
                    b"if [ -d ",
                    &there,
                    b" ] && [ ! -L ",
                    &there,
                    b" ]; then find ",
                    &there,
                    &inside,
                    b"\\( -perm -4000 -o -perm -2000 \\) -exec sh -c 'r=0; ",
                    &script(&again),
                    b"; exit $r' sh {} + || r=1; find ",
                    &there,
                    &inside,
                    b"! -perm -4000 ! -perm -2000 -exec chown ",
                    owner,
                    b" {} + || r=1; fi\n",
                ]));
            }
            command.extend(script(&[
                b"set -- ",
                &there,
                b"\n",
                &script(&again),
                b"\n[ $r = 0 ] || exit 1\n",
            ]));
        }
        let inside = symbolic(modes, true);
        if below && !inside.is_empty() {
            // From the inside out, as the folders may be closed by this.
            command.extend(script(&[
                b"if [ -d ",
                &there,
                b" ] && [ ! -L ",
                &there,
                b" ]; then find ",
                &there,
                b" -depth ! -type l ! -path ",
                &there,
                b" -exec chmod ",
                inside.as_bytes(),
                b" {} + || r=1; fi\n",
            ]));
        }
        let own = symbolic(modes, false);
        if !own.is_empty() {
            command.extend(script(&[
                b"chmod ",
                own.as_bytes(),
                b" ",
                &there,
                b" || exit 1\n",
            ]));
        }
        command.extend_from_slice(b"exit $r");
        self.run(&command).map(drop)
    }

    pub fn set_modified(&mut self, path: &[u8], modified: SystemTime) -> io::Result<()> {
        self.run(&touch(&quoted(path), modified)).map(drop)
    }

    /// The free and the whole space in bytes.
    pub fn space(&mut self, path: &[u8]) -> io::Result<Option<(u64, u64)>> {
        let said = self.run(&script(&[b"df -kP ", &quoted(path), b" 2>/dev/null"]))?;
        let said = String::from_utf8_lossy(&said);
        let last = said.lines().rfind(|line| !line.trim().is_empty());
        let fields: Vec<&str> = last.unwrap_or_default().split_whitespace().collect();
        let number = |at: usize| fields.get(at)?.parse::<u64>().ok()?.checked_mul(1024);
        Ok(number(3).zip(number(1)))
    }

    fn on(&mut self, command: &[u8], path: &[u8]) -> io::Result<()> {
        self.run(&script(&[command, &quoted(path)])).map(drop)
    }
}

fn script(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// The first piece of news in what a long command prints, and where it is.
fn news(said: &[u8]) -> Option<(News, Range<usize>)> {
    let mut from = 0;
    while let Some(at) = said[from..].iter().position(|&byte| byte == b'@') {
        let start = from + at;
        let end = start + said[start..].iter().position(|&byte| byte == b';')?;
        let word = str::from_utf8(&said[start + 1..end]).unwrap_or_default();
        let news = match word.strip_prefix('p') {
            Some(number) => number.parse().ok().map(News::Began),
            None => word.parse().ok().map(News::Has),
        };
        if let Some(news) = news {
            return Some((news, start..end + 1));
        }
        from = start + 1;
    }
    None
}

/// A path as one word for the shell, which finds nothing in it to act on.
fn quoted(path: &[u8]) -> Vec<u8> {
    let mut word = b"'".to_vec();
    for &byte in path {
        match byte {
            b'\'' => word.extend_from_slice(br"'\''"),
            // There is no such name, and it would end the word.
            0 => word.push(b'?'),
            _ => word.push(byte),
        }
    }
    word.push(b'\'');
    word
}

fn find(text: &[u8], what: &[u8]) -> Option<usize> {
    let mut from = 0;
    while let Some(at) = text[from..].iter().position(|b| *b == what[0]) {
        if text[from + at..].starts_with(what) {
            return Some(from + at);
        }
        from += at + 1;
    }
    None
}

/// How much of `buffer` is sure to come before the mark, and where the word
/// after the mark is, if all of it is there.
fn split(buffer: &[u8], mark: &[u8]) -> (usize, Option<(usize, usize)>) {
    if let Some(at) = find(buffer, mark) {
        let after = at + mark.len();
        let end = buffer[after..].iter().position(|&b| b == b'\n');
        return (at, end.map(|end| (after, after + end)));
    }
    let longest = buffer.len().min(mark.len() - 1);
    let begun = (1..=longest)
        .rev()
        .find(|&n| buffer.ends_with(&mark[..n]))
        .unwrap_or(0);
    (buffer.len() - begun, None)
}

/// An item as [`FORMAT`] tells it. What a link leads to goes to `targets`
/// instead.
fn record(text: &[u8], targets: &mut HashMap<Vec<u8>, Attrs>) -> Option<Item> {
    let at = find(text, b" //")?;
    let (fields, name) = (&text[..at], &text[at + 3..]);
    let name = name.rsplit(|&b| b == b'/').next()?.to_vec();
    let fields = std::str::from_utf8(fields).ok()?.trim_start();
    let (is_target, fields) = match fields.strip_prefix('L') {
        Some(fields) => (true, fields),
        None => (false, fields),
    };
    let mut fields = fields.split(' ');
    let mode = u32::from_str_radix(fields.next()?, 16).ok()?;
    let size = fields.next()?.parse().ok()?;
    let seconds: i64 = fields.next()?.split('.').next()?.parse().ok()?;
    let numbers: (u32, u32) = (fields.next()?.parse().ok()?, fields.next()?.parse().ok()?);
    let mut owner = |number: u32| match fields.next() {
        None | Some("UNKNOWN" | "?" | "") => number.to_string(),
        Some(name) => name.to_owned(),
    };
    let owner = (owner(numbers.0), owner(numbers.1));
    let attrs = Attrs {
        size: Some(size),
        owner: Some(numbers),
        mode: Some(mode),
        modified: u32::try_from(seconds).ok(),
    };
    if is_target {
        targets.insert(name, attrs);
        return None;
    }
    let target = match attrs.kind() {
        Kind::Link => targets.remove(&name),
        _ => None,
    };
    Some(Item {
        name,
        attrs,
        owner: Some(owner),
        target,
    })
}

/// The new owner for `chown`, by numbers.
fn owner(modes: Modes) -> Option<String> {
    let number = |id: Option<u32>| id.map(|id| id.to_string()).unwrap_or_default();
    match modes.group {
        _ if !modes.has_owner() => None,
        None => Some(number(modes.user)),
        Some(group) => Some(format!("{}:{group}", number(modes.user))),
    }
}

/// Permissions for `chmod`. For what is `inside` a chosen folder the special
/// ones are left out, and only what can be run already is made so.
fn symbolic(modes: Modes, inside: bool) -> String {
    let mut words = Vec::new();
    for (sign, bits) in [('+', modes.on), ('-', modes.off)] {
        for (who, shift, special) in [('u', 6, 0o4000), ('g', 3, 0o2000), ('o', 0, 0o1000)] {
            let mut word = String::new();
            for (bit, letter) in [(4, 'r'), (2, 'w'), (1, 'x')] {
                if bits >> shift & bit != 0 {
                    word.push(match (letter, sign) {
                        ('x', '+') if inside => 'X',
                        _ => letter,
                    });
                }
            }
            if !inside && bits & special != 0 && who != 'o' {
                word.push('s');
            }
            if !word.is_empty() {
                words.push(format!("{who}{sign}{word}"));
            }
        }
        if !inside && bits & 0o1000 != 0 {
            words.push(format!("{sign}t"));
        }
    }
    words.join(",")
}

/// Dates a file; `there` is quoted already.
fn touch(there: &[u8], modified: SystemTime) -> Vec<u8> {
    let seconds = match modified.duration_since(UNIX_EPOCH) {
        Ok(since) => since.as_secs(),
        Err(_) => 0,
    };
    let (days, seconds) = ((seconds / 86_400) as i64, seconds % 86_400);
    // Counted from March, so that the leap day is the last one.
    let days = days + 719_468;
    let era = days / 146_097;
    let of_era = days % 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let command =
        format!("TZ=UTC0 touch -c -t {year:04}{month:02}{day:02}{hour:02}{minute:02}.{second:02} ");
    script(&[command.as_bytes(), there])
}

fn unsuitable(missing: &str) -> io::Error {
    let text =
        format!("It has no usable program \"{missing}\", which is needed to reach its files.");
    io::Error::new(ErrorKind::Unsupported, text)
}

/// The shell is gone; `said` is what came last.
fn lost(said: &[u8], error: Option<io::Error>) -> io::Error {
    let said = String::from_utf8_lossy(said).trim().to_owned();
    let text = match (said.is_empty(), error) {
        (false, _) => said,
        (true, Some(error)) => format!("The connection was lost: {error}"),
        (true, None) => "The connection was lost.".to_owned(),
    };
    io::Error::new(ErrorKind::ConnectionAborted, text)
}

const KINDS: [(&str, ErrorKind); 10] = [
    ("No such file", ErrorKind::NotFound),
    ("Permission denied", ErrorKind::PermissionDenied),
    ("not permitted", ErrorKind::PermissionDenied),
    ("exists", ErrorKind::AlreadyExists),
    ("cannot overwrite existing", ErrorKind::AlreadyExists),
    ("Read-only file system", ErrorKind::ReadOnlyFilesystem),
    ("No space left", ErrorKind::StorageFull),
    ("not empty", ErrorKind::DirectoryNotEmpty),
    ("busy", ErrorKind::ResourceBusy),
    ("s a directory", ErrorKind::IsADirectory),
];

/// The error that a line such as `mv: cannot move 'a': Permission denied` tells.
fn told(line: &str) -> io::Error {
    let known = KINDS.iter().find(|(words, _)| line.contains(words));
    let kind = known.map_or(ErrorKind::Other, |(_, kind)| *kind);
    let why = line.rsplit(": ").next().unwrap_or(line).trim();
    let stop = if why.ends_with('.') { "" } else { "." };
    io::Error::new(kind, format!("{why}{stop}"))
}

fn failure(code: i32, said: &[u8]) -> io::Error {
    match code {
        GONE => ErrorKind::NotFound.into(),
        DENIED => ErrorKind::PermissionDenied.into(),
        IS_FOLDER => ErrorKind::IsADirectory.into(),
        NO_PROGRAM => ErrorKind::Unsupported.into(),
        _ => {
            let said = String::from_utf8_lossy(said);
            let lines = || said.lines().filter(|line| !line.trim().is_empty());
            let known = |line: &&str| KINDS.iter().any(|(words, _)| line.contains(words));
            match lines().find(known).or_else(|| lines().next_back()) {
                Some(line) if code == 127 => {
                    let text = format!("A program that this needs is not there:\n{line}");
                    io::Error::other(text)
                }
                Some(line) => told(line),
                None => io::Error::other("It did not work, and nothing says why."),
            }
        }
    }
}

/// What `rm` complained about, by path if it says one.
fn not_removed(path: &[u8], said: &[u8]) -> Failed {
    let mut failed = Failed::new();
    for line in said.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
        let begin = line.iter().position(|&b| b == b'\'').map(|at| at + 1);
        let end = line.windows(3).rposition(|three| three == b"': ");
        let named = begin.zip(end).and_then(|(begin, end)| line.get(begin..end));
        let named = named.filter(|named| named.starts_with(path));
        let error = told(&String::from_utf8_lossy(line));
        failed.push((named.unwrap_or(path).to_vec(), error));
    }
    if failed.is_empty() {
        failed.push((path.to_vec(), failure(1, b"")));
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Clone, Default)]
    struct Kept(Arc<Mutex<Vec<u8>>>);

    impl Write for Kept {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// One byte at a time, as a pipe may give them.
    struct Slow(io::Cursor<Vec<u8>>);

    impl Read for Slow {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let most = buffer.len().min(1);
            self.0.read(&mut buffer[..most])
        }
    }

    fn client(answers: &str) -> (io::Result<Client>, Kept) {
        let kept = Kept::default();
        let output = Slow(io::Cursor::new(answers.as_bytes().to_vec()));
        (Client::new(kept.clone(), output, "MARK"), kept)
    }

    const HELLO: &str = "41ed\n/srv/app\n\nMARK 0\n";

    #[test]
    fn answers_end_at_the_mark_and_not_at_what_looks_like_it() {
        let (client, _) = client(&format!("{HELLO}a\nMARKET\nMARK\n\nMARK 0\n\nMARK 41\n"));
        let mut client = client.unwrap();
        assert_eq!(client.folder(), b"/srv/app");
        let mut all = Vec::new();
        let mut keep = |piece: &[u8]| {
            all.extend_from_slice(piece);
            Ok(())
        };
        client.read(b"/a", 0, &mut keep).unwrap();
        assert_eq!(all, b"a\nMARKET\nMARK\n");
        let gone = client.read(b"/a", 0, &mut |_| Ok(())).unwrap_err();
        assert_eq!(gone.kind(), ErrorKind::NotFound);
        assert!(!client.is_broken());
        let lost = client.make_folder(b"/a").unwrap_err();
        assert!(lost.kind() == ErrorKind::ConnectionAborted && client.is_broken());
    }

    #[test]
    fn without_a_shell_it_says_what_came_instead() {
        let error = client("OCI runtime exec failed: \"sh\": not found\n")
            .0
            .err()
            .unwrap();
        assert!(error.to_string().contains("\"sh\": not found"), "{error}");
        let error = client("!stat\n\n\nMARK 0\n").0.err().unwrap();
        assert!(error.to_string().contains("\"stat\""), "{error}");
    }

    #[test]
    fn contents_follow_only_when_the_file_is_open() {
        let (made, kept) = client(&format!(
            "{HELLO}sh: can't create /a: File exists\n\nMARK 1\n\nMARK ready\n\nMARK 0\n"
        ));
        let mut client = made.unwrap();
        let mut write = |start| client.write(b"/it's", start, 5, None, &mut &b"exit\n"[..]);
        let taken = write(Start::New).unwrap_err();
        assert_eq!(taken.kind(), ErrorKind::AlreadyExists);
        assert!(!kept.0.lock().unwrap().ends_with(b"exit\n"));
        write(Start::New).unwrap();
        let sent = kept.0.lock().unwrap().clone();
        assert!(sent.ends_with(b"exit\n"));
        assert!(find(&sent, br"'/it'\''s'").is_some());
    }

    #[test]
    fn a_shorter_file_ends_the_shell() {
        let (made, _) = client(&format!("{HELLO}\nMARK ready\n"));
        let mut client = made.unwrap();
        let error = client.write(b"/a", Start::New, 9, None, &mut &b"short"[..]);
        assert_eq!(error.unwrap_err().kind(), ErrorKind::UnexpectedEof);
        assert!(client.is_broken());
    }

    #[test]
    fn a_folder_is_read_with_odd_names_and_links() {
        let list = "La1ff 9 100 0 0 root root //./way//\n\
                    81a4 12 1700000000 0 1000 root UNKNOWN //./a\nb //x//\n\
                    a1ff 4 1 0 0 root root //./way//\na1ff 4 1 0 0 root root //./lost//\n";
        // A name cannot have a slash, so this one cannot be: it is cut.
        let list = list.replace("//./a\nb //x//", "//./a\nb  x//");
        let (made, _) = client(&format!("{HELLO}{list}\nMARK 0\n"));
        let mut items = Vec::new();
        let mut keep = |item| {
            items.push(item);
            ControlFlow::Continue(())
        };
        made.unwrap().list(b"/", &mut keep).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].name, b"a\nb  x");
        assert_eq!(items[0].attrs.permissions(), Some(0o644));
        assert_eq!(items[0].owner, Some(("root".into(), "1000".into())));
        assert_eq!(items[1].target.unwrap().size, Some(9));
        assert!(items[2].target.is_none() && items[2].attrs.kind() == Kind::Link);
    }

    #[test]
    fn permissions_and_dates_are_as_the_programs_take_them() {
        let modes = Modes {
            on: 0o4750,
            off: 0o1007,
            ..Modes::default()
        };
        assert_eq!(symbolic(modes, false), "u+rwxs,g+rx,o-rwx,-t");
        assert_eq!(symbolic(modes, true), "u+rwX,g+rX,o-rwx");
        let to = |user, group| {
            owner(Modes {
                user,
                group,
                ..modes
            })
        };
        assert_eq!(to(None, None), None);
        assert_eq!(to(Some(0), None).as_deref(), Some("0"));
        assert_eq!(to(None, Some(7)).as_deref(), Some(":7"));
        assert_eq!(to(Some(1), Some(7)).as_deref(), Some("1:7"));
        let at = |seconds| {
            let time = UNIX_EPOCH + Duration::from_secs(seconds);
            String::from_utf8(touch(b"'/a'", time)).unwrap()
        };
        assert_eq!(
            at(1_709_210_096),
            "TZ=UTC0 touch -c -t 202402291234.56 '/a'"
        );
        assert_eq!(at(0), "TZ=UTC0 touch -c -t 197001010000.00 '/a'");
        assert_eq!(
            at(1_735_689_599),
            "TZ=UTC0 touch -c -t 202412312359.59 '/a'"
        );
    }

    #[test]
    fn complaints_become_errors() {
        let error = told("mv: cannot move 'a: b' to 'c': Read-only file system");
        assert_eq!(error.kind(), ErrorKind::ReadOnlyFilesystem);
        assert_eq!(error.to_string(), "Read-only file system.");
        let said = b"rm: cannot remove '/d/it's': Permission denied\nrm: odd\n";
        let failed = not_removed(b"/d", said);
        assert_eq!(
            (&failed[0].0[..], &failed[1].0[..]),
            (&b"/d/it's"[..], &b"/d"[..])
        );
        assert_eq!(failed[0].1.kind(), ErrorKind::PermissionDenied);
    }
}
