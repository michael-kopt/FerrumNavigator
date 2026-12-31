//! Servers by the `ssh.exe` of Windows, which does all that has to do with
//! keys and encryption. The files themselves come over its input and output,
//! see [`sftp`](ferrum_core::remote::sftp).
//!
//! What `ssh.exe` has to ask (a passphrase, a password, whether to trust a
//! new server) it asks by starting a program. That is this one again, see
//! [`answer_ssh`]: it hands the question over a pipe to the instance with the
//! window, and prints the answer. Passwords stay in memory only, until the
//! program ends.
//!
//! Thread contract: all may be called from any thread and may take long, as
//! the user may be asked. Never call it from the UI thread, which asks.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind, Read, Write};
use std::ops::ControlFlow;
use std::os::windows::io::FromRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use ferrum_core::Entry;
use ferrum_core::remote::device::{self, Contents, Devices, Duplicate, Failed, GoOn, Modes, Sink};
use ferrum_core::remote::servers::{self, Protocol, Server};
use ferrum_core::remote::sftp::carry::{self, Line};
use ferrum_core::remote::sftp::{Attrs, Change, Client, Item, Kind};
use ferrum_core::remote::shell_files;
use windows::Win32::Foundation::{ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_INBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW, WM_APP};
use windows::core::HSTRING;

use crate::remote::shells::{self, Shell, Shells};

/// lParam is a boxed [`Question`].
pub const WM_APP_ASK: u32 = WM_APP + 12;

const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Tell the program that it was started to ask: the pipe, and what proves to
/// the other side that `ssh.exe` of this program is behind it.
const PIPE: &str = "FERRUM_ASK_PIPE";
const PROOF: &str = "FERRUM_ASK_PROOF";
/// Tells programs of OpenSSH for Windows what kind of handles they have: here
/// the input is a pipe for overlapped reading. `ssh.exe` does this for those it
/// starts. Without it input is read some six times slower.
const HANDLES: &str = "c28fc6f98a2c44abbbd89d6a3037d0d9_POSIX_FD_STATE";
const OVERLAPPED_INPUT: &str = "AAAAAAIDAwA=";
const INPUT_BUFFER: u32 = 1 << 20;
/// So long a copy waits for a lost server to come back.
const PATIENCE: Duration = Duration::from_secs(60);
/// Connections to one server that are kept for later.
const KEPT: usize = 3;
/// Questions are short.
const LONGEST: u32 = 64 * 1024;
/// How much of what `ssh.exe` says is kept.
const SAID: usize = 16 * 1024;

/// What the user has to decide or type.
#[derive(Debug, PartialEq, Eq)]
pub enum Kinds {
    /// Whether to trust a server that is not known yet.
    Trust,
    /// Some other yes or no.
    Confirm,
    /// A password, a passphrase or a code; `wrong` when the last one was.
    Secret { wrong: bool },
    /// Nothing: the server has another fingerprint than before.
    Changed,
    /// Whether to trust a certificate that Windows does not. The text is its
    /// fingerprint. `changed` when another one was trusted at this address.
    Certificate { place: String, changed: bool },
}

/// For the window: whoever sent it waits until `reply` is used or dropped.
#[derive(Debug)]
pub struct Question {
    pub server: String,
    /// The words of `ssh.exe`.
    pub text: String,
    pub kind: Kinds,
    pub reply: Sender<Option<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A signed-in `ssh.exe`; it ends with this.
struct Connection {
    client: Client,
    child: Child,
}

impl Drop for Connection {
    fn drop(&mut self) {
        end(&mut self.child);
    }
}

fn end(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// How the files of a server can be reached.
enum Way {
    Sftp(Connection),
    Shell(Shell),
}

/// What `ssh.exe` starts on the server.
#[derive(Clone, Copy)]
enum What<'a> {
    Sftp,
    Command(&'a str),
    /// A script for [`by_sudo`], in which `@mark` stands for the mark.
    AsRoot(&'a str),
}

/// What speaks with it before it is known which `Way` that is.
enum Files {
    Sftp(Client),
    Shell(shell_files::Client),
}

struct Started<T> {
    made: T,
    child: Child,
    /// What it says besides, when it has ended.
    said: Receiver<String>,
}

impl From<Started<Client>> for Connection {
    fn from(started: Started<Client>) -> Self {
        Self {
            client: started.made,
            child: started.child,
        }
    }
}

impl From<Started<shell_files::Client>> for Shell {
    fn from(started: Started<shell_files::Client>) -> Self {
        Self::new(started.made, started.child)
    }
}

struct Failure {
    error: io::Error,
    /// The words of `ssh.exe`, or of what ran on the server.
    said: String,
    /// What `ssh.exe` ended with, if it did so by itself.
    code: Option<i32>,
    /// Signing in went well, but not becoming root.
    sudo: bool,
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            said: String::new(),
            code: None,
            sudo: false,
        }
    }
}

impl Failure {
    /// Whether signing in went well, and something ran there. The number is
    /// from that then; 255 is from `ssh.exe` itself.
    fn ran(&self) -> bool {
        self.code.is_some_and(|code| code != 255)
    }

    /// The server refuses SFTP, or its program for it is not there.
    fn has_no_sftp(&self) -> bool {
        self.said.contains(NO_SFTP) || matches!(self.code, Some(126 | 127))
    }
}

/// The number that `ssh.exe` ends with, if it does so soon.
fn code_of(child: &mut Child) -> Option<i32> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1) {
        match child.try_wait() {
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Ok(Some(status)) => return status.code(),
            Err(_) => break,
        }
    }
    None
}

/// Ends the attempt after a while unless the result is dropped before: what
/// answers may be a menu, as routers have one, and no shell.
fn end_later(attempt: &Arc<Attempt>) -> Sender<()> {
    let (done, wait) = channel::<()>();
    let attempt = attempt.clone();
    let _ = thread::Builder::new()
        .name("ssh-limit".to_owned())
        .spawn(move || {
            if wait.recv_timeout(PATIENCE) == Err(RecvTimeoutError::Timeout)
                && let Some(child) = &mut *lock(&attempt.child)
            {
                let _ = child.kill();
            }
        });
    done
}

fn sftp(input: File, output: ChildStdout, _: bool) -> io::Result<Client> {
    Client::new(input, output)
}

fn shell(input: File, output: ChildStdout, _: bool) -> io::Result<shell_files::Client> {
    shell_files::Client::new(input, output, &secret())
}

/// Starts a shell on the server of `path`, which has no SFTP.
pub fn open_shell(path: &Path, may_ask: bool) -> io::Result<Shell> {
    let name = device::name_of(path).unwrap_or_default();
    let opened = shell_by(&name, SHELL, may_ask, device::is_as_root(path))?;
    opened.map_err(|said| {
        REMOTE.host(path).no_commands.store(true, Ordering::Relaxed);
        let text = format!("The shell of {name} cannot be used:\n{}", said.trim());
        io::Error::other(text)
    })
}

/// Starts a shell with a command on a server. The inner error is what was
/// said when the command failed.
pub fn shell_by(
    server: &str,
    command: &str,
    may_ask: bool,
    as_root: bool,
) -> io::Result<Result<Shell, String>> {
    let started = REMOTE.command_there(server, command, may_ask, as_root, shell)?;
    Ok(started.map(Shell::from))
}

/// Runs a short command on a server: whether it went well, its output, and
/// what it said besides.
pub fn output(server: &str, command: &str, as_root: bool) -> io::Result<(bool, String, String)> {
    let read = |input: File, mut output: ChildStdout, _: bool| {
        drop(input);
        let mut all = Vec::new();
        output.read_to_end(&mut all)?;
        match all.is_empty() {
            // It may not have run at all: then the number tells.
            true => Err(ErrorKind::UnexpectedEof.into()),
            false => Ok(all),
        }
    };
    match REMOTE.command_there(server, command, true, as_root, read)? {
        Ok(mut started) => {
            let worked = code_of(&mut started.child) == Some(0);
            end(&mut started.child);
            let said = started.said.recv_timeout(Duration::from_secs(1));
            let output = String::from_utf8_lossy(&started.made).into_owned();
            Ok((worked, output, said.unwrap_or_default()))
        }
        Err(said) => Ok((false, String::new(), said)),
    }
}

/// An error that a window has told already gets the kind `Interrupted`, as
/// after "Cancel".
pub fn told_already(error: io::Error) -> io::Error {
    match error.get_ref() {
        Some(inner) if inner.is::<Changed>() => io::Error::new(ErrorKind::Interrupted, error),
        _ => error,
    }
}

fn refuse(host: &Host, error: &io::Error) {
    *lock(&host.refused) = Some(Refusal {
        at: Instant::now(),
        kind: error.kind(),
        text: error.to_string(),
        warn: error.get_ref().is_some_and(|e| e.is::<Changed>()),
    });
}

/// Whether its files are reached through a shell.
pub fn is_by_shell(path: &Path) -> bool {
    REMOTE.host(path).by_shell.load(Ordering::Relaxed)
}

/// Whether a copy between these goes through this computer although both are
/// on servers.
pub fn goes_through_here(source: &Path, target: &Path) -> bool {
    !device::same_place(source, target)
        || device::is_ssh(source) && REMOTE.host(source).no_commands.load(Ordering::Relaxed)
}

/// For what a server does by itself, which takes a shell also where there is
/// SFTP. `Unsupported` where there is none.
fn by_command<T>(path: &Path, act: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let host = REMOTE.host(path);
    let has_none = || host.no_commands.load(Ordering::Relaxed);
    if has_none() {
        return Err(ErrorKind::Unsupported.into());
    }
    match act() {
        Err(_) if has_none() => Err(ErrorKind::Unsupported.into()),
        done => done,
    }
}

/// Does it with SFTP; or with a shell, also when signing in finds only then
/// that there is no SFTP. Nothing was done in that case.
macro_rules! either {
    ($path:expr, $sftp:expr, $shell:expr) => {{
        if !is_by_shell($path) {
            let done = $sftp;
            if done.is_ok() || !is_by_shell($path) {
                return done;
            }
        }
        $shell
    }};
}

struct Refusal {
    at: Instant,
    kind: ErrorKind,
    text: String,
    /// The user has to be warned of it in a window, once.
    warn: bool,
}

/// The server has another fingerprint than the one that is known.
#[derive(Debug)]
struct Changed(String);

impl std::error::Error for Changed {}

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(server) = self;
        write!(
            f,
            "{server} has another fingerprint than before, so there is no connection."
        )
    }
}

/// What is known of one server.
#[derive(Default)]
struct Host {
    name: String,
    /// Signed in, and not in use. A long copy has one of its own, so folders
    /// can be read meanwhile.
    idle: Mutex<Vec<Connection>>,
    /// Held while signing in, so that nothing is asked twice.
    gate: Mutex<()>,
    signed_in: AtomicBool,
    /// It refuses SFTP, but its program for it can be started.
    starts_own: AtomicBool,
    /// It has not even that: a shell does it, see [`shells`].
    by_shell: AtomicBool,
    /// It lets the user in for files only.
    no_commands: AtomicBool,
    refused: Mutex<Option<Refusal>>,
    /// For what is done there as the user root.
    as_root: bool,
    /// Passwords that were right, by question. The usual user and root have
    /// them together.
    answers: Arc<Mutex<HashMap<String, String>>>,
    /// Copies that wait for the server to come back.
    waiting: AtomicUsize,
    /// The user has stopped the test that this is for.
    given_up: AtomicBool,
    /// Unfinished uploads, to go on with when the user tries again.
    parts: Mutex<HashMap<PathBuf, Part>>,
}

/// How much of a file with this size and date the server has.
struct Part {
    size: u64,
    modified: Option<SystemTime>,
    sure: u64,
}

/// One start of `ssh.exe`, until it is signed in.
struct Attempt {
    host: Arc<Host>,
    child: Mutex<Option<Child>>,
    given: Mutex<Vec<(String, String)>>,
    cancelled: AtomicBool,
}

#[derive(Default)]
struct Remote {
    main: AtomicUsize,
    /// From the settings.
    own: Mutex<Vec<Server>>,
    /// By name, and whether they are for root.
    hosts: Mutex<HashMap<(String, bool), Arc<Host>>>,
    attempts: Mutex<HashMap<String, Arc<Attempt>>>,
    /// The passwords of the last test that went well, so that connecting does
    /// not ask for them again.
    tested: Mutex<Option<(Server, HashMap<String, String>)>>,
    /// The name of the pipe, once it is there.
    pipe: Mutex<Option<String>>,
}

static REMOTE: LazyLock<Remote> = LazyLock::new(Remote::default);

struct Servers;

/// Those that have it.
struct Sftp;

/// What the server says that has SFTP switched off.
const NO_SFTP: &str = "subsystem request failed";

/// Starts the program for SFTP where systems have it. Any shell can read this,
/// and `&&` or `|` would mean something to the one of Windows.
const OWN_SFTP: &str = "exec sh -c 'for p in /usr/lib/openssh/sftp-server \
    /usr/libexec/openssh/sftp-server /usr/lib/ssh/sftp-server /usr/libexec/sftp-server \
    /usr/lib/sftp-server /usr/local/libexec/sftp-server /opt/lib/sftp-server \
    /opt/libexec/sftp-server /run/current-system/sw/libexec/sftp-server; \
    do if [ -x $p ]; then exec $p; fi; done; exit 127'";

/// Starts the program for SFTP as root, or else a shell, and says which.
const FILES_AS_ROOT: &str = "for p in /usr/lib/openssh/sftp-server \
    /usr/libexec/openssh/sftp-server /usr/lib/ssh/sftp-server /usr/libexec/sftp-server \
    /usr/lib/sftp-server /usr/local/libexec/sftp-server /opt/lib/sftp-server \
    /opt/libexec/sftp-server /run/current-system/sw/libexec/sftp-server; \
    do if [ -x $p ]; then echo @mark-sftp >&2; exec $p; fi; done; \
    echo @mark-shell >&2; exec env LC_ALL=C sh";
/// What the script says when the server has no sudo.
const NO_SUDO: &str = "no-sudo-there";
/// The place of the password for sudo among the answers.
const SUDO: &str = "sudo";

/// A command that runs a script as root: with sudo, unless one is root
/// already. The password comes over the input, after the `prompt`.
fn by_sudo(prompt: &str, script: &str) -> String {
    let (prompt, script) = (quoted(prompt), quoted(script));
    let whole = format!(
        "if [ \"$(id -u)\" = 0 ]; then exec sh -c {script}; fi; \
         PATH=$PATH:/usr/local/bin:/opt/bin; command -v sudo >/dev/null 2>&1 || {{ \
         echo {NO_SUDO} >&2; exit 127; }}; \
         exec env LC_ALL=C sudo -S -p {prompt} -- sh -c {script}"
    );
    format!("exec sh -c {}", quoted(&whole))
}

/// The same in a terminal, where sudo asks by itself.
pub fn by_sudo_in_terminal(script: &str) -> String {
    let script = quoted(script);
    let whole = format!(
        "if [ \"$(id -u)\" = 0 ]; then exec sh -c {script}; fi; \
         PATH=$PATH:/usr/local/bin:/opt/bin; exec sudo -- sh -c {script}"
    );
    format!("exec sh -c {}", quoted(&whole))
}

/// What a script that [`by_sudo`] runs says, or sudo itself.
#[derive(Debug, PartialEq, Eq)]
enum Heard {
    Asks,
    /// It is root now, and there is SFTP or a shell.
    Sftp,
    Shell,
}

/// Like [`listen`], but tells at once when one of the marks comes. They are
/// not in what was said.
fn hear(mut errors: impl Read + Send + 'static, mark: &str) -> (Receiver<Heard>, Receiver<String>) {
    let (tell, heard) = channel();
    let (sender, said) = channel();
    let mark = mark.as_bytes().to_vec();
    let _ = thread::Builder::new()
        .name("ssh-said".to_owned())
        .spawn(move || {
            let mut tell = Some(tell);
            let (mut all, mut piece) = (Vec::new(), [0; 1024]);
            while let Ok(count @ 1..) = errors.read(&mut piece) {
                all.extend_from_slice(&piece[..count]);
                while let Some(at) = all.windows(mark.len()).position(|part| part == mark) {
                    let rest = &all[at + mark.len()..];
                    let kinds = [
                        (&b"-password"[..], Heard::Asks),
                        (b"-sftp\n", Heard::Sftp),
                        (b"-shell\n", Heard::Shell),
                    ];
                    let found = kinds.into_iter().find(|(word, _)| rest.starts_with(word));
                    let Some((word, kind)) = found else {
                        // The rest of it has not come yet.
                        break;
                    };
                    all.drain(at..at + mark.len() + word.len());
                    if let Some(tell) = &tell {
                        let _ = tell.send(kind);
                    }
                }
                if all.len() > SAID {
                    all.drain(..all.len() - SAID / 2);
                }
            }
            // Whoever waits for a mark has to know that none comes.
            tell.take();
            let _ = sender.send(String::from_utf8_lossy(&all).into_owned());
        });
    (heard, said)
}

/// Why sudo did not do it, from what it said.
fn explain_sudo(server: &str, error: io::Error, said: &str) -> io::Error {
    if error.kind() == ErrorKind::Interrupted {
        return error;
    }
    let has = |words: &[&str]| words.iter().any(|word| said.contains(word));
    let why = if has(&[NO_SUDO]) {
        "There is no sudo on it. If it lets root sign in, use a connection of its own for that."
    } else if has(&["not in the sudoers", "not allowed to", "may not run sudo"]) {
        "Your user may not use sudo there. Its administrator can allow it."
    } else if has(&["incorrect password", "no password was provided"]) {
        "The password was wrong too often."
    } else if has(&["must have a tty", "terminal is required"]) {
        "Its sudo works in terminals only (requiretty). Open a terminal instead, with Navigate > \
         Open terminal here."
    } else {
        let lines: Vec<&str> = said.lines().map(str::trim).collect();
        let lines: Vec<&str> = lines.into_iter().filter(|l| !l.is_empty()).collect();
        let last = lines[lines.len().saturating_sub(3)..].join("\n");
        let text = format!("Cannot work as root on {server}:\n{last}");
        return io::Error::new(ErrorKind::PermissionDenied, text);
    };
    let text = format!("Cannot work as root on {server}:\n{why}");
    io::Error::new(ErrorKind::PermissionDenied, text)
}

/// Starts a shell without the server's own settings for the language.
const SHELL: &str = "exec env LC_ALL=C sh";

/// Lets [`device`] reach servers.
pub fn register() {
    device::register_servers(Arc::new(Servers));
}

/// The window that gets [`WM_APP_ASK`].
pub fn set_window(main: HWND) {
    REMOTE.main.store(main.0 as usize, Ordering::Relaxed);
}

/// The servers from the settings. Connections to changed ones are not used
/// any more.
pub fn set_own(servers: &[Server]) {
    crate::remote::dav::set_own(servers);
    crate::remote::s3::set_own(servers);
    let ssh = servers.iter().filter(|s| s.protocol == Protocol::Sftp);
    let servers = &ssh.cloned().collect::<Vec<_>>()[..];
    let mut own = lock(&REMOTE.own);
    if *own != servers {
        lock(&REMOTE.hosts).retain(|_, host| {
            let named = |list: &[Server]| list.iter().find(|s| s.name == host.name).cloned();
            let same = named(&own) == named(servers);
            if !same {
                shells::forget(&host.name);
            }
            same
        });
        *own = servers.to_vec();
    }
}

/// The addresses of those that the user has signed in to.
pub fn connected() -> Vec<PathBuf> {
    let hosts = lock(&REMOTE.hosts);
    let hosts = hosts.values();
    hosts
        .filter(|host| host.signed_in.load(Ordering::Relaxed))
        .map(|host| device::as_root(&device::server_root(&host.name), host.as_root))
        .collect()
}

/// Ends the connections, also those for its containers, and forgets the
/// passwords; with `only_root` only what was for root.
pub fn disconnect(server: &str, only_root: bool) {
    let mut gone = Vec::new();
    lock(&REMOTE.hosts).retain(|(name, as_root), host| {
        let stays = !name.eq_ignore_ascii_case(server) || only_root && !as_root;
        if !stays {
            gone.push(host.clone());
        } else if name.eq_ignore_ascii_case(server) {
            lock(&host.answers).remove(SUDO);
        }
        stays
    });
    for host in &gone {
        // Nothing that still runs may sign in again.
        host.signed_in.store(false, Ordering::Relaxed);
        host.given_up.store(true, Ordering::Relaxed);
    }
    if only_root {
        shells::forget_place(&device::as_root(&device::server_root(server), true));
    } else {
        lock(&REMOTE.tested).take_if(|(tested, _)| tested.name.eq_ignore_ascii_case(server));
        crate::remote::containers::use_sudo(server, false);
        shells::forget(server);
    }
    end_aside(gone);
}

/// Ending a program may take a moment, and the window must not wait.
pub fn end_aside<T: Send + 'static>(gone: T) {
    let _ = thread::Builder::new()
        .name("disconnect".to_owned())
        .spawn(move || drop(gone));
}

/// Those from the settings, then those from the config file of OpenSSH.
pub fn all() -> Vec<Server> {
    let mut all = lock(&REMOTE.own).clone();
    for host in configured() {
        if !all.iter().any(|s| s.name.eq_ignore_ascii_case(&host.name)) {
            all.push(host);
        }
    }
    all
}

/// Which computer the name of a connection stands for.
pub fn address(name: &str) -> String {
    let server = all()
        .into_iter()
        .find(|s| s.name.eq_ignore_ascii_case(name));
    server.map_or_else(|| name.to_owned(), |s| format!("{}:{}", s.host, s.port))
}

/// Those from the config file of OpenSSH.
pub fn configured() -> Vec<Server> {
    let Some(home) = std::env::var_os("USERPROFILE").filter(|home| !home.is_empty()) else {
        return Vec::new();
    };
    let folder = Path::new(&home).join(".ssh");
    let text = |path: &Path| fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned());
    let Ok(config) = text(&folder.join("config")) else {
        return Vec::new();
    };
    servers::hosts_in(&config, &|pattern| {
        let pattern = match pattern.strip_prefix("~/") {
            Some(below) => Path::new(&home).join(below),
            None => folder.join(pattern),
        };
        let last = pattern.file_name().unwrap_or_default().to_string_lossy();
        let Some((start, end)) = last.split_once('*') else {
            return text(&pattern).into_iter().collect();
        };
        let found = pattern.parent().map(fs::read_dir);
        let mut paths: Vec<_> = found
            .into_iter()
            .flatten()
            .flatten()
            .flatten()
            .filter(|item| {
                let name = item.file_name().to_string_lossy().into_owned();
                name.starts_with(start) && name[start.len()..].ends_with(end)
            })
            .map(|item| item.path())
            .collect();
        paths.sort();
        paths.iter().filter_map(|path| text(path).ok()).collect()
    })
}

fn program() -> io::Result<PathBuf> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let program = Path::new(&root).join(r"System32\OpenSSH\ssh.exe");
    if program.is_file() {
        return Ok(program);
    }
    Err(io::Error::new(
        ErrorKind::NotFound,
        "The SSH client of Windows is missing. Add \"OpenSSH Client\" in the Windows settings, \
         under System, Optional features.",
    ))
}

/// How `ssh.exe` finds the server. What follows is run there.
fn destination(server: &Server) -> Vec<OsString> {
    let mut words: Vec<OsString> = Vec::new();
    for (option, value) in [
        ("-l", &server.user),
        ("-p", &server.port),
        ("-i", &server.key),
    ] {
        if !value.is_empty() {
            words.extend([option.into(), value.into()]);
        }
    }
    words.extend(["--".into(), OsString::from(&server.host)]);
    words
}

fn server_called(name: &str) -> Server {
    let called = |s: &Server| s.name.eq_ignore_ascii_case(name);
    let own = lock(&REMOTE.own).iter().find(|s| called(s)).cloned();
    let known = own.or_else(|| configured().into_iter().find(called));
    known.unwrap_or_else(|| Server::named(name))
}

/// Signs in, and gives the folder to start in.
pub fn connect(server: &Server) -> io::Result<PathBuf> {
    if server.protocol.is_web() {
        return crate::remote::dav::connect(server);
    }
    if server.protocol == Protocol::S3 {
        return crate::remote::s3::connect(server);
    }
    let root = device::server_root(&server.name);
    let home = home(&root).map_err(told_already)?;
    Ok(server.start().unwrap_or(home))
}

/// The folder in which one is after signing in.
fn home(root: &Path) -> io::Result<PathBuf> {
    either!(
        root,
        REMOTE
            .on(root, true, &Cell::new(false), &mut |client, _| client
                .real_path(b"."))
            .map(|home| servers::path_at(root.to_path_buf(), &home)),
        shells::start(root.to_path_buf())
    )
}

/// A try to connect that nothing else uses. Dropped, it ends.
pub struct Testing {
    stop: Box<dyn Fn()>,
    /// What to tell the user.
    pub said: Receiver<io::Result<String>>,
}

impl Testing {
    pub fn new(said: Receiver<io::Result<String>>, stop: impl Fn() + 'static) -> Self {
        let stop = Box::new(stop);
        Self { stop, said }
    }
}

impl Drop for Testing {
    fn drop(&mut self) {
        (self.stop)();
    }
}

fn give_up(host: &Arc<Host>) {
    host.given_up.store(true, Ordering::Relaxed);
    let attempts = lock(&REMOTE.attempts);
    for attempt in attempts.values() {
        if Arc::ptr_eq(&attempt.host, host)
            && let Some(child) = &mut *lock(&attempt.child)
        {
            let _ = child.kill();
        }
    }
}

/// Signs in to a server, which need not be a saved one, and reads its first
/// folder. An error of the kind `Interrupted` was told already.
pub fn test(server: Server) -> io::Result<Testing> {
    if server.protocol.is_web() {
        return crate::remote::dav::test(server);
    }
    if server.protocol == Protocol::S3 {
        return crate::remote::s3::test(server);
    }
    let host = Arc::new(Host {
        name: server.name.clone(),
        ..Host::default()
    });
    let (tell, said) = channel();
    let tested = host.clone();
    thread::Builder::new()
        .name("ssh-test".to_owned())
        .spawn(move || {
            let result = REMOTE.test(&tested, &server);
            let _ = tell.send(result);
        })?;
    Ok(Testing::new(said, move || give_up(&host)))
}

/// Asks the user something in the window, and waits for the answer.
pub fn ask_user(server: &str, text: &str, kind: Kinds) -> Option<String> {
    REMOTE.ask_user(server, text, kind)
}

/// Whether this is the thread of the window, which must not wait for one.
pub fn is_window_thread() -> bool {
    REMOTE.is_window_thread()
}

/// Opens a terminal in a folder on a server, or on this computer.
pub fn open_terminal(folder: &Path) -> io::Result<()> {
    if device::is_container(folder) {
        let mut command = crate::remote::containers::terminal(folder)?;
        return command.creation_flags(CREATE_NEW_CONSOLE).spawn().map(drop);
    }
    if !device::is_ssh(folder) {
        let shell = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let mut command = Command::new(shell);
        command
            .current_dir(folder)
            .creation_flags(CREATE_NEW_CONSOLE);
        return command.spawn().map(drop);
    }
    let name = device::name_of(folder).unwrap_or_default();
    let mut there = in_folder(&servers::remote_path(folder));
    if device::is_as_root(folder) {
        there = there.map(|script| by_sudo_in_terminal(&script));
    }
    let there = there.map(OsString::from);
    let mut command = terminal(&name, there)?;
    command.creation_flags(CREATE_NEW_CONSOLE).spawn().map(drop)
}

/// `ssh.exe` for a terminal, in which `there` runs, or else the usual shell.
pub fn terminal(server: &str, there: Option<OsString>) -> io::Result<Command> {
    let server = server_called(server);
    if let Some(problem) = server.problem() {
        return Err(io::Error::other(problem));
    }
    let mut command = Command::new(program()?);
    command.arg("-t").args(destination(&server)).args(there);
    Ok(command)
}

/// What comes from a command on a server.
#[derive(Debug)]
pub enum Said {
    Text(Vec<u8>),
    /// The number that it ended with; none after a signal.
    End(io::Result<Option<i32>>),
}

/// A command on a server. Dropped, its connection ends.
pub struct Running {
    attempt: Arc<Attempt>,
    pub said: Receiver<Said>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.attempt.cancelled.store(true, Ordering::Relaxed);
        if let Some(child) = &mut *lock(&self.attempt.child) {
            let _ = child.kill();
        }
    }
}

/// Runs a command in a folder on a server or in a container, without a
/// terminal and without input. Returns at once.
pub fn run(folder: &Path, command: &str) -> io::Result<Running> {
    if device::is_container(folder) {
        return crate::remote::containers::run(folder, command);
    }
    let there = words_in(&servers::remote_path(folder), command);
    run_there(folder, there, device::is_as_root(folder))
}

/// Runs a program of this computer in the same way.
pub fn run_here(command: Command) -> io::Result<Running> {
    run_by(Arc::default(), move |running, tell| {
        follow(command, None, running, tell)
    })
}

/// Runs a script on the server of `folder`.
pub fn run_there(folder: &Path, mut there: String, as_root: bool) -> io::Result<Running> {
    if as_root {
        // The password may come although nobody asks: the command must not
        // get it.
        there = by_sudo("", &format!("exec </dev/null; {there}"));
    }
    let from = folder.to_path_buf();
    run_by(REMOTE.host(folder), move |running, tell| {
        // Whoever has a connection has answered all questions.
        reach(&from)?;
        let host = &running.host;
        let proof = secret();
        let mut command = REMOTE.command(host, &proof)?;
        command.args(destination(&server_called(&host.name)));
        command.arg(there);
        lock(&REMOTE.attempts).insert(proof.clone(), running.clone());
        let password = lock(&host.answers).get(SUDO).filter(|_| as_root).cloned();
        let end = follow(command, password, running, tell);
        lock(&REMOTE.attempts).remove(&proof);
        end
    })
}

fn run_by(
    host: Arc<Host>,
    work: impl FnOnce(&Arc<Attempt>, &SyncSender<Said>) -> io::Result<Option<i32>> + Send + 'static,
) -> io::Result<Running> {
    let (tell, said) = sync_channel(64);
    let attempt = Arc::new(Attempt {
        host,
        child: Mutex::new(None),
        given: Mutex::default(),
        cancelled: AtomicBool::new(false),
    });
    let running = attempt.clone();
    thread::Builder::new()
        .name("command".to_owned())
        .spawn(move || {
            let end = work(&running, &tell);
            let _ = tell.send(Said::End(end));
        })?;
    Ok(Running { attempt, said })
}

/// Runs `ssh.exe` to its end and passes on what it says.
fn follow(
    mut command: Command,
    password: Option<String>,
    running: &Attempt,
    tell: &SyncSender<Said>,
) -> io::Result<Option<i32>> {
    let ends = {
        // Stopped before this, it does not start; later, it is killed.
        let mut slot = lock(&running.child);
        if running.cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        // With the null device ssh.exe never tells that the input is over, and
        // what reads it there would wait forever.
        let child = slot.insert(command.stdin(Stdio::piped()).spawn()?);
        let input = child.stdin.take();
        if let (Some(mut input), Some(password)) = (input, password) {
            input.write_all(format!("{password}\n").as_bytes())?;
        }
        (child.stdout.take(), child.stderr.take())
    };
    drop(command);
    let read = |from: Option<Box<dyn Read + Send>>| {
        let tell = tell.clone();
        thread::Builder::new()
            .name("ssh-output".to_owned())
            .spawn(move || {
                let mut piece = vec![0; 16 * 1024];
                let Some(mut from) = from else { return };
                while let Ok(count @ 1..) = from.read(&mut piece) {
                    if tell.send(Said::Text(piece[..count].to_vec())).is_err() {
                        break;
                    }
                }
            })
    };
    let readers = [
        read(ends.0.map(|end| Box::new(end) as _)),
        read(ends.1.map(|end| Box::new(end) as _)),
    ];
    let code = loop {
        // Not held for long, so that it can be stopped.
        if let Some(child) = &mut *lock(&running.child)
            && let Some(status) = child.try_wait()?
        {
            break status.code();
        }
        thread::sleep(Duration::from_millis(30));
    };
    for reader in readers.into_iter().flatten() {
        let _ = reader.join();
    }
    Ok(code)
}

/// The command as it goes to the shell there. If the folder is gone nothing
/// runs: the command may mean files in it.
fn words_in(folder: &[u8], command: &str) -> String {
    match in_quotes(folder) {
        Some(folder) => format!("cd {folder} || exit 1; {command}"),
        None => command.into(),
    }
}

/// `None` on Windows, where the shell may be one of several quite different
/// ones.
fn in_quotes(folder: &[u8]) -> Option<String> {
    if let [b'/', drive, b':', ..] = folder
        && drive.is_ascii_alphabetic()
    {
        return None;
    }
    Some(quoted(&String::from_utf8_lossy(folder)))
}

/// One word for a shell of Unix.
pub fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Whether commands start in the folder, and not in the home folder.
pub fn runs_in(folder: &Path) -> bool {
    in_quotes(&servers::remote_path(folder)).is_some()
}

/// The command for a shell on the server that starts in `folder`.
/// `None` on Windows, where it may be one of several quite different shells.
fn in_folder(folder: &[u8]) -> Option<String> {
    in_quotes(folder).map(|folder| format!("cd {folder}; exec $SHELL -l"))
}

impl Remote {
    fn host(&self, path: &Path) -> Arc<Host> {
        let name = device::name_of(path).unwrap_or_default();
        self.host_called(name, device::is_as_root(path))
    }

    fn host_called(&self, name: String, as_root: bool) -> Arc<Host> {
        let answers = match as_root {
            true => self.host_called(name.clone(), false).answers.clone(),
            false => Arc::default(),
        };
        let mut hosts = lock(&self.hosts);
        let host = hosts.entry((name.to_lowercase(), as_root));
        let host = host.or_insert_with(|| {
            Arc::new(Host {
                name,
                as_root,
                answers,
                ..Host::default()
            })
        });
        host.clone()
    }

    /// Runs `act` with a connection for SFTP. One that was kept may have been lost
    /// since; then it is run again with a new one, unless it has `sent`
    /// something already.
    fn on<T>(
        &'static self,
        path: &Path,
        may_ask: bool,
        sent: &Cell<bool>,
        act: &mut dyn FnMut(&mut Client, &[u8]) -> io::Result<T>,
    ) -> io::Result<T> {
        let host = self.host(path);
        let remote = servers::remote_path(path);
        let started = Instant::now();
        loop {
            let (mut connection, was_kept) = match self.connection(&host, may_ask, started) {
                Ok(connection) => connection,
                Err(error) => {
                    if may_ask {
                        self.warn_if_changed(&host);
                    }
                    return Err(error);
                }
            };
            let result = act(&mut connection.client, &remote);
            if !connection.client.is_broken() {
                let mut idle = lock(&host.idle);
                if idle.len() < KEPT {
                    idle.push(connection);
                }
                return result;
            }
            drop(connection);
            if !was_kept || sent.get() || result.is_ok() {
                return result;
            }
            // The others are as old.
            lock(&host.idle).clear();
        }
    }

    /// The panel has only one line for the reason, too little for this one.
    fn warn_if_changed(&self, host: &Host) {
        let warn = lock(&host.refused)
            .as_mut()
            .is_some_and(|refusal| std::mem::take(&mut refusal.warn));
        if warn {
            self.ask_user(&host.name, "", Kinds::Changed);
        }
    }

    /// A connection, and whether it was there before. Without `may_ask` it
    /// is only for a server that the user has signed in to.
    fn connection(
        &'static self,
        host: &Arc<Host>,
        may_ask: bool,
        started: Instant,
    ) -> io::Result<(Connection, bool)> {
        let kept = || lock(&host.idle).pop();
        if let Some(connection) = kept() {
            return Ok((connection, true));
        }
        let _gate = lock(&host.gate);
        if let Some(connection) = kept() {
            return Ok((connection, true));
        }
        if host.by_shell.load(Ordering::Relaxed) {
            return Err(without_sftp());
        }
        self.may_sign_in(host, may_ask, started)?;
        match self.sign_in(host, &server_called(&host.name)) {
            Ok(way) => {
                host.signed_in.store(true, Ordering::Relaxed);
                match way {
                    Way::Sftp(connection) => Ok((connection, false)),
                    Way::Shell(shell) => {
                        let root = device::server_root(&host.name);
                        shells::keep(&device::as_root(&root, host.as_root), shell);
                        Err(without_sftp())
                    }
                }
            }
            Err(error) => {
                refuse(host, &error);
                Err(error)
            }
        }
    }

    /// Fails if it is no use to try, or not allowed. Call it with the gate held.
    fn may_sign_in(&self, host: &Host, may_ask: bool, started: Instant) -> io::Result<()> {
        // Whoever waited here would only be asked the same again.
        if let Some(refusal) = &*lock(&host.refused)
            && refusal.at >= started
        {
            return Err(io::Error::new(refusal.kind, refusal.text.clone()));
        }
        if !may_ask && !host.signed_in.load(Ordering::Relaxed) {
            let text = format!("There is no connection to {}.", host.name);
            return Err(io::Error::new(ErrorKind::NotConnected, text));
        }
        if self.is_window_thread() {
            // It may have to ask something, which would wait for this.
            let text = format!("There is no connection to {} at the moment.", host.name);
            return Err(io::Error::new(ErrorKind::NotConnected, text));
        }
        Ok(())
    }

    fn test(&'static self, host: &Arc<Host>, server: &Server) -> io::Result<String> {
        let name = &server.name;
        let mut way = self.sign_in(host, server).map_err(|error| {
            if !error.get_ref().is_some_and(|e| e.is::<Changed>()) {
                return error;
            }
            self.ask_user(name, "", Kinds::Changed);
            io::Error::new(ErrorKind::Interrupted, error)
        })?;
        *lock(&self.tested) = Some((server.clone(), lock(&host.answers).clone()));
        let folder = match (server.start(), &mut way) {
            (Some(start), _) => Ok(servers::remote_path(&start)),
            (None, Way::Sftp(connection)) => connection.client.real_path(b"."),
            (None, Way::Shell(shell)) => Ok(shell.client().folder().to_vec()),
        };
        let shown = |folder: &[u8]| String::from_utf8_lossy(folder).into_owned();
        let read = folder.and_then(|folder| {
            let first = &mut |_| ControlFlow::Break(());
            let read = match &mut way {
                Way::Sftp(connection) => connection.client.list(&folder, first),
                Way::Shell(shell) => shell.client().list(&folder, first),
            };
            read.map_err(|error| {
                let text = format!("{} cannot be opened: {error}", shown(&folder));
                io::Error::new(error.kind(), text)
            })?;
            Ok(folder)
        });
        match read {
            Ok(folder) => {
                let own = match way {
                    Way::Shell(_) => "\nIt has no SFTP, so FN reaches the files through its shell.",
                    Way::Sftp(_) if host.starts_own.load(Ordering::Relaxed) => {
                        "\nIt has SFTP switched off, so FN starts its program sftp-server."
                    }
                    Way::Sftp(_) => "",
                };
                Ok(format!(
                    "The connection to {name} works.\nIt opens the folder {}{own}",
                    shown(&folder)
                ))
            }

            Err(error) => {
                let text =
                    format!("Signing in to {name} works, but not its first folder.\n{error}");
                Err(io::Error::other(text))
            }
        }
    }

    fn is_window_thread(&self) -> bool {
        let main = HWND(self.main.load(Ordering::Relaxed) as *mut _);
        // SAFETY: a window that is gone has thread 0.
        !main.is_invalid()
            && unsafe { GetWindowThreadProcessId(main, None) == GetCurrentThreadId() }
    }

    /// `ssh.exe` without a window, which asks here. The server and what to do
    /// there are still missing.
    fn command(&'static self, host: &Host, proof: &str) -> io::Result<Command> {
        let mut command = Command::new(program()?);
        // The user's own config applies, but not what is for terminals.
        for option in [
            "ClearAllForwardings=yes",
            "PermitLocalCommand=no",
            "RemoteCommand=none",
            "RequestTTY=no",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=3",
        ] {
            command.args(["-o", option]);
        }
        #[cfg(test)]
        if let Ok(words) = std::env::var("FERRUM_SSH_OPTIONS") {
            // Tests must not use the files of the user.
            command.args(words.split('|'));
        }
        if host.signed_in.load(Ordering::Relaxed) {
            // It was there before: Cancel should not take long now.
            command.args(["-o", "ConnectTimeout=10"]);
        }
        command
            .env("SSH_ASKPASS", std::env::current_exe()?)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(PIPE, self.pipe()?)
            .env(PROOF, proof)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW);
        Ok(command)
    }

    /// Signs in, and finds out how the files can be reached.
    fn sign_in(&'static self, host: &Arc<Host>, server: &Server) -> io::Result<Way> {
        self.prepare(host, server)?;
        let set = |flag: &AtomicBool, on| flag.store(on, Ordering::Relaxed);
        let explain = |failure: Failure| Err(explain(&host.name, failure.error, &failure.said));
        if host.as_root {
            let files = |input: File, output: ChildStdout, by_shell: bool| match by_shell {
                true => shell(input, output, true).map(Files::Shell),
                false => sftp(input, output, false).map(Files::Sftp),
            };
            return match self.start(host, server, What::AsRoot(FILES_AS_ROOT), files) {
                Ok(Started { made, child, said }) => Ok(match made {
                    Files::Sftp(made) => Way::Sftp(Started { made, child, said }.into()),
                    Files::Shell(made) => {
                        set(&host.by_shell, true);
                        Way::Shell(Started { made, child, said }.into())
                    }
                }),
                Err(failure) if failure.sudo || failure.ran() => {
                    Err(explain_sudo(&host.name, failure.error, &failure.said))
                }
                Err(failure) => explain(failure),
            };
        }
        let own = host.starts_own.load(Ordering::Relaxed);
        let by_shell = host.by_shell.load(Ordering::Relaxed);
        let mut refused = None;
        if !own && !by_shell {
            match self.start(host, server, What::Sftp, sftp) {
                Ok(started) => return Ok(Way::Sftp(started.into())),
                Err(failure) if !failure.has_no_sftp() => return explain(failure),
                Err(failure) => refused = Some(failure),
            }
        }
        if !by_shell {
            match self.start(host, server, What::Command(OWN_SFTP), sftp) {
                Ok(started) => {
                    set(&host.starts_own, true);
                    return Ok(Way::Sftp(started.into()));
                }
                Err(failure) if own || !(failure.ran() || failure.has_no_sftp()) => {
                    set(&host.starts_own, false);
                    return explain(failure);
                }
                Err(_) => {}
            }
        }
        match self.start(host, server, What::Command(SHELL), shell) {
            Ok(started) => {
                set(&host.by_shell, true);
                Ok(Way::Shell(started.into()))
            }
            Err(failure) if failure.error.kind() == ErrorKind::Unsupported => {
                let text = format!(
                    "Signing in to {} works, but the server gives no access to files (SFTP), and \
                     its shell cannot be used instead.\n{}",
                    host.name, failure.error
                );
                Err(io::Error::new(ErrorKind::Unsupported, text))
            }
            Err(failure) if failure.ran() => explain(refused.unwrap_or(failure)),
            Err(failure) => explain(failure),
        }
    }

    fn prepare(&self, host: &Host, server: &Server) -> io::Result<()> {
        if let Some(problem) = server.problem() {
            return Err(io::Error::other(problem));
        }
        if let Some((tested, given)) = &*lock(&self.tested)
            && tested == server
        {
            let mut answers = lock(&host.answers);
            if answers.is_empty() {
                answers.clone_from(given);
            }
        }
        Ok(())
    }

    /// Runs a command on the server called `name`; `made` gets its input and
    /// output. The inner error is what was said when the command itself failed.
    fn command_there<T>(
        &'static self,
        name: &str,
        command: &str,
        may_ask: bool,
        as_root: bool,
        made: impl FnOnce(File, ChildStdout, bool) -> io::Result<T>,
    ) -> io::Result<Result<Started<T>, String>> {
        let host = self.host_called(name.to_owned(), as_root);
        let began = Instant::now();
        let _gate = lock(&host.gate);
        self.may_sign_in(&host, may_ask, began)?;
        let server = server_called(name);
        self.prepare(&host, &server)?;
        let script = format!("echo @mark-shell >&2; {command}");
        let what = match as_root {
            true => What::AsRoot(&script),
            false => What::Command(command),
        };
        let failure = match self.start(&host, &server, what, made) {
            Ok(started) => {
                host.signed_in.store(true, Ordering::Relaxed);
                return Ok(Ok(started));
            }
            Err(failure) => failure,
        };
        if failure.sudo {
            let error = explain_sudo(&host.name, failure.error, &failure.said);
            refuse(&host, &error);
            return Err(error);
        }
        if failure.ran() || failure.error.kind() == ErrorKind::Unsupported {
            host.signed_in.store(true, Ordering::Relaxed);
            return Ok(Err(format!("{}\n{}", failure.said, failure.error)));
        }
        let error = explain(&host.name, failure.error, &failure.said);
        refuse(&host, &error);
        if may_ask {
            self.warn_if_changed(&host);
        }
        Err(error)
    }

    /// Starts `ssh.exe` and waits until `made` can use what runs there.
    fn start<T>(
        &'static self,
        host: &Arc<Host>,
        server: &Server,
        what: What,
        made: impl FnOnce(File, ChildStdout, bool) -> io::Result<T>,
    ) -> Result<Started<T>, Failure> {
        let proof = secret();
        let attempt = Arc::new(Attempt {
            host: host.clone(),
            child: Mutex::new(None),
            given: Mutex::default(),
            cancelled: AtomicBool::new(false),
        });
        let mut command = self.command(host, &proof)?;
        let input = input_pipe()?;
        command.env(HANDLES, OVERLAPPED_INPUT).stdin(input.0);
        let mut input = input.1;
        let mark = format!("fn-{}", secret());
        match what {
            What::AsRoot(script) => command.args(destination(server)).arg(by_sudo(
                &format!("{mark}-password"),
                &script.replace("@mark", &mark),
            )),
            What::Sftp => command.arg("-s").args(destination(server)).arg("sftp"),
            What::Command(there) => command.args(destination(server)).arg(there),
        };
        lock(&self.attempts).insert(proof.clone(), attempt.clone());
        let started = {
            // A question that comes at once waits for this.
            let mut slot = lock(&attempt.child);
            command.spawn().map(|mut child| {
                let ends = (child.stdout.take(), child.stderr.take());
                if host.given_up.load(Ordering::Relaxed) {
                    let _ = child.kill();
                }
                *slot = Some(child);
                ends
            })
        };
        // Its end of the pipe has to close when ssh.exe ends.
        drop(command);
        let mut sudo = false;
        let (result, said) = match started {
            Ok((Some(output), Some(errors))) => {
                let (heard, said) = hear(errors, &mark);
                let became = match what {
                    What::AsRoot(_) => self.become_root(host, &attempt, &heard, &mut input),
                    _ => Ok(false),
                };
                sudo = became.is_err();
                let probed = matches!(what, What::Command(SHELL));
                let known = host.by_shell.load(Ordering::Relaxed);
                let done = (probed && !known).then(|| end_later(&attempt));
                let made = became.and_then(|by_shell| made(input, output, by_shell));
                drop(done);
                (made, Some(said))
            }
            Ok(_) => (Err(io::Error::other("ssh.exe cannot be used.")), None),
            Err(error) => (Err(error), None),
        };
        lock(&self.attempts).remove(&proof);
        let child = lock(&attempt.child).take();
        let error = match (result, child, said) {
            (Ok(made), Some(child), Some(said)) => {
                let given = std::mem::take(&mut *lock(&attempt.given));
                lock(&host.answers).extend(given);
                return Ok(Started { made, child, said });
            }
            (Ok(_), ..) => return Err(io::Error::other("ssh.exe cannot be used.").into()),
            (Err(error), child, said) => {
                let cancelled = attempt.cancelled.load(Ordering::Relaxed);
                let code = child.and_then(|mut child| {
                    let code = if cancelled { None } else { code_of(&mut child) };
                    end(&mut child);
                    code
                });
                if cancelled {
                    let text = format!("Signing in to {} was cancelled.", host.name);
                    return Err(io::Error::new(ErrorKind::Interrupted, text).into());
                }
                let said = said.and_then(|s| s.recv_timeout(Duration::from_secs(1)).ok());
                let said = said.unwrap_or_default();
                // Without its own number ssh.exe has not even signed in.
                let sudo = sudo && code != Some(255);
                Failure {
                    error,
                    said,
                    code,
                    sudo,
                }
            }
        };
        if error.ran() || error.has_no_sftp() {
            // Signing in went well: do not ask the same again.
            let given = std::mem::take(&mut *lock(&attempt.given));
            lock(&host.answers).extend(given);
        }
        Err(error)
    }

    /// Waits until the script is root, and gives sudo the password for that.
    /// Whether there is a shell then, and no SFTP.
    fn become_root(
        &self,
        host: &Host,
        attempt: &Attempt,
        heard: &Receiver<Heard>,
        input: &mut File,
    ) -> io::Result<bool> {
        let mut tried: Option<String> = None;
        loop {
            let by_shell = match heard.recv() {
                Ok(Heard::Sftp) => false,
                Ok(Heard::Shell) => true,
                Ok(Heard::Asks) => {
                    let known = match tried {
                        Some(_) => lock(&host.answers).remove(SUDO).and(None),
                        None => lock(&host.answers).get(SUDO).cloned(),
                    };
                    let wrong = tried.is_some();
                    let text = "To work as root, sudo there asks for your password:";
                    let answer =
                        known.or_else(|| self.ask_user(&host.name, text, Kinds::Secret { wrong }));
                    let Some(answer) = answer else {
                        attempt.cancelled.store(true, Ordering::Relaxed);
                        return Err(ErrorKind::Interrupted.into());
                    };
                    input.write_all(format!("{answer}\n").as_bytes())?;
                    tried = Some(answer);
                    continue;
                }
                Err(_) => return Err(ErrorKind::ConnectionAborted.into()),
            };
            if let Some(right) = tried {
                lock(&host.answers).insert(SUDO.to_owned(), right);
            }
            return Ok(by_shell);
        }
    }

    /// The name of the pipe for questions. The first time makes it.
    fn pipe(&'static self) -> io::Result<String> {
        let mut known = lock(&self.pipe);
        if let Some(name) = &*known {
            return Ok(name.clone());
        }
        let name = format!(r"\\.\pipe\ferrum-{}-{}", std::process::id(), secret());
        let first = instance(&name, true)?;
        let served = name.clone();
        thread::Builder::new()
            .name("ssh-ask".to_owned())
            .spawn(move || self.serve(&served, first))?;
        *known = Some(name.clone());
        Ok(name)
    }

    fn serve(&'static self, name: &str, mut waiting: File) {
        loop {
            let came = wait_for_client(&waiting);
            let next = loop {
                match instance(name, false) {
                    Ok(next) => break next,
                    Err(_) => thread::sleep(Duration::from_secs(1)),
                }
            };
            let pipe = std::mem::replace(&mut waiting, next);
            if came {
                // Without the thread the pipe closes, which is a no.
                let _ = thread::Builder::new()
                    .name("ssh-question".to_owned())
                    .spawn(move || self.reply(pipe));
            }
        }
    }

    fn reply(&self, mut pipe: File) {
        let Some(asked) = receive(&mut pipe) else {
            return;
        };
        let mut parts = asked.splitn(3, '\0');
        let mut part = || parts.next().unwrap_or_default();
        let (proof, hint, text) = (part(), part(), part());
        let attempt = lock(&self.attempts).get(proof).cloned();
        let answer = attempt.and_then(|attempt| self.answer(&attempt, hint, text));
        let sent = match answer {
            Some(answer) => send(&mut pipe, &format!("+{answer}")),
            None => send(&mut pipe, "-"),
        };
        if sent.is_ok() {
            // Waits until it was read.
            let _ = pipe.sync_all();
        }
    }

    fn answer(&self, attempt: &Attempt, hint: &str, text: &str) -> Option<String> {
        let gone = [&attempt.cancelled, &attempt.host.given_up];
        if gone.iter().any(|gone| gone.load(Ordering::Relaxed)) {
            return None;
        }
        let kind = match hint {
            _ if text.contains("(yes/no") => Kinds::Trust,
            "confirm" => Kinds::Confirm,
            _ => {
                let mut given = lock(&attempt.given);
                let before = given.iter().position(|(asked, _)| asked == text);
                let wrong = before.is_some();
                if let Some(before) = before {
                    given.remove(before);
                    lock(&attempt.host.answers).remove(text);
                } else if let Some(known) = lock(&attempt.host.answers).get(text).cloned() {
                    given.push((text.to_owned(), known.clone()));
                    return Some(known);
                }
                Kinds::Secret { wrong }
            }
        };
        let is_secret = matches!(kind, Kinds::Secret { .. });
        let answer = self.ask_user(&attempt.host.name, text, kind);
        match &answer {
            // A code from an app is good for one time only.
            Some(answer) if is_secret && is_lasting(text) => {
                lock(&attempt.given).push((text.to_owned(), answer.clone()));
            }
            Some(_) => {}
            None => {
                // ssh.exe would ask twice more.
                attempt.cancelled.store(true, Ordering::Relaxed);
                if let Some(child) = &mut *lock(&attempt.child) {
                    let _ = child.kill();
                }
            }
        }
        answer
    }

    fn ask_user(&self, server: &str, text: &str, kind: Kinds) -> Option<String> {
        let (reply, answer) = channel();
        let raw = Box::into_raw(Box::new(Question {
            server: server.to_owned(),
            text: text.to_owned(),
            kind,
            reply,
        }));
        let main = HWND(self.main.load(Ordering::Relaxed) as *mut _);
        // SAFETY: on success the main window takes ownership of the box; on
        // failure it is reclaimed here.
        unsafe {
            if main.is_invalid()
                || PostMessageW(Some(main), WM_APP_ASK, WPARAM(0), LPARAM(raw as isize)).is_err()
            {
                drop(Box::from_raw(raw));
                return None;
            }
        }
        answer.recv().ok().flatten()
    }
}

/// Whether the same answer will be right the next time.
fn is_lasting(question: &str) -> bool {
    let question = question.to_lowercase();
    let is_code = ["one-time", "otp", "code"]
        .iter()
        .any(|word| question.contains(word));
    !is_code && (question.contains("password") || question.contains("passphrase"))
}

/// Nobody can guess it: the keys of the hasher are random.
pub fn secret() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let part = || RandomState::new().hash_one(count);
    format!("{:016x}{:016x}", part(), part())
}

/// Collects what `ssh.exe` says, and sends it when it has ended. It has to be
/// read all the time, or `ssh.exe` would wait.
pub fn listen(mut errors: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, said) = channel();
    let _ = thread::Builder::new()
        .name("ssh-said".to_owned())
        .spawn(move || {
            let (mut all, mut piece) = (Vec::new(), [0; 1024]);
            while let Ok(count @ 1..) = errors.read(&mut piece) {
                if all.len() < SAID {
                    all.extend_from_slice(&piece[..count]);
                }
            }
            let _ = sender.send(String::from_utf8_lossy(&all).into_owned());
        });
    said
}

/// The way that was asked for is not there; [`shells`] is the other one.
fn without_sftp() -> io::Error {
    io::Error::new(ErrorKind::Unsupported, "The server has no SFTP.")
}

/// Why signing in failed, from what `ssh.exe` said.
fn explain(server: &str, error: io::Error, said: &str) -> io::Error {
    // Nonsense from the server, or the user's own no.
    if matches!(
        error.kind(),
        ErrorKind::InvalidData | ErrorKind::Interrupted
    ) {
        return error;
    }
    let kind = match said.contains("Permission denied") {
        // Trying again would not help, and may get the user locked out.
        true => ErrorKind::PermissionDenied,
        false => ErrorKind::NotConnected,
    };
    if said.contains("IDENTIFICATION HAS CHANGED") {
        return io::Error::new(ErrorKind::NotConnected, Changed(server.to_owned()));
    }
    let lines: Vec<&str> = said
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let last = lines[lines.len().saturating_sub(3)..].join("\n");
    let text = match (last.is_empty(), advice(said)) {
        (true, _) => format!("Cannot connect to {server}: {error}"),
        (false, None) => format!("Cannot connect to {server}:\n{last}"),
        (false, Some(advice)) => {
            format!("Cannot connect to {server}:\n{advice}\n\nThe SSH client says: {last}")
        }
    };
    io::Error::new(kind, text)
}

/// What the words of `ssh.exe` mean, and what to do then.
fn advice(said: &str) -> Option<&'static str> {
    let known = [
        (
            NO_SFTP,
            "Signing in works, but the server gives no access to files (SFTP) at this port. Its \
             settings may have SFTP switched off, or give it a port of its own. Neither its \
             program sftp-server nor a shell could be started instead.",
        ),
        (
            "Could not resolve hostname",
            "No server with this address is found. Check the address, and the network or VPN.",
        ),
        (
            "Connection refused",
            "The computer is there, but nothing answers at this port. Check the port, and \
             whether SSH is switched on there.",
        ),
        (
            "timed out",
            "There is no answer. Check the address and the port, and whether the server is on. \
             A firewall may be in between, too.",
        ),
        (
            "no matching",
            "The server knows only old methods that the SSH client of Windows does not use any \
             more. Update the server, or allow the method in .ssh\\config.",
        ),
        (
            "UNPROTECTED PRIVATE KEY",
            "Other users of this computer can read the private key, so it is not used. Let only \
             your own account read the file.",
        ),
        (
            "not accessible: No such file",
            "The file with the private key is not there. Check its path.",
        ),
        (
            "Permission denied",
            "The server does not let you in. Check the user, and the private key or password.",
        ),
        (
            "kex_exchange_identification",
            "The server ends the connection at once. This may be the port of another service, \
             or the server blocks this computer.",
        ),
    ];
    let found = known.iter().find(|(words, _)| said.contains(words));
    found.map(|(_, advice)| *advice)
}

/// A pipe for the input of `ssh.exe`: its end and ours.
fn input_pipe() -> io::Result<(File, File)> {
    let name = format!(r"\\.\pipe\ferrum-in-{}-{}", std::process::id(), secret());
    let open = PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED;
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let wide = HSTRING::from(&name);
    // SAFETY: the name outlives the call; the new handle is owned by the file
    // from then on, which only passes it to ssh.exe.
    let theirs = unsafe {
        let pipe = CreateNamedPipeW(&wide, open, mode, 1, 0, INPUT_BUFFER, 0, None);
        if pipe.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_handle(pipe.0)
    };
    let ours = File::options().write(true).open(name)?;
    Ok((theirs, ours))
}

fn instance(name: &str, first: bool) -> io::Result<File> {
    let mut open = PIPE_ACCESS_DUPLEX;
    if first {
        // Fails if another program has a pipe of this name.
        open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    // SAFETY: the name outlives the call; the new handle is owned by the file
    // from then on.
    unsafe {
        let name = HSTRING::from(name);
        let pipe = CreateNamedPipeW(
            &name,
            open,
            mode,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            None,
        );
        if pipe.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(pipe.0))
    }
}

fn wait_for_client(pipe: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    let handle = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle());
    // SAFETY: a live pipe without overlapped input and output.
    match unsafe { ConnectNamedPipe(handle, None) } {
        Ok(()) => true,
        Err(error) => error.code() == ERROR_PIPE_CONNECTED.to_hresult(),
    }
}

fn send(pipe: &mut File, text: &str) -> io::Result<()> {
    let mut bytes = (text.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(text.as_bytes());
    pipe.write_all(&bytes)
}

fn receive(pipe: &mut File) -> Option<String> {
    let mut length = [0; 4];
    pipe.read_exact(&mut length).ok()?;
    let length = u32::from_le_bytes(length);
    if length > LONGEST {
        return None;
    }
    let mut bytes = vec![0; length as usize];
    pipe.read_exact(&mut bytes).ok()?;
    String::from_utf8(bytes).ok()
}

/// When `ssh.exe` started this program to ask something: passes that on and
/// prints the answer. Returns the exit code, or `None` for an ordinary start.
pub fn answer_ssh() -> Option<u8> {
    let (pipe, proof) = (std::env::var(PIPE).ok()?, std::env::var(PROOF).ok()?);
    let hint = std::env::var("SSH_ASKPASS_PROMPT").unwrap_or_default();
    if hint == "none" {
        // Only says something, such as "touch the key", and needs no answer.
        return Some(0);
    }
    let words: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|word| word.to_string_lossy().into_owned())
        .collect();
    let answer = pass_on(&pipe, &format!("{proof}\0{hint}\0{}", words.join(" ")));
    let Some(answer) = answer else {
        return Some(1);
    };
    let printed = io::stdout().write_all(format!("{answer}\n").as_bytes());
    Some(u8::from(printed.is_err()))
}

fn pass_on(name: &str, question: &str) -> Option<String> {
    let started = Instant::now();
    let mut pipe = loop {
        match File::options().read(true).write(true).open(name) {
            Ok(pipe) => break pipe,
            // Between two questions there is a moment without a free one.
            Err(error)
                if started.elapsed() < Duration::from_secs(5)
                    && (error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                        || error.kind() == ErrorKind::NotFound) =>
            {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    };
    send(&mut pipe, question).ok()?;
    receive(&mut pipe)?.strip_prefix('+').map(str::to_owned)
}

/// Signs in to the server of `path` again if the connection is gone, which may
/// ask the user something.
pub fn reach(path: &Path) -> io::Result<()> {
    if device::is_container(path) {
        return shells::reach(path);
    }
    if device::is_web(path) {
        return crate::remote::dav::reach(path);
    }
    if device::is_s3(path) {
        return crate::remote::s3::reach(path);
    }
    either!(
        path,
        REMOTE.on(path, true, &Cell::new(false), &mut |client, _| {
            client.real_path(b".").map(drop)
        }),
        shells::reach(path)
    )
}

/// Failures with paths as they are here.
fn from_there(path: &Path, failed: ferrum_core::remote::sftp::Failed) -> Failed {
    let root = device::root_of(path);
    let failed = failed.into_iter();
    failed
        .map(|(path, error)| (servers::path_at(root.clone(), &path), error))
        .collect()
}

/// Whether a copy from or to this path waits for its server to come back.
pub fn is_waiting(path: &Path) -> bool {
    if device::is_web(path) {
        return crate::remote::dav::is_waiting(path);
    }
    if device::is_s3(path) {
        return crate::remote::s3::is_waiting(path);
    }
    device::is_ssh(path) && REMOTE.host(path).waiting.load(Ordering::Relaxed) > 0
}

/// Copies a file with `act`, which gets what it needs to go on after the
/// connection was lost, and the path on the server.
fn carrying<T>(path: &Path, act: impl FnOnce(&Line, &[u8]) -> T) -> T {
    let host = REMOTE.host(path);
    let waits = Cell::new(false);
    let line = Line {
        with: &|act| REMOTE.on(path, false, &Cell::new(true), &mut |client, _| act(client)),
        // The window cannot sign in, and must not hang. And nothing comes back
        // after the user has disconnected.
        patience: match REMOTE.is_window_thread() || !host.signed_in.load(Ordering::Relaxed) {
            true => Duration::ZERO,
            false => PATIENCE,
        },
        lost: &|lost| match (waits.replace(lost), lost) {
            (false, true) => drop(host.waiting.fetch_add(1, Ordering::Relaxed)),
            (true, false) => drop(host.waiting.fetch_sub(1, Ordering::Relaxed)),
            _ => {}
        },
    };
    act(&line, &servers::remote_path(path))
}

/// For what is asked in one go and quickly.
fn ask<T>(path: &Path, mut act: impl FnMut(&mut Client, &[u8]) -> io::Result<T>) -> io::Result<T> {
    REMOTE.on(path, false, &Cell::new(false), &mut act)
}

impl Devices for Servers {
    fn names(&self) -> Vec<String> {
        Sftp.names()
    }

    fn reach(&self, path: &Path) -> io::Result<()> {
        reach(path)
    }

    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        either!(dir, Sftp.enumerate(dir, sink), Shells.enumerate(dir, sink))
    }

    fn stat(&self, path: &Path) -> io::Result<Option<Entry>> {
        either!(path, Sftp.stat(path), Shells.stat(path))
    }

    fn read(&self, path: &Path, each: &mut Sink) -> io::Result<()> {
        either!(path, Sftp.read(path, each), Shells.read(path, each))
    }

    fn read_from(&self, path: &Path, from: u64, each: &mut Sink) -> io::Result<()> {
        either!(
            path,
            Sftp.read_from(path, from, each),
            Shells.read_from(path, from, each)
        )
    }

    fn write(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Contents,
    ) -> io::Result<()> {
        either!(
            path,
            Sftp.write(path, size, modified, from),
            Shells.write(path, size, modified, from)
        )
    }

    fn make_folder(&self, path: &Path) -> io::Result<()> {
        either!(path, Sftp.make_folder(path), Shells.make_folder(path))
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        either!(path, Sftp.remove(path), Shells.remove(path))
    }

    fn delete(&self, path: &Path, go_on: &mut GoOn) -> io::Result<Failed> {
        either!(path, Sftp.delete(path, go_on), Shells.delete(path, go_on))
    }

    fn permit(
        &self,
        path: &Path,
        modes: Modes,
        below: bool,
        go_on: &mut GoOn,
    ) -> io::Result<Failed> {
        either!(
            path,
            Sftp.permit(path, modes, below, go_on),
            Shells.permit(path, modes, below, go_on)
        )
    }

    fn write_private(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        either!(
            path,
            Sftp.write_private(path, size, from),
            Shells.write_private(path, size, from)
        )
    }

    fn rewrite(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        either!(
            path,
            Sftp.rewrite(path, size, from),
            Shells.rewrite(path, size, from)
        )
    }

    fn rename(&self, path: &Path, name: &OsStr) -> io::Result<()> {
        either!(path, Sftp.rename(path, name), Shells.rename(path, name))
    }

    fn move_to(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
        either!(
            source,
            Sftp.move_to(source, target, replace),
            Shells.move_to(source, target, replace)
        )
    }

    fn duplicate(
        &self,
        source: &Path,
        target: &Path,
        how: Duplicate,
        told: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        by_command(source, || Shells.duplicate(source, target, how, told))
    }

    fn take_after(&self, other: &Path, folder: &Path, owner: bool) -> io::Result<()> {
        by_command(other, || Shells.take_after(other, folder, owner))
    }

    fn is_same(&self, a: &Path, b: &Path, told: &mut dyn FnMut(u64) -> bool) -> io::Result<bool> {
        by_command(a, || Shells.is_same(a, b, told))
    }

    fn on_one_disk(&self, a: &Path, b: &Path) -> io::Result<bool> {
        by_command(a, || Shells.on_one_disk(a, b))
    }

    fn set_modified(&self, path: &Path, modified: SystemTime) -> io::Result<()> {
        either!(
            path,
            Sftp.set_modified(path, modified),
            Shells.set_modified(path, modified)
        )
    }

    fn flush(&self, path: &Path) -> io::Result<()> {
        either!(path, Sftp.flush(path), Shells.flush(path))
    }

    fn space(&self, root: &Path) -> Option<(u64, u64)> {
        match is_by_shell(root) {
            true => Shells.space(root),
            false => Sftp.space(root),
        }
    }
}

impl Devices for Sftp {
    fn names(&self) -> Vec<String> {
        all().into_iter().map(|server| server.name).collect()
    }

    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        let sent = Cell::new(false);
        REMOTE.on(dir, true, &sent, &mut |client, remote| {
            client.list(remote, &mut |item| {
                sent.set(true);
                sink(servers::entry(&item))
            })
        })
    }

    fn stat(&self, path: &Path) -> io::Result<Option<Entry>> {
        REMOTE.on(path, false, &Cell::new(false), &mut |client, remote| {
            let Some(attrs) = client.stat_link(remote)? else {
                return Ok(None);
            };
            let is_link = attrs.kind() == Kind::Link;
            let target: Option<Attrs> = if is_link { client.stat(remote)? } else { None };
            let name = remote.rsplit(|&b| b == b'/').next().unwrap_or_default();
            Ok(Some(servers::entry(&Item {
                name: name.to_vec(),
                attrs,
                owner: None,
                target,
            })))
        })
    }

    fn read(&self, path: &Path, each: &mut Sink) -> io::Result<()> {
        self.read_from(path, 0, each)
    }

    fn read_from(&self, path: &Path, from: u64, each: &mut Sink) -> io::Result<()> {
        carrying(path, |line, remote| line.download(remote, from, each))
    }

    fn write(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Contents,
    ) -> io::Result<()> {
        let host = REMOTE.host(path);
        let part = lock(&host.parts).remove(path);
        let resume = part
            .filter(|part| (part.size, part.modified) == (size, modified))
            .map(|part| part.sure);
        let written = carrying(path, |line, remote| {
            line.upload(remote, size, modified, from, resume, None)
        });
        written.map_err(|(error, sure)| {
            if let Some(sure) = sure.filter(|_| carry::is_lost(&error)) {
                let part = Part {
                    size,
                    modified,
                    sure,
                };
                lock(&host.parts).insert(path.to_path_buf(), part);
            }
            error
        })
    }

    fn make_folder(&self, path: &Path) -> io::Result<()> {
        ask(path, |client, remote| client.make_folder(remote))
    }

    /// Never removes a folder that has something in it.
    fn remove(&self, path: &Path) -> io::Result<()> {
        let removed = ask(path, |client, remote| {
            let there = client.stat_link(remote)?.ok_or(ErrorKind::NotFound)?;
            match there.kind() {
                Kind::Folder => client.remove_empty_folder(remote),
                _ => client.remove_file(remote),
            }
        });
        if removed.is_ok() {
            lock(&REMOTE.host(path).parts).remove(path);
        }
        removed
    }

    fn delete(&self, path: &Path, go_on: &mut GoOn) -> io::Result<Failed> {
        ask(path, |client, remote| client.delete(remote, go_on))
            .map(|failed| from_there(path, failed))
    }

    fn permit(
        &self,
        path: &Path,
        modes: Modes,
        below: bool,
        go_on: &mut GoOn,
    ) -> io::Result<Failed> {
        ask(path, |client, remote| {
            client.permit(remote, modes, below, go_on)
        })
        .map(|failed| from_there(path, failed))
    }

    fn write_private(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        carrying(path, |line, remote| {
            line.upload(remote, size, None, from, None, Some(0o600))
        })
        .map_err(|(error, _)| error)
    }

    fn rewrite(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        let mode = |client: &mut Client, remote: &[u8]| {
            Ok(client.stat(remote)?.and_then(|there| there.permissions()))
        };
        let before = ask(path, mode)?;
        carrying(path, |line, remote| line.rewrite(remote, size, from))?;
        // Linux takes "set user ID" away from what is written to. Whoever may
        // not set it again could not have set it before.
        let _ = ask(path, |client, remote| {
            if before.is_none() || mode(client, remote)? == before {
                return Ok(());
            }
            let change = Change {
                permissions: before,
                ..Change::default()
            };
            client.change(remote, &change)
        });
        Ok(())
    }

    fn rename(&self, path: &Path, name: &OsStr) -> io::Result<()> {
        self.move_to(path, &path.with_file_name(name), false)
    }

    fn move_to(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
        let to = servers::remote_path(target);
        ask(source, |client, from| {
            if !replace {
                let elsewhere = source.parent() != target.parent();
                return client.rename(from, &to, false).map_err(|error| {
                    // All that servers say when it is on another disk.
                    match elsewhere && error.kind() == ErrorKind::Other {
                        true => io::Error::other(
                            "The server cannot move it there, perhaps because that is another \
                             disk. Copy it, and delete it here.",
                        ),
                        false => error,
                    }
                });
            }
            let is_link = client
                .stat_link(&to)?
                .is_some_and(|there| there.kind() == Kind::Link);
            if !is_link {
                return client.replace(from, &to);
            }
            // The link stays, and what it leads to is replaced.
            let real = client.real_path(&to)?;
            client.replace(from, &real).map_err(|error| {
                let real = String::from_utf8_lossy(&real).into_owned();
                let text = format!("It is a link to {real}, which could not be replaced: {error}");
                io::Error::new(error.kind(), text)
            })
        })
    }

    fn set_modified(&self, path: &Path, modified: SystemTime) -> io::Result<()> {
        let change = Change {
            modified: Some(modified),
            ..Change::default()
        };
        ask(path, |client, remote| client.change(remote, &change))
    }

    fn flush(&self, path: &Path) -> io::Result<()> {
        ask(path, |client, remote| client.sync(remote))
    }

    fn space(&self, root: &Path) -> Option<(u64, u64)> {
        let space = REMOTE.on(root, false, &Cell::new(false), &mut |client, remote| {
            client.space(remote)
        });
        space.ok().flatten()
    }
}

/// The question of `ssh.exe` as the window shows it: names of key files
/// without their folders, which may be long.
pub fn short(question: &str) -> String {
    let question = question.trim();
    let quoted = question.split_once('\'').and_then(|(before, rest)| {
        let (path, after) = rest.rsplit_once('\'')?;
        let name = path.rsplit(['\\', '/']).next()?;
        (name.len() < path.len()).then(|| format!("{before}'{name}'{after}"))
    });
    quoted.unwrap_or_else(|| question.to_owned())
}

/// As after a new start of the program.
#[cfg(test)]
pub fn forget_all(servers: &[&str]) {
    let named = |name: &str| servers.iter().any(|s| s.eq_ignore_ascii_case(name));
    lock(&REMOTE.hosts).retain(|(name, _), _| !named(name));
    servers.iter().for_each(|name| shells::forget(name));
}

/// As if the user had typed it for sudo.
#[cfg(test)]
pub fn know_sudo(server: &str, password: &str) {
    let host = REMOTE.host_called(server.to_owned(), true);
    lock(&host.answers).insert(SUDO.to_owned(), password.to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_go_through_the_pipe_and_need_the_proof() {
        let pipe = REMOTE.pipe().unwrap();
        assert_eq!(REMOTE.pipe().unwrap(), pipe);
        let attempt = Arc::new(Attempt {
            host: Arc::default(),
            child: Mutex::new(None),
            given: Mutex::default(),
            cancelled: AtomicBool::new(false),
        });
        let question = "ann@web's password:";
        lock(&attempt.host.answers).insert(question.to_owned(), "pässwörd €".to_owned());
        let proof = secret();
        lock(&REMOTE.attempts).insert(proof.clone(), attempt.clone());
        let ask = |proof: &str| pass_on(&pipe, &format!("{proof}\0\0{question}"));
        assert_eq!(ask("guess"), None);
        assert_eq!(ask(&proof).as_deref(), Some("pässwörd €"));
        // Asked again it was wrong, and without a window nobody can say more.
        assert_eq!(ask(&proof), None);
        assert!(attempt.cancelled.load(Ordering::Relaxed));
        assert!(lock(&attempt.host.answers).is_empty());
        lock(&REMOTE.attempts).remove(&proof);
    }

    #[test]
    fn only_what_stays_right_is_remembered() {
        assert!(is_lasting("ann@web's password:"));
        assert!(is_lasting(r"Enter passphrase for key 'C:\k':"));
        assert!(!is_lasting("(ann@web) Verification code:"));
        assert!(!is_lasting("One-time password (OATH) for `ann':"));
    }

    #[test]
    fn words_for_ssh_are_options_or_after_the_end_of_them() {
        let server = Server {
            user: "ann".into(),
            port: "22".into(),
            ..Server::named("web")
        };
        assert_eq!(destination(&server), ["-l", "ann", "-p", "22", "--", "web"]);
        let command = in_folder(b"/it's");
        assert_eq!(command.as_deref(), Some(r"cd '/it'\''s'; exec $SHELL -l"));
        assert_eq!(in_folder(b"/C:/Users"), None);
    }

    #[test]
    fn what_comes_from_sudo_is_heard_at_once() {
        struct Pieces(Vec<&'static [u8]>);
        impl Read for Pieces {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let piece = self.0.remove(0);
                buffer[..piece.len()].copy_from_slice(piece);
                Ok(piece.len())
            }
        }
        let pieces = Pieces(vec![
            b"Welcome\nfn-1-pass",
            b"wordSorry, try again.\nfn-1-password",
            b"fn-1",
            b"-shell\nlater",
        ]);
        let (heard, said) = hear(pieces, "fn-1");
        assert_eq!(said.recv().unwrap(), "Welcome\nSorry, try again.\nlater");
        let heard: Vec<Heard> = heard.iter().collect();
        assert_eq!(heard, [Heard::Asks, Heard::Asks, Heard::Shell]);
        let why =
            |said: &str| explain_sudo("nas", ErrorKind::ConnectionAborted.into(), said).to_string();
        assert!(why("ann is not in the sudoers file.").contains("may not use sudo"));
        assert!(why("sudo: 3 incorrect password attempts").contains("wrong too often"));
        assert!(why(NO_SUDO).contains("no sudo"));
        assert!(why("something else").ends_with("nas:\nsomething else"));
    }

    #[test]
    fn failures_have_the_words_of_ssh() {
        let lost = || io::Error::from(ErrorKind::ConnectionAborted);
        let error = explain("web", lost(), "\r\nssh: Could not resolve hostname web\r\n");
        assert!(
            error.to_string().ends_with("resolve hostname web"),
            "{error}"
        );
        let said = "subsystem request failed on channel 0\r\nConnection closed\r\n";
        let error = explain("web", lost(), said).to_string();
        assert!(error.contains("SFTP") && error.contains(" port"), "{error}");
        let said = "Warning: Identity file D:/k not accessible: No such file or directory.\n\
                    ann@web: Permission denied (publickey).\n";
        let error = explain("web", lost(), said);
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("not there"), "{error}");
        let error = explain("web", ErrorKind::Interrupted.into(), "");
        assert_eq!(error.kind(), ErrorKind::Interrupted);
        let error = explain("web", lost(), "@ REMOTE HOST IDENTIFICATION HAS CHANGED! @");
        assert!(
            error.get_ref().is_some_and(|e| e.is::<Changed>()),
            "{error}"
        );
        assert!(!error.to_string().contains('\n'), "{error}");
    }

    #[test]
    fn long_key_names_are_shortened() {
        let asked = r"Enter passphrase for key 'C:\Users\ann\.ssh\id_ed25519': ";
        assert_eq!(short(asked), "Enter passphrase for key 'id_ed25519':");
        assert_eq!(short("ann@web's password: "), "ann@web's password:");
    }

    #[test]
    #[ignore = "needs a server, see scripts/live/ssh/run.ps1"]
    fn a_real_server_runs_commands() {
        let Ok(words) = std::env::var("FERRUM_SSH") else {
            return println!("FERRUM_SSH is not set");
        };
        let run = |folder: &str, line: &str, stop: bool| {
            let attempt = Arc::new(Attempt {
                host: Arc::default(),
                child: Mutex::new(None),
                given: Mutex::default(),
                cancelled: AtomicBool::new(false),
            });
            let mut words = words.split('|');
            let mut command = Command::new(words.next().unwrap());
            command.args(words).arg(words_in(folder.as_bytes(), line));
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            let (tell, said) = sync_channel(64);
            let running = Running {
                attempt: attempt.clone(),
                said,
            };
            let thread = thread::spawn(move || follow(command, None, &attempt, &tell));
            let mut text = Vec::new();
            while let Ok(Said::Text(piece)) = running.said.recv() {
                text.extend(piece);
                if stop {
                    break;
                }
            }
            drop(running);
            let code = thread.join().unwrap().unwrap();
            (String::from_utf8(text).unwrap(), code)
        };
        assert_eq!(run("/etc", "pwd", false), ("/etc\n".into(), Some(0)));
        let odd = "mkdir -p \"it's ä\" && cd \"it's ä\" && pwd";
        assert_eq!(run("/tmp", odd, false).0, "/tmp/it's ä\n");
        let odd = run("/tmp/it's ä", "pwd; echo \"$((1+1))\"; exit 3", false);
        assert_eq!(odd, ("/tmp/it's ä\n2\n".into(), Some(3)));
        let (text, code) = run("/gone", "echo ran; false; echo ran", false);
        assert!(!text.contains("ran") && code == Some(1), "{text}");
        // Much output, also of the other kind, and nothing to read.
        let (text, _) = run("/", "cat; seq 200000; echo oops >&2", false);
        assert!(text.len() > 1_000_000 && text.contains("oops"));
        let started = Instant::now();
        assert_eq!(run("/", "echo on; sleep 30", true).0, "on\n");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    #[ignore = "needs a server, see scripts/live/ssh/run.ps1"]
    fn a_real_server_without_sftp_can_start_it() {
        let Ok(words) = std::env::var("FERRUM_SFTP_OFF") else {
            return println!("FERRUM_SFTP_OFF is not set");
        };
        let start = |more: &[&str]| {
            let mut words = words.split('|');
            let (theirs, ours) = input_pipe().unwrap();
            let mut command = Command::new(words.next().unwrap());
            command
                .args(words)
                .args(more)
                .env(HANDLES, OVERLAPPED_INPUT);
            command
                .stdin(theirs)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = command.spawn().unwrap();
            drop(command);
            let said = listen(child.stderr.take().unwrap());
            let client = Client::new(ours, child.stdout.take().unwrap());
            (client, said, child)
        };
        let (client, said, mut child) = start(&["-s", "127.0.0.1", "sftp"]);
        assert!(client.is_err());
        let said = said.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(said.contains(NO_SFTP), "{said}");
        end(&mut child);
        let (client, _, mut child) = start(&["127.0.0.1", OWN_SFTP]);
        assert_eq!(client.unwrap().real_path(b".").unwrap(), b"/home/key");
        end(&mut child);
        // Where there is none, it ends.
        let none = OWN_SFTP.replace("sftp-server", "no-such-server");
        let (client, _, mut child) = start(&["127.0.0.1", &none]);
        assert!(client.is_err());
        end(&mut child);
    }

    /// `scripts/live/ssh/run.ps1` runs it; the words for ssh.exe come from there.
    #[test]
    #[ignore = "needs a server, see scripts/live/ssh/run.ps1"]
    fn a_real_server_takes_uploads_fast() {
        let Ok(command) = std::env::var("FERRUM_SFTP") else {
            return println!("FERRUM_SFTP is not set");
        };
        let mut words = command.split('|');
        let (theirs, ours) = input_pipe().unwrap();
        let mut command = Command::new(words.next().unwrap());
        command.args(words).env(HANDLES, OVERLAPPED_INPUT);
        command.stdin(theirs).stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        drop(command);
        let mut client = Client::new(ours, child.stdout.take().unwrap()).unwrap();
        let whole: Vec<u8> = (0..100_000_000u32).map(|i| (i / 7) as u8).collect();
        let started = Instant::now();
        let start = ferrum_core::remote::sftp::Start::Over;
        client
            .write(b"/srv/fast", start, None, &mut &whole[..])
            .unwrap();
        let speed = 100.0 / started.elapsed().as_secs_f64();
        let mut at = 0;
        client
            .read(b"/srv/fast", 0, &mut |piece| {
                assert!(piece == &whole[at..at + piece.len()]);
                at += piece.len();
                Ok(())
            })
            .unwrap();
        assert_eq!(at, whole.len());
        println!("upload: {speed:.0} MB/s");
        end(&mut child);
    }
}
