//! Buckets of S3 and services like it, over the same HTTP client as WebDAV.
//!
//! Signing in is left to the AWS CLI: it is asked for the keys of a profile,
//! which stay in memory until the program ends. Its files are never read here.

use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::io::{self, ErrorKind, Read};
use std::ops::ControlFlow;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use ferrum_core::Entry;
use ferrum_core::remote::dav::{Reply, Request};
use ferrum_core::remote::device::{self, Contents, Devices, Duplicate, Failed, GoOn, Sink};
use ferrum_core::remote::s3::{self, Client, Keys, Store};
use ferrum_core::remote::servers::{self, Protocol, Server};
use ferrum_core::remote::sftp::carry::is_lost;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::Error;

use crate::remote::dav::{self, Broken, Link};
use crate::remote::ssh::{self, Testing};

/// How long the AWS CLI may take. It may have to ask a server itself.
const CLI_TIME: Duration = Duration::from_secs(60);
/// The region of Amazon's oldest service, which knows where all buckets are.
/// Other services take any.
const USUAL_REGION: &str = "us-east-1";
/// How often a busy service is asked again.
const TRIES: u32 = 4;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the profile says besides its keys.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Setup {
    region: String,
    /// Of another service than Amazon's.
    endpoint: Option<String>,
}

struct Refusal {
    at: Instant,
    kind: ErrorKind,
    text: String,
}

/// What is known of one connection.
struct Host {
    server: Server,
    setup: Mutex<Option<Setup>>,
    keys: Mutex<Option<Keys>>,
    /// Held while the AWS CLI is asked, so that it is not asked twice.
    gate: Mutex<()>,
    refused: Mutex<Option<Refusal>>,
    links: Mutex<HashMap<(String, u16), Arc<Link>>>,
    /// Of buckets that are elsewhere than the profile says.
    regions: Mutex<HashMap<String, String>>,
    signed_in: AtomicBool,
    /// The user has stopped the test that this is for, or has disconnected.
    given_up: AtomicBool,
    /// Downloads that wait for the service to come back.
    waiting: AtomicUsize,
    /// Uploads that broke off. The file may be there all the same.
    parts: Mutex<HashSet<PathBuf>>,
}

#[derive(Default)]
struct All {
    own: Mutex<Vec<Server>>,
    hosts: Mutex<HashMap<String, Arc<Host>>>,
}

static S3: LazyLock<All> = LazyLock::new(All::default);

struct Stores;

pub fn register() {
    device::register(device::Kind::S3, Arc::new(Stores));
}

/// The connections from the settings; others than those to S3 are left out.
pub fn set_own(servers: &[Server]) {
    let own = servers.iter().filter(|s| s.protocol == Protocol::S3);
    let own: Vec<Server> = own.cloned().collect();
    lock(&S3.hosts).retain(|_, host| own.contains(&host.server));
    *lock(&S3.own) = own;
}

/// The addresses of those that the user has signed in to.
fn connected() -> Vec<PathBuf> {
    let hosts = lock(&S3.hosts);
    let hosts = hosts.values();
    hosts
        .filter(|host| host.signed_in.load(Ordering::Relaxed))
        .map(|host| host.server.root())
        .collect()
}

/// Forgets the keys.
fn disconnect(name: &str) {
    let gone = lock(&S3.hosts).remove(&name.to_lowercase());
    if let Some(host) = &gone {
        host.signed_in.store(false, Ordering::Relaxed);
        host.given_up.store(true, Ordering::Relaxed);
    }
    ssh::end_aside(gone);
}

fn new_host(server: Server) -> Arc<Host> {
    Arc::new(Host {
        server,
        setup: Mutex::default(),
        keys: Mutex::default(),
        gate: Mutex::default(),
        refused: Mutex::default(),
        links: Mutex::default(),
        regions: Mutex::default(),
        signed_in: AtomicBool::new(false),
        given_up: AtomicBool::new(false),
        waiting: AtomicUsize::new(0),
        parts: Mutex::default(),
    })
}

fn host(path: &Path) -> io::Result<Arc<Host>> {
    let name = device::name_of(path).unwrap_or_default();
    let mut hosts = lock(&S3.hosts);
    if let Some(host) = hosts.get(&name.to_lowercase()) {
        return Ok(host.clone());
    }
    let own = lock(&S3.own);
    let server = own.iter().find(|s| s.name.eq_ignore_ascii_case(&name));
    let Some(server) = server.cloned() else {
        let text =
            format!("There is no connection called {name}. Remote > New connection adds one.");
        return Err(io::Error::new(ErrorKind::NotFound, text));
    };
    let host = new_host(server);
    hosts.insert(name.to_lowercase(), host.clone());
    Ok(host)
}

/// Where the AWS CLI is.
fn program() -> Option<PathBuf> {
    const NAME: &str = "aws.exe";
    let path = env::var_os("PATH").unwrap_or_default();
    let on_path = env::split_paths(&path).map(|folder| folder.join(NAME));
    // Installed after this program was started.
    let usual = [
        ("ProgramFiles", r"Amazon\AWSCLIV2"),
        ("LOCALAPPDATA", r"Programs\Amazon\AWSCLIV2"),
    ];
    let usual = usual.iter().filter_map(|(base, below)| {
        let base = PathBuf::from(env::var_os(base)?);
        Some(base.join(below).join(NAME))
    });
    let mut all = on_path.chain(usual);
    all.find(|file| file.is_absolute() && file.is_file())
}

/// Runs the AWS CLI, which cannot ask anything here. Gives whether it went
/// well, its answer and its errors.
fn aws(words: &[&str], profile: &str, stop: &AtomicBool) -> io::Result<(bool, String, String)> {
    let Some(program) = program() else {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            "The AWS CLI is not installed. This program signs in to S3 with it, and \
             never saves your keys.\n\nGet it from aws.amazon.com/cli and set up a profile in a \
             terminal with one of these:\naws login\naws configure sso\naws configure",
        ));
    };
    let mut command = Command::new(program);
    command.args(words);
    if !profile.is_empty() {
        command.arg(format!("--profile={profile}"));
    }
    let mut child = command
        .env("AWS_PAGER", "")
        .env("AWS_CLI_AUTO_PROMPT", "off")
        .env("PYTHONUTF8", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()?;
    let gather = |pipe: Option<Box<dyn Read + Send>>| -> Receiver<String> {
        let (tell, told) = channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(pipe) = pipe {
                let _ = pipe.take(1 << 20).read_to_end(&mut bytes);
            }
            let _ = tell.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        told
    };
    let output = gather(child.stdout.take().map(|pipe| Box::new(pipe) as _));
    let errors = gather(child.stderr.take().map(|pipe| Box::new(pipe) as _));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let stopped = stop.load(Ordering::Relaxed);
        if stopped || started.elapsed() > CLI_TIME {
            let _ = child.kill();
            let _ = child.wait();
            return Err(match stopped {
                true => io::Error::new(ErrorKind::Interrupted, "Signing in was cancelled."),
                false => io::Error::new(
                    ErrorKind::TimedOut,
                    "The AWS CLI does not come to an end. Try the profile in a terminal.",
                ),
            });
        }
        thread::sleep(Duration::from_millis(15));
    };
    // What it started itself may still hold the pipes.
    let wait = Duration::from_secs(2);
    let output = output.recv_timeout(wait).unwrap_or_default();
    let errors = errors.recv_timeout(wait).unwrap_or_default();
    Ok((status.success(), output, errors))
}

/// The profiles that the AWS CLI knows, some moments later.
pub fn profiles() -> Receiver<io::Result<Vec<String>>> {
    let (tell, told) = channel();
    thread::spawn(move || {
        let asked = aws(&["configure", "list-profiles"], "", &AtomicBool::new(false));
        let _ = tell.send(asked.map(|(_, names, _)| {
            let names = names.lines().map(str::trim);
            let names = names.filter(|name| !name.is_empty());
            names.map(str::to_owned).collect()
        }));
    });
    told
}

/// What to do when the AWS CLI gives no keys.
fn explain(profile: &str, said: &str) -> String {
    let (called, option) = match profile {
        "" => ("The usual AWS profile".to_owned(), String::new()),
        name if name.contains(' ') => (
            format!("The AWS profile {name}"),
            format!(" --profile \"{name}\""),
        ),
        name => (
            format!("The AWS profile {name}"),
            format!(" --profile {name}"),
        ),
    };
    let small = said.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| small.contains(word));
    if small.contains("profile") && small.contains("could not be found") {
        format!(
            "The AWS CLI has no profile called {profile}. Choose another in the connection, or \
             make this one in a terminal with:\naws configure{option}"
        )
    } else if has(&["mfa"]) {
        format!(
            "{called} asks for a code of a second device, which works only in a terminal. Run \
             this there, then connect again:\naws sts get-caller-identity{option}"
        )
    } else if has(&["aws login"]) {
        format!(
            "{called} is not signed in, or not any more. Run this in a terminal, then connect \
             again:\naws login{option}"
        )
    } else if has(&["sso", "token has expired"]) {
        format!(
            "{called} is not signed in, or not any more. Run this in a terminal, then connect \
             again:\naws sso login{option}"
        )
    } else if has(&["no credentials", "unable to locate credentials"]) {
        format!(
            "{called} has no keys. Run one of these in a terminal, then connect again:\n\
             aws login{option}\naws configure{option}\naws configure sso{option}"
        )
    } else if has(&["invalid choice"]) {
        "This AWS CLI is too old. Version 2 is needed: aws.amazon.com/cli".to_owned()
    } else {
        let said = said.trim();
        let said = said.strip_prefix("aws: [ERROR]:").unwrap_or(said).trim();
        match said {
            "" => format!("{called} gives no keys, and the AWS CLI does not say why."),
            said => format!("{called} gives no keys. The AWS CLI says:\n{said}"),
        }
    }
}

/// The variables of the AWS CLI go before what is in its files.
fn variable(names: &[&str]) -> Option<String> {
    let mut values = names.iter().filter_map(|name| env::var(name).ok());
    values.find(|value| !value.trim().is_empty())
}

impl Host {
    fn name(&self) -> &str {
        &self.server.name
    }

    fn unreachable(&self, why: &str) -> String {
        format!("Cannot connect to {}:\n{why}", self.name())
    }

    /// Asks the AWS CLI for the keys, and at the first time also for the rest.
    fn ask_cli(&self) -> io::Result<(Setup, Keys)> {
        let profile = &self.server.user;
        let known = lock(&self.setup).clone();
        let get = |name: &str| {
            let (worked, value, _) = aws(&["configure", "get", name], profile, &self.given_up)?;
            let value = value.trim().to_owned();
            io::Result::Ok(Some(value).filter(|value| worked && !value.is_empty()))
        };
        let get = |name: &'static str| (known.is_none()).then(|| get(name)).transpose();
        let words = ["configure", "export-credentials", "--format=process"];
        // Each takes most of a second.
        let (asked, region, endpoint, services) = thread::scope(|scope| {
            let region = scope.spawn(|| get("region"));
            let endpoint = scope.spawn(|| get("endpoint_url"));
            let services = scope.spawn(|| get("services"));
            let asked = aws(&words, profile, &self.given_up);
            let ended = || io::Error::other("The AWS CLI could not be asked.");
            (
                asked,
                region.join().unwrap_or_else(|_| Err(ended())),
                endpoint.join().unwrap_or_else(|_| Err(ended())),
                services.join().unwrap_or_else(|_| Err(ended())),
            )
        });
        let (worked, answer, said) = asked?;
        let denied = |text: String| io::Error::new(ErrorKind::PermissionDenied, text);
        let keys = match worked {
            true => Keys::parse(&answer),
            false => return Err(denied(explain(profile, &said))),
        };
        let keys = keys.ok_or_else(|| denied(explain(profile, "")))?;
        if let Some(setup) = known {
            return Ok((setup, keys));
        }
        let endpoint = variable(&["AWS_ENDPOINT_URL_S3", "AWS_ENDPOINT_URL"])
            .or(endpoint?.flatten())
            .map(|endpoint| endpoint.trim().to_owned());
        if endpoint.is_none() && services?.flatten().is_some() {
            return Err(denied(
                "This AWS profile has the address of its service in a \"services\" section, which \
                 the AWS CLI does not tell. Write it into the profile itself, too:\nendpoint_url \
                 = https://..."
                    .to_owned(),
            ));
        }
        let region = variable(&["AWS_REGION", "AWS_DEFAULT_REGION"]).or(region?.flatten());
        let region = region.unwrap_or_else(|| USUAL_REGION.to_owned());
        let setup = Setup { region, endpoint };
        if s3::address(setup.endpoint.as_deref(), &setup.region, "").is_none() {
            let endpoint = setup.endpoint.unwrap_or_default();
            return Err(denied(format!(
                "The endpoint_url of this AWS profile is no address: {endpoint}\nIt begins with \
                 https:// or http://."
            )));
        }
        Ok((setup, keys))
    }

    /// The keys, new ones when they get old or are those that were `refused`.
    fn keys(
        &self,
        may_ask: bool,
        started: Instant,
        refused: Option<&Keys>,
    ) -> io::Result<(Setup, Keys)> {
        let known = || {
            let keys = lock(&self.keys).clone();
            let keys = keys.filter(|k| k.are_fresh(SystemTime::now()) && Some(k) != refused);
            lock(&self.setup).clone().zip(keys)
        };
        if let Some(known) = known() {
            return Ok(known);
        }
        if ssh::is_window_thread() {
            // It would stand still meanwhile.
            let text = format!("There is no connection to {} at the moment.", self.name());
            return Err(io::Error::new(ErrorKind::NotConnected, text));
        }
        let _gate = lock(&self.gate);
        if let Some(known) = known() {
            return Ok(known);
        }
        // What one was told goes for all who waited, and for a whole copy.
        if let Some(refusal) = &*lock(&self.refused)
            && (!may_ask || refusal.at >= started)
        {
            return Err(io::Error::new(refusal.kind, refusal.text.clone()));
        }
        match self.ask_cli() {
            Ok((setup, keys)) => {
                *lock(&self.refused) = None;
                *lock(&self.setup) = Some(setup.clone());
                *lock(&self.keys) = Some(keys.clone());
                Ok((setup, keys))
            }
            Err(error) => {
                let text = match error.kind() {
                    ErrorKind::Interrupted => error.to_string(),
                    _ => self.unreachable(&error.to_string()),
                };
                *lock(&self.refused) = Some(Refusal {
                    at: Instant::now(),
                    kind: error.kind(),
                    text: text.clone(),
                });
                Err(io::Error::new(error.kind(), text))
            }
        }
    }

    fn link(&self, host: &str, port: u16) -> windows::core::Result<Arc<Link>> {
        let mut links = lock(&self.links);
        let place = (host.to_owned(), port);
        if let Some(link) = links.get(&place) {
            return Ok(link.clone());
        }
        let link = Arc::new(Link::new(host, port)?);
        links.insert(place, link.clone());
        Ok(link)
    }

    fn fault(&self, error: &Error, host: &str) -> io::Error {
        let code = dav::code(error);
        let (kind, text) = match code {
            code if dav::is_untrusted(code) => (
                ErrorKind::PermissionDenied,
                format!(
                    "Windows does not trust the certificate of {host}. If it is your own service, \
                     install its certificate in Windows."
                ),
            ),
            12002 => (
                ErrorKind::NotConnected,
                format!("There is no answer from {host}. Check the network."),
            ),
            12005 | 12007 => (
                ErrorKind::NotConnected,
                format!(
                    "{host} is not found. Check the network, and the region and the endpoint_url \
                     of the AWS profile."
                ),
            ),
            12029 => (
                ErrorKind::NotConnected,
                format!(
                    "Nothing answers at {host}. Check the network, and the endpoint_url of the \
                     AWS profile."
                ),
            ),
            12030 => (
                ErrorKind::ConnectionAborted,
                "The connection was lost.".to_owned(),
            ),
            12152 => (
                ErrorKind::NotConnected,
                format!(
                    "What answers at {host} does not speak this protocol. Check whether the \
                     endpoint_url of the AWS profile begins with https:// or http://."
                ),
            ),
            _ => match error.message() {
                text if text.trim().is_empty() => {
                    (ErrorKind::Other, format!("Network error {code}."))
                }
                text => (ErrorKind::Other, text),
            },
        };
        io::Error::new(kind, self.unreachable(&text))
    }

    fn send(
        &self,
        bucket: &str,
        request: &mut Request,
        may_ask: bool,
        each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
    ) -> io::Result<Reply> {
        if !may_ask && !self.signed_in.load(Ordering::Relaxed) {
            let text = format!("There is no connection to {}.", self.name());
            return Err(io::Error::new(ErrorKind::NotConnected, text));
        }
        let started = Instant::now();
        let (mut refused, mut moved, mut busy) = (None, false, 0);
        loop {
            let (setup, keys) = self.keys(may_ask, started, refused.as_ref())?;
            let region = lock(&self.regions).get(bucket).cloned();
            let region = region.unwrap_or_else(|| setup.region.clone());
            let endpoint = setup.endpoint.as_deref();
            let place = s3::address(endpoint, &region, bucket).ok_or(ErrorKind::InvalidInput)?;
            let link = self.link(&place.host, place.port);
            let link = link.map_err(|error| self.fault(&error, &place.host))?;

            let own = (request.target.clone(), request.headers.len());
            request.target = format!("{}{}", place.path, request.target);
            let now = SystemTime::now();
            let proof = s3::signature(request, &place.name(), &region, &keys, now);
            request.headers.extend(proof);
            let sent = dav::exchange(&link, place.secure, request, None, None, true, each);
            request.target = own.0;
            request.headers.truncate(own.1);

            let reply = sent.map_err(|broken| match broken {
                Broken::Ours(error) => error,
                Broken::Network(error) => self.fault(&error, &place.host),
                Broken::Certificate => ErrorKind::PermissionDenied.into(),
            })?;
            if (200..300).contains(&reply.status) {
                self.signed_in.store(true, Ordering::Relaxed);
                return Ok(reply);
            }
            let code = s3::told(&reply.text, "Code").unwrap_or_default();
            let there = reply.header("x-amz-bucket-region").map(str::to_owned);
            let there = there.or_else(|| match &code[..] {
                "AuthorizationHeaderMalformed" => s3::told(&reply.text, "Region"),
                _ => None,
            });
            if let Some(there) = there.filter(|there| !moved && *there != region) {
                moved = true;
                lock(&self.regions).insert(bucket.to_owned(), there);
                continue;
            }
            let is_old = matches!(
                &code[..],
                "ExpiredToken" | "InvalidToken" | "TokenRefreshRequired" | "InvalidAccessKeyId"
            );
            if is_old && refused.is_none() && !ssh::is_window_thread() {
                // The profile may have other keys by now.
                refused = Some(keys);
                continue;
            }
            let is_busy = code == "SlowDown" || reply.status == 503;
            if is_busy && busy < TRIES && !ssh::is_window_thread() {
                busy += 1;
                thread::sleep(Duration::from_millis(250 << busy));
                continue;
            }
            return Ok(reply);
        }
    }

    fn start(&self) -> PathBuf {
        self.server.start().unwrap_or_else(|| self.server.root())
    }

    /// Looks whether the first folder is there.
    fn sign_in(&self) -> io::Result<PathBuf> {
        let start = self.start();
        let remote = servers::remote_path(&start);
        let why = match Client(&Asked(self, true)).list(&remote, &mut |_| false) {
            Ok(()) => return Ok(start),
            Err(error) if error.to_string().starts_with("Cannot connect") => return Err(error),
            Err(error) if error.kind() == ErrorKind::Interrupted => return Err(error),
            // One without words is about the folder, not the bucket.
            Err(error) if error.kind() == ErrorKind::NotFound && error.get_ref().is_none() => {
                "The first folder is not in the bucket.".to_owned()
            }
            Err(error) => error.to_string(),
        };
        Err(io::Error::other(self.unreachable(&why)))
    }
}

/// A connection for the core, and whether the AWS CLI may be asked again after
/// it had no keys.
struct Asked<'a>(&'a Host, bool);

impl Store for Asked<'_> {
    fn send(
        &self,
        bucket: &str,
        request: &mut Request,
        each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
    ) -> io::Result<Reply> {
        self.0.send(bucket, request, self.1, each)
    }
}

/// Signs in, and gives the folder to start in.
pub fn connect(server: &Server) -> io::Result<PathBuf> {
    host(&server.root())?.sign_in()
}

/// See [`ssh::test`].
pub fn test(server: Server) -> io::Result<Testing> {
    let host = new_host(server);
    let (tell, said) = channel();
    let tested = host.clone();
    thread::Builder::new()
        .name("s3-test".to_owned())
        .spawn(move || {
            let result = tested.sign_in().map(|start| {
                let folder = servers::remote_path(&start);
                let opens = match &folder[..] {
                    b"/" => "It shows all buckets.".to_owned(),
                    folder => format!("It opens {}", String::from_utf8_lossy(&folder[1..])),
                };
                format!("The connection to {} works.\n{opens}", tested.name())
            });
            let _ = tell.send(result);
        })?;
    let stop = move || host.given_up.store(true, Ordering::Relaxed);
    Ok(Testing::new(said, stop))
}

/// Asks for something without signing in anew.
fn with<T>(path: &Path, act: impl FnOnce(&Client, &[u8]) -> io::Result<T>) -> io::Result<T> {
    let host = host(path)?;
    act(&Client(&Asked(&host, false)), &servers::remote_path(path))
}

fn put(path: &Path, size: u64, new: bool, from: &mut dyn Contents) -> io::Result<()> {
    let host = host(path)?;
    let again = lock(&host.parts).remove(path);
    let client = Asked(&host, false);
    let remote = servers::remote_path(path);
    let written = Client(&client).write(&remote, size, new && !again, from);
    if written.as_ref().is_err_and(is_lost) {
        lock(&host.parts).insert(path.to_path_buf());
    }
    written
}

impl Devices for Stores {
    fn names(&self) -> Vec<String> {
        let own = lock(&S3.own);
        own.iter().map(|server| server.name.clone()).collect()
    }

    fn reach(&self, path: &Path) -> io::Result<()> {
        host(path)?.sign_in().map(drop)
    }

    fn connected(&self) -> Vec<PathBuf> {
        connected()
    }

    fn leave(&self, place: &Path) {
        disconnect(&device::name_of(place).unwrap_or_default());
    }

    fn is_waiting(&self, path: &Path) -> bool {
        let name = device::name_of(path).unwrap_or_default().to_lowercase();
        let hosts = lock(&S3.hosts);
        hosts
            .get(&name)
            .is_some_and(|host| host.waiting.load(Ordering::Relaxed) > 0)
    }

    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        let host = host(dir)?;
        let client = Asked(&host, true);
        let folder = servers::remote_path(dir);
        Client(&client).list(&folder, &mut |entry| sink(entry).is_continue())
    }

    fn stat(&self, path: &Path) -> io::Result<Option<Entry>> {
        with(path, |client, remote| client.stat(remote))
    }

    fn read(&self, path: &Path, each: &mut Sink) -> io::Result<()> {
        self.read_from(path, 0, each)
    }

    fn read_from(&self, path: &Path, from: u64, each: &mut Sink) -> io::Result<()> {
        let host = host(path)?;
        let mut tag = None;
        let mut read = |from: u64, each: &mut Sink| {
            with(path, |client, remote| {
                client.read(remote, from, &mut tag, each)
            })
        };
        dav::patiently(&host.waiting, &host.signed_in, from, each, &mut read)
    }

    fn write(
        &self,
        path: &Path,
        size: u64,
        _: Option<SystemTime>,
        from: &mut dyn Contents,
    ) -> io::Result<()> {
        put(path, size, true, from)
    }

    fn make_folder(&self, path: &Path) -> io::Result<()> {
        with(path, |client, remote| client.make_folder(remote))
    }

    /// Never removes a folder that has something in it.
    fn remove(&self, path: &Path) -> io::Result<()> {
        let removed = with(path, |client, remote| client.remove(remote));
        if removed.is_ok() {
            lock(&host(path)?.parts).remove(path);
        }
        removed
    }

    fn delete(&self, path: &Path, go_on: &mut GoOn) -> io::Result<Failed> {
        let here = |remote: &[u8]| servers::path_at(device::root_of(path), remote);
        let failed = with(path, |client, remote| client.delete(remote, go_on))?;
        let failed = failed.into_iter();
        Ok(failed.map(|(path, error)| (here(&path), error)).collect())
    }

    /// Who may read a file there is a matter of the bucket.
    fn write_private(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        put(path, size, true, from)
    }

    fn rewrite(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        put(path, size, false, from)
    }

    fn rename(&self, path: &Path, name: &OsStr) -> io::Result<()> {
        self.move_to(path, &path.with_file_name(name), false)
    }

    fn move_to(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
        let to = servers::remote_path(target);
        with(source, |client, from| client.rename(from, &to, replace))
    }

    fn duplicate(
        &self,
        source: &Path,
        target: &Path,
        how: Duplicate,
        told: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let to = servers::remote_path(target);
        with(source, |client, from| {
            client.copy(from, &to, how.size, told)
        })
    }

    /// Renaming copies everything there, too. As a copy it tells how far it is,
    /// and can be stopped.
    fn on_one_disk(&self, _: &Path, _: &Path) -> io::Result<bool> {
        Ok(false)
    }

    fn space(&self, _: &Path) -> Option<(u64, u64)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::dav::tests::{copies_there, files_go_there_and_back};
    use std::io::Cursor;

    fn connection(name: &str, profile: &str) -> Server {
        Server {
            protocol: Protocol::S3,
            name: name.to_owned(),
            host: "photos".to_owned(),
            user: profile.to_owned(),
            folder: "my files".to_owned(),
            ..Server::default()
        }
    }

    #[test]
    fn what_the_cli_says_is_put_into_plain_words() {
        let of = |said: &str| explain("work", said);
        let sso = "aws: [ERROR]: Error loading SSO Token: Token for corp does not exist";
        assert!(of(sso).ends_with("aws sso login --profile work"));
        let none = "Unable to retrieve credentials: The config profile (work) could not be found";
        assert!(of(none).contains("no profile called work"));
        assert!(of("Enter MFA code for arn:aws:iam::1:mfa/me:").contains("second device"));
        let empty = "An error occurred (Configuration): Unable to retrieve credentials: no \
                     credentials found";
        assert!(of(empty).contains("aws configure --profile work\n"));
        assert!(of("aws: [ERROR]: Something else").ends_with("says:\nSomething else"));
        assert!(explain("", "").starts_with("The usual AWS profile gives no keys"));
        assert!(explain("my work", sso).ends_with("--profile \"my work\""));
    }

    /// Against the server of `scripts/live/s3/run.ps1`, with the real AWS CLI.
    #[test]
    #[ignore = "needs a server and the AWS CLI, see scripts/live/s3/run.ps1"]
    fn buckets_there() {
        register();
        let ours = connection("ours", "test");
        let again = connection("again", "expiring");
        let others = [
            ("missing", "nobody", "no profile called nobody"),
            ("bare", "bare", "has no keys"),
            ("sso", "sso", "aws sso login --profile sso"),
            ("wrong", "wrong", "does not accept the access key"),
            ("reader", "reader", "does not allow"),
            ("nested", "nested", "endpoint_url"),
            ("gone", "gone", "Nothing answers at"),
        ];
        let mut own = vec![ours.clone(), again.clone()];
        own.extend(others.map(|(name, profile, _)| connection(name, profile)));
        let mut lost = connection("lost", "test");
        lost.host = "nowhere".to_owned();
        own.push(lost.clone());
        let mut all = connection("all", "test");
        (all.host, all.folder) = Default::default();
        own.push(all.clone());
        set_own(&own);

        let names = profiles().recv().unwrap().unwrap();
        assert!(names.contains(&"test".to_owned()), "{names:?}");
        thread::scope(|scope| {
            for (name, profile, words) in &others[..] {
                scope.spawn(move || {
                    let server = connection(name, profile);
                    let said = match *name {
                        // It may look, but not write.
                        "reader" => {
                            let start = server.root().join("photos");
                            host(&start)
                                .unwrap()
                                .keys(true, Instant::now(), None)
                                .unwrap();
                            let host = host(&start).unwrap();
                            host.signed_in.store(true, Ordering::Relaxed);
                            device::make_folder(&start.join("x")).unwrap_err()
                        }
                        _ => connect(&server).unwrap_err(),
                    };
                    let said = said.to_string();
                    assert!(said.contains(words), "{name}: {said}");
                });
            }
        });
        let said = connect(&lost).unwrap_err().to_string();
        assert!(said.contains("no bucket called nowhere"), "{said}");
        let said = connect(&ours).unwrap_err().to_string();
        assert!(said.contains("first folder is not in"), "{said}");

        // The first folder.
        let start = ours.start().unwrap();
        device::make_folder(&start).unwrap();
        assert_eq!(connect(&ours).unwrap(), start);
        assert_eq!(connect(&again).unwrap(), again.start().unwrap());
        assert_eq!(connect(&all).unwrap(), all.root());
        let mut buckets = Vec::new();
        let listed = device::enumerate(&all.root(), &mut |entry| {
            buckets.push(entry.name().to_owned());
            ControlFlow::Continue(())
        });
        listed.unwrap();
        assert_eq!(buckets, ["other", "photos"]);

        files_go_there_and_back(&start);
        copies_there(&start, &again.start().unwrap());
        crate::window::sync_window::tests::with_a_real_server("s3", &start);

        // In several parts, and to another bucket.
        let big: Vec<u8> = (0..70u32 << 20).map(|i| (i % 251) as u8).collect();
        let (file, copy) = (start.join("big.bin"), all.root().join(r"other\big.bin"));
        let size = big.len() as u64;
        device::write(&file, size, None, &mut Cursor::new(big.clone())).unwrap();
        let taken = device::write(&file, size, None, &mut Cursor::new(big.clone()));
        assert_eq!(taken.unwrap_err().kind(), ErrorKind::AlreadyExists);
        device::rename(&file, &start.parent().unwrap().join("b"), false).unwrap();
        assert!(device::stat(&file).unwrap().is_none());
        let how = Duplicate {
            size,
            modified: None,
            owner: false,
        };
        let there = all.root().join(r"photos\b");
        device::duplicate(&there, &copy, how, &mut |_| true).unwrap();
        let read = device::read_whole(&copy, size * 2, &|| true).unwrap();
        assert!(read == big);
        device::remove(&copy).unwrap();
        device::remove(&there).unwrap();

        // More than one page.
        thread::scope(|scope| {
            for part in 0..12 {
                let start = &start;
                scope.spawn(move || {
                    for i in 0..90 {
                        let path = start.join(format!(r"many\{part}-{i}"));
                        device::write(&path, 0, None, &mut io::empty()).unwrap();
                    }
                });
            }
        });
        let mut count = 0;
        let listed = device::enumerate(&start.join("many"), &mut |_| {
            count += 1;
            ControlFlow::Continue(())
        });
        listed.unwrap();
        assert_eq!(count, 1080);
        device::rename(&start.join("many"), &start.join("more"), false).unwrap();
        assert!(
            device::delete(&start.join("more"), &mut |_| true)
                .unwrap()
                .is_empty()
        );
        assert!(device::stat(&start.join("more")).unwrap().is_none());
    }
}
