//! Servers with WebDAV, reached with the HTTP client of Windows.
//!
//! Passwords are asked for in our window and kept until the program ends. A
//! certificate that Windows does not trust is shown with its fingerprint; once
//! the user trusts it, only the same one will do. That is checked before the
//! request goes out, as the password is in it.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, c_void};
use std::io::{self, ErrorKind, SeekFrom};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use ferrum_core::Entry;
use ferrum_core::remote::dav::{self, Body, Client, Http, Reply, Request};
use ferrum_core::remote::device::{self, Contents, Devices, Duplicate, Failed, GoOn, Sink};
use ferrum_core::remote::servers::{self, Protocol, Server};
use ferrum_core::remote::sftp::carry::is_lost;
use windows::Win32::Networking::WinHttp::{
    SECURITY_FLAG_IGNORE_CERT_CN_INVALID, SECURITY_FLAG_IGNORE_CERT_DATE_INVALID,
    SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE, SECURITY_FLAG_IGNORE_UNKNOWN_CA,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_CALLBACK_STATUS_SENDING_REQUEST, WINHTTP_DISABLE_AUTHENTICATION,
    WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_SECURITY_FLAGS,
    WINHTTP_OPTION_SERVER_CERT_CONTEXT, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_RAW_HEADERS_CRLF,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetStatusCallback,
    WinHttpSetTimeouts, WinHttpWriteData,
};
use windows::Win32::Security::Cryptography::{
    CERT_CONTEXT, CERT_SHA256_HASH_PROP_ID, CertFreeCertificateContext,
    CertGetCertificateContextProperty,
};
use windows::core::{Error, HSTRING, PCWSTR, w};

use crate::remote::ssh::{self, Kinds, Testing};

/// How long a download waits for a server that is gone.
const PATIENCE: Duration = Duration::from_secs(60);
const PIECE: usize = 256 * 1024;
const LONGEST_REFUSAL: usize = 64 * 1024;
/// How long a server may think, in milliseconds. After an upload it may have
/// to look at all of it.
const THINKING: i32 = 60_000;
const STORING: i32 = 600_000;
/// The callback is called when a request is about to be sent.
const BEFORE_SENDING: u32 = 0x0000_0030;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

struct Handle(*mut c_void);

// SAFETY: WinHTTP lets every thread use its handles.
unsafe impl Send for Handle {}
// SAFETY: the same.
unsafe impl Sync for Handle {}

impl Handle {
    fn new(raw: *mut c_void) -> windows::core::Result<Self> {
        match raw.is_null() {
            true => Err(Error::from_thread()),
            false => Ok(Self(raw)),
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: closes a handle that is owned here.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Dropped in this order.
pub struct Link {
    server: Handle,
    _session: Handle,
}

impl Link {
    /// Nothing is sent yet.
    pub fn new(host: &str, port: u16) -> windows::core::Result<Self> {
        let none = PCWSTR::null();
        let address = HSTRING::from(host);
        // SAFETY: the strings outlive the calls, and the session outlives what
        // is made from it.
        unsafe {
            let agent = w!("FerrumNavigator");
            let proxy = WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY;
            let session = Handle::new(WinHttpOpen(agent, proxy, none, none, 0))?;
            WinHttpSetTimeouts(session.0, 10_000, 10_000, 60_000, THINKING)?;
            let server = Handle::new(WinHttpConnect(session.0, &address, port, 0))?;
            Ok(Self {
                server,
                _session: session,
            })
        }
    }
}

struct Refusal {
    at: Instant,
    kind: ErrorKind,
    text: String,
}

/// What is known of one server.
struct Host {
    server: Server,
    link: Mutex<Option<Arc<Link>>>,
    password: Mutex<Option<String>>,
    /// Held while something is asked, so that it is not asked twice.
    gate: Mutex<()>,
    refused: Mutex<Option<Refusal>>,
    signed_in: AtomicBool,
    /// The user has stopped the test that this is for.
    given_up: AtomicBool,
    /// Downloads that wait for the server to come back.
    waiting: AtomicUsize,
    /// Uploads that broke off: a part of the file may be there.
    parts: Mutex<HashSet<PathBuf>>,
}

#[derive(Default)]
struct Web {
    own: Mutex<Vec<Server>>,
    hosts: Mutex<HashMap<String, Arc<Host>>>,
    /// Fingerprints that the user trusts, by address and port.
    trusted: Mutex<HashMap<String, String>>,
    /// The password of the last test that went well.
    tested: Mutex<Option<(Server, Option<String>)>>,
}

static WEB: LazyLock<Web> = LazyLock::new(Web::default);

struct Webs;

pub fn register() {
    device::register(device::Kind::WebDav, Arc::new(Webs));
}

/// The servers from the settings; those with SSH are left out.
pub fn set_own(servers: &[Server]) {
    let web = servers.iter().filter(|server| server.protocol.is_web());
    let own: Vec<Server> = web.cloned().collect();
    lock(&WEB.hosts).retain(|_, host| own.contains(&host.server));
    *lock(&WEB.own) = own;
}

/// The addresses of those that the user has signed in to.
fn connected() -> Vec<PathBuf> {
    let hosts = lock(&WEB.hosts);
    let hosts = hosts.values();
    hosts
        .filter(|host| host.signed_in.load(Ordering::Relaxed))
        .map(|host| host.server.root())
        .collect()
}

/// Ends the connections, and forgets the password.
fn disconnect(server: &str) {
    let gone = lock(&WEB.hosts).remove(&server.to_lowercase());
    if let Some(host) = &gone {
        host.signed_in.store(false, Ordering::Relaxed);
        host.given_up.store(true, Ordering::Relaxed);
    }
    lock(&WEB.tested).take_if(|(tested, _)| tested.name.eq_ignore_ascii_case(server));
    crate::remote::ssh::end_aside(gone);
}

/// The certificates that the user trusts.
pub fn set_trusted(certificates: &[(String, String)]) {
    *lock(&WEB.trusted) = certificates.iter().cloned().collect();
}

fn new_host(server: Server) -> Arc<Host> {
    let tested = lock(&WEB.tested);
    let known = tested.as_ref().filter(|(tested, _)| *tested == server);
    Arc::new(Host {
        password: Mutex::new(known.and_then(|(_, password)| password.clone())),
        server,
        link: Mutex::default(),
        gate: Mutex::default(),
        refused: Mutex::default(),
        signed_in: AtomicBool::new(false),
        given_up: AtomicBool::new(false),
        waiting: AtomicUsize::new(0),
        parts: Mutex::default(),
    })
}

fn host(path: &Path) -> io::Result<Arc<Host>> {
    let name = device::name_of(path).unwrap_or_default();
    let mut hosts = lock(&WEB.hosts);
    if let Some(host) = hosts.get(&name.to_lowercase()) {
        return Ok(host.clone());
    }
    let own = lock(&WEB.own);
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

/// What the callback of a request has to know, and what it saw.
pub struct Check {
    /// The only certificate that will do.
    expected: Option<String>,
    seen: Option<String>,
    /// The request was closed before anything was sent.
    stopped: bool,
}

extern "system" fn before_sending(
    request: *mut c_void,
    context: usize,
    status: u32,
    _: *mut c_void,
    _: u32,
) {
    if status != WINHTTP_CALLBACK_STATUS_SENDING_REQUEST || context == 0 {
        return;
    }
    // SAFETY: the context is the `Check` of `Host::once`, which lives longer
    // than the request and is used by nobody else during the call that this
    // is called from.
    let check = unsafe { &mut *(context as *mut Check) };
    if check.stopped {
        return;
    }
    check.seen = fingerprint(request);
    if check.seen.is_none() || check.seen != check.expected {
        check.stopped = true;
        // SAFETY: the request is open; `once` does not close it again.
        let _ = unsafe { WinHttpCloseHandle(request) };
    }
}

/// The SHA-256 fingerprint of the certificate that a server has shown.
fn fingerprint(request: *mut c_void) -> Option<String> {
    let mut certificate: *const CERT_CONTEXT = std::ptr::null();
    let mut size = size_of_val(&certificate) as u32;
    let mut hash = [0u8; 32];
    let mut length = hash.len() as u32;
    // SAFETY: the buffers have the sizes that are given, and the certificate
    // is freed once.
    unsafe {
        let to = (&raw mut certificate).cast();
        WinHttpQueryOption(
            request,
            WINHTTP_OPTION_SERVER_CERT_CONTEXT,
            Some(to),
            &mut size,
        )
        .ok()?;
        if certificate.is_null() {
            return None;
        }
        let to = hash.as_mut_ptr().cast();
        let known = CertGetCertificateContextProperty(
            certificate,
            CERT_SHA256_HASH_PROP_ID,
            Some(to),
            &mut length,
        );
        let _ = CertFreeCertificateContext(Some(certificate));
        known.ok()?;
    }
    (length == 32).then(|| hash.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// What can be wrong with a request.
pub enum Broken {
    /// The certificate is not the known one.
    Certificate,
    /// See [`code`].
    Network(Error),
    /// A failure of who reads or writes here.
    Ours(io::Error),
}

impl From<io::Error> for Broken {
    fn from(error: io::Error) -> Self {
        Self::Ours(error)
    }
}

impl From<Error> for Broken {
    fn from(error: Error) -> Self {
        Self::Network(error)
    }
}

/// The codes of WinHTTP, see winhttp.h.
pub fn code(error: &Error) -> i32 {
    error.code().0 & 0xFFFF
}

/// Whether Windows does not trust the certificate.
pub fn is_untrusted(code: i32) -> bool {
    matches!(
        code,
        12037 | 12038 | 12044 | 12045 | 12057 | 12169 | 12170 | 12175 | 12179
    )
}

enum Fault {
    /// Windows does not trust the certificate, or it is not the known one.
    Certificate,
    Other(io::Error),
}

impl From<io::Error> for Fault {
    fn from(error: io::Error) -> Self {
        Self::Other(error)
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

impl Host {
    fn name(&self) -> &str {
        &self.server.name
    }

    fn link(&self) -> windows::core::Result<Arc<Link>> {
        let mut link = lock(&self.link);
        if let Some(link) = &*link {
            return Ok(link.clone());
        }
        let made = Link::new(&self.server.host, self.server.port())?;
        Ok(link.insert(Arc::new(made)).clone())
    }

    fn fault(&self, error: &Error) -> Fault {
        let code = code(error);
        let (kind, text) = match code {
            code if is_untrusted(code) => return Fault::Certificate,
            12002 => (
                ErrorKind::NotConnected,
                "There is no answer. Check the address and the port, and whether the server is on.",
            ),
            12005 | 12007 => (
                ErrorKind::NotConnected,
                "No server with this address is found. Check the address, and the network or VPN.",
            ),
            12029 => (
                ErrorKind::NotConnected,
                "Nothing answers at this address and port. Check both, and whether WebDAV is \
                 switched on there.",
            ),
            12030 if self.signed_in.load(Ordering::Relaxed) => {
                (ErrorKind::ConnectionAborted, "The connection was lost.")
            }
            12030 => (
                ErrorKind::ConnectionAborted,
                "The server ended the connection at once. Check the port, and whether it is \
                 HTTPS or HTTP.",
            ),
            12152 => (
                ErrorKind::NotConnected,
                "What answers at this port does not speak this protocol. Check the port, and \
                 whether it is HTTPS or HTTP.",
            ),
            _ => {
                let text = match error.message() {
                    text if text.trim().is_empty() => format!("Network error {code}."),
                    text => text,
                };
                return io::Error::other(self.unreachable(&text)).into();
            }
        };
        io::Error::new(kind, self.unreachable(text)).into()
    }

    fn unreachable(&self, why: &str) -> String {
        format!("Cannot connect to {}:\n{why}", self.name())
    }

    /// Makes a request once. With `check` only one certificate will do.
    fn once(
        &self,
        request: &mut Request,
        password: Option<&str>,
        check: Option<&mut Check>,
        each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
    ) -> Result<Reply, Fault> {
        let link = self.link().map_err(|e| self.fault(&e))?;
        let secure = self.server.protocol != Protocol::WebdavPlain;
        let proof = password.map(|password| dav::basic(&self.server.user, password));
        let done = exchange(&link, secure, request, proof, check, false, each);
        done.map_err(|broken| match broken {
            Broken::Certificate => Fault::Certificate,
            Broken::Network(error) => self.fault(&error),
            Broken::Ours(error) => Fault::Other(error),
        })
    }

    /// Asks the user, unless someone else just did or it makes no sense.
    /// `done` tells whether the answer is there already.
    fn ask(
        &self,
        may_ask: bool,
        started: Instant,
        done: &dyn Fn() -> bool,
        ask: &dyn Fn() -> bool,
        otherwise: &str,
    ) -> io::Result<()> {
        if ssh::is_window_thread() {
            // The answer would wait for this.
            let text = format!("There is no connection to {} at the moment.", self.name());
            return Err(io::Error::new(ErrorKind::NotConnected, text));
        }
        let _gate = lock(&self.gate);
        if done() {
            return Ok(());
        }
        // One "Cancel" is meant for all who waited, and for a whole copy.
        if let Some(refusal) = &*lock(&self.refused)
            && (!may_ask || refusal.at >= started)
        {
            return Err(io::Error::new(refusal.kind, refusal.text.clone()));
        }
        if self.given_up.load(Ordering::Relaxed) || !ask() {
            let (kind, text) = match otherwise {
                "" => (
                    ErrorKind::Interrupted,
                    format!("Signing in to {} was cancelled.", self.name()),
                ),
                text => (ErrorKind::PermissionDenied, text.to_owned()),
            };
            *lock(&self.refused) = Some(Refusal {
                at: Instant::now(),
                kind,
                text: text.clone(),
            });
            return Err(io::Error::new(kind, text));
        }
        *lock(&self.refused) = None;
        Ok(())
    }

    fn ask_password(
        &self,
        used: Option<&String>,
        may_ask: bool,
        started: Instant,
    ) -> io::Result<()> {
        let server = &self.server;
        if server.user.is_empty() {
            let text = self.unreachable("The server asks for a user. Type one in the connection.");
            return Err(io::Error::new(ErrorKind::PermissionDenied, text));
        }
        let plain = match server.protocol {
            Protocol::WebdavPlain => ", sent without encryption",
            _ => "",
        };
        let text = format!("Password for {}{plain}:", server.user);
        let wrong = used.is_some();
        let done = || lock(&self.password).as_ref() != used;
        let ask = || {
            let answer = ssh::ask_user(&server.name, &text, Kinds::Secret { wrong });
            let given = answer.is_some();
            if given {
                *lock(&self.password) = answer;
            }
            given
        };
        self.ask(may_ask, started, &done, &ask, "")
    }

    fn ask_certificate(
        &self,
        known: Option<&String>,
        may_ask: bool,
        started: Instant,
    ) -> io::Result<()> {
        let place = self.server.place();
        let mut check = Check {
            expected: None,
            seen: None,
            stopped: false,
        };
        let mut request = Request {
            method: "OPTIONS",
            target: "/".to_owned(),
            headers: Vec::new(),
            body: Body::None,
        };
        let shown = self.once(&mut request, None, Some(&mut check), &mut |_, _| Ok(()));
        let Some(print) = check.seen else {
            let text = "No secure connection is possible. Check the port, and whether it is HTTPS.";
            return Err(match shown {
                Err(Fault::Other(error)) => error,
                _ => io::Error::other(self.unreachable(text)),
            });
        };
        let done = || lock(&WEB.trusted).get(&place) == Some(&print);
        let ask = || {
            let kind = Kinds::Certificate {
                place: place.clone(),
                changed: known.is_some(),
            };
            let yes = ssh::ask_user(self.name(), &print, kind).is_some();
            if yes {
                lock(&WEB.trusted).insert(place.clone(), print.clone());
            }
            yes
        };
        self.ask(may_ask, started, &done, &ask, "")
    }

    /// Makes a request, and asks the user for what is missing. Without
    /// `may_ask` that is not done again after a no.
    fn send(
        &self,
        request: &mut Request,
        may_ask: bool,
        each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
    ) -> io::Result<Reply> {
        if !may_ask && !self.signed_in.load(Ordering::Relaxed) {
            let text = format!("There is no connection to {}.", self.name());
            return Err(io::Error::new(ErrorKind::NotConnected, text));
        }
        if self.server.protocol == Protocol::Sftp {
            return Err(ErrorKind::Unsupported.into());
        }
        let started = Instant::now();
        loop {
            let password = lock(&self.password).clone();
            let known = lock(&WEB.trusted).get(&self.server.place()).cloned();
            let mut check = known.clone().map(|print| Check {
                expected: Some(print),
                seen: None,
                stopped: false,
            });
            let reply = match self.once(request, password.as_deref(), check.as_mut(), each) {
                Ok(reply) => reply,
                Err(Fault::Certificate) => {
                    self.ask_certificate(known.as_ref(), may_ask, started)?;
                    continue;
                }
                Err(Fault::Other(error)) => return Err(error),
            };
            if reply.status != 401 {
                self.signed_in.store(true, Ordering::Relaxed);
                return Ok(reply);
            }
            let ways = reply.headers.iter();
            let mut ways = ways.filter(|(name, _)| name.eq_ignore_ascii_case("WWW-Authenticate"));
            let is_basic = |way: &str| {
                let words = way.split([' ', ',']);
                words
                    .into_iter()
                    .any(|word| word.eq_ignore_ascii_case("basic"))
            };
            if !ways.any(|(_, way)| is_basic(way)) {
                let text = "The server asks for the password in a way that this program does not \
                            know. It knows the usual one, Basic.";
                let text = self.unreachable(text);
                return Err(io::Error::new(ErrorKind::PermissionDenied, text));
            }
            self.ask_password(password.as_ref(), may_ask, started)?;
        }
    }

    fn start(&self) -> PathBuf {
        self.server.start().unwrap_or_else(|| self.server.root())
    }

    /// Looks whether the first folder is there.
    fn sign_in(&self) -> io::Result<PathBuf> {
        let start = self.start();
        let there = Client(&Asked(self, true)).stat(&servers::remote_path(&start));
        let why = match there {
            Ok(Some(entry)) if entry.is_dir() => return Ok(start),
            Ok(Some(_)) => "The first folder is a file.".to_owned(),
            Ok(None) => "The first folder is not on the server.".to_owned(),
            Err(error) if error.to_string().starts_with("Cannot connect") => return Err(error),
            Err(error) if error.kind() == ErrorKind::Interrupted => return Err(error),
            Err(error) => error.to_string(),
        };
        let more = match self.server.folder.is_empty() {
            true => {
                "\n\nMany servers have WebDAV in a folder of its own. If this one does, type it \
                 in First folder, or paste its whole address into Address."
            }
            false => "",
        };
        Err(io::Error::other(self.unreachable(&format!("{why}{more}"))))
    }
}

/// Makes a request once. With `check` only one certificate will do; with
/// `words` a refusal comes with its text.
pub fn exchange(
    link: &Link,
    secure: bool,
    request: &mut Request,
    proof: Option<String>,
    check: Option<&mut Check>,
    words: bool,
    each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
) -> Result<Reply, Broken> {
    let flags = match secure {
        true => WINHTTP_FLAG_SECURE,
        false => WINHTTP_OPEN_REQUEST_FLAGS(0),
    };
    let is_upload = matches!(request.body, Body::File(..));
    let mut headers = String::new();
    for (name, value) in &request.headers {
        headers.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(proof) = proof {
        headers.push_str(&format!("Authorization: {proof}\r\n"));
    }
    if let Body::File(_, size) = &request.body {
        // The call has only room for 4 GB.
        headers.push_str(&format!("Content-Length: {size}\r\n"));
    }
    let (method, target) = (
        HSTRING::from(request.method),
        HSTRING::from(&request.target),
    );
    let none = PCWSTR::null();
    let check = check.map(std::ptr::from_mut);
    let stopped = || {
        // SAFETY: the caller's `Check`, which nothing uses between calls.
        check.is_some_and(|check| unsafe { (*check).stopped })
    };
    // SAFETY: the strings and buffers outlive the calls that use them.
    let open = unsafe {
        let raw = WinHttpOpenRequest(
            link.server.0,
            &method,
            &target,
            none,
            none,
            std::ptr::null(),
            flags,
        );
        Handle::new(raw)?
    };
    // SAFETY: as above; the callback gets a `Check` that outlives the
    // request.
    let sent = unsafe {
        (|| {
            let without = WINHTTP_DISABLE_COOKIES
                | WINHTTP_DISABLE_REDIRECTS
                | WINHTTP_DISABLE_AUTHENTICATION;
            let without = without.to_ne_bytes();
            WinHttpSetOption(Some(open.0), WINHTTP_OPTION_DISABLE_FEATURE, Some(&without))?;
            if is_upload {
                WinHttpSetTimeouts(open.0, 10_000, 10_000, 60_000, STORING)?;
            }
            let mut context = 0;
            if let Some(check) = check {
                let any = SECURITY_FLAG_IGNORE_UNKNOWN_CA
                    | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                    | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
                    | SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE;
                let any = any.to_ne_bytes();
                WinHttpSetStatusCallback(open.0, Some(before_sending), BEFORE_SENDING, 0);
                WinHttpSetOption(Some(open.0), WINHTTP_OPTION_SECURITY_FLAGS, Some(&any))?;
                context = check as usize;
            }
            if !headers.is_empty() {
                WinHttpAddRequestHeaders(open.0, &wide(&headers), WINHTTP_ADDREQ_FLAG_ADD)?;
            }
            let text = match &request.body {
                Body::Text(text) => text.as_bytes(),
                _ => &[],
            };
            let length = text.len() as u32;
            let at = (!text.is_empty()).then(|| text.as_ptr().cast());
            WinHttpSendRequest(open.0, None, at, length, length, context)
        })()
    };
    if stopped() {
        // The callback has closed it.
        std::mem::forget(open);
        return Err(Broken::Certificate);
    }
    sent?;
    let mut broken = None;
    if let Body::File(from, size) = &mut request.body {
        from.seek(SeekFrom::Start(0))?;
        broken = upload(&open, *from, *size)?;
    }
    // SAFETY: a request that was sent.
    let received = unsafe { WinHttpReceiveResponse(open.0, std::ptr::null_mut()) };
    if let Err(error) = received {
        // A server that has refused an upload may have said why, or not.
        return Err(broken.unwrap_or(error).into());
    }
    let mut reply = reply_of(&open)?;
    if let Some(error) = broken.filter(|_| reply.status < 300) {
        return Err(error.into());
    }
    let refused = !(200..300).contains(&reply.status);
    if refused && !words {
        return Ok(reply);
    }
    let mut piece = vec![0u8; PIECE];
    loop {
        let mut count = 0u32;
        let (to, room) = (piece.as_mut_ptr().cast(), piece.len() as u32);
        // SAFETY: the buffer has the size that is given.
        let read = unsafe { WinHttpReadData(open.0, to, room, &mut count) };
        read?;
        match count {
            0 => return Ok(reply),
            _ if refused => {
                reply.text.extend_from_slice(&piece[..count as usize]);
                if reply.text.len() > LONGEST_REFUSAL {
                    return Ok(reply);
                }
            }
            _ => each(&reply, &piece[..count as usize])?,
        }
    }
}

/// Sends what is in a file. Gives the error when the server took no more.
fn upload(open: &Handle, from: &mut dyn Contents, size: u64) -> io::Result<Option<Error>> {
    let mut piece = vec![0u8; PIECE];
    let mut left = size;
    while left > 0 {
        let most = piece.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let count = from.read(&mut piece[..most])?;
        if count == 0 {
            return Err(io::Error::other("The file is shorter than before."));
        }
        left -= count as u64;
        let mut at = 0;
        while at < count {
            let mut written = 0u32;
            let (start, length) = (piece[at..].as_ptr().cast(), (count - at) as u32);
            // SAFETY: the buffer has at least that many bytes.
            let sent = unsafe { WinHttpWriteData(open.0, Some(start), length, &mut written) };
            if let Err(error) = sent {
                return Ok(Some(error));
            }
            at += written as usize;
        }
    }
    Ok(None)
}

/// The status and headers of an answer.
fn reply_of(open: &Handle) -> windows::core::Result<Reply> {
    let none = PCWSTR::null();
    let (mut status, mut size) = (0u32, 4u32);
    let mut text: Vec<u16> = Vec::new();
    // SAFETY: the buffers have the sizes that are given; the first call for
    // the headers only tells how much room they need, in bytes.
    unsafe {
        WinHttpQueryHeaders(
            open.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            none,
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )?;
        let (what, mut room) = (WINHTTP_QUERY_RAW_HEADERS_CRLF, 0u32);
        let index = std::ptr::null_mut();
        let _ = WinHttpQueryHeaders(open.0, what, none, None, &mut room, index);
        text.resize(room as usize / 2 + 1, 0);
        room = (text.len() * 2) as u32;
        let to = Some(text.as_mut_ptr().cast());
        WinHttpQueryHeaders(open.0, what, none, to, &mut room, index)?;
        text.truncate(room as usize / 2);
    }
    let text = String::from_utf16_lossy(&text);
    let headers = text.lines().filter_map(|line| line.split_once(':'));
    Ok(Reply {
        status: status as u16,
        headers: headers
            .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
            .collect(),
        text: Vec::new(),
    })
}

/// A host for the core, and whether the user may be asked something again.
struct Asked<'a>(&'a Host, bool);

impl Http for Asked<'_> {
    fn origin(&self) -> String {
        let server = &self.0.server;
        let scheme = match server.protocol {
            Protocol::WebdavPlain => "http",
            _ => "https",
        };
        match server.port() == server.protocol.port() {
            true => format!("{scheme}://{}", server.host),
            false => format!("{scheme}://{}:{}", server.host, server.port()),
        }
    }

    fn send(
        &self,
        request: &mut Request,
        each: &mut dyn FnMut(&Reply, &[u8]) -> io::Result<()>,
    ) -> io::Result<Reply> {
        self.0.send(request, self.1, each)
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
        .name("web-test".to_owned())
        .spawn(move || {
            let result = tested.sign_in().and_then(|start| {
                let folder = servers::remote_path(&start);
                Client(&Asked(&tested, true)).list(&folder)?;
                let password = lock(&tested.password).clone();
                *lock(&WEB.tested) = Some((tested.server.clone(), password));
                Ok(format!(
                    "The connection to {} works.\nIt opens the folder {}",
                    tested.name(),
                    String::from_utf8_lossy(&folder)
                ))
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

fn put(
    path: &Path,
    size: u64,
    modified: Option<SystemTime>,
    new: bool,
    from: &mut dyn Contents,
) -> io::Result<()> {
    let host = host(path)?;
    let again = lock(&host.parts).remove(path);
    let client = Asked(&host, false);
    let remote = servers::remote_path(path);
    let written = Client(&client).write(&remote, size, modified, new && !again, from);
    if written.as_ref().is_err_and(is_lost) {
        lock(&host.parts).insert(path.to_path_buf());
    }
    written
}

/// Reads with `read` from a place in a file. When the connection is lost, it
/// waits for the server to come back and goes on.
pub fn patiently(
    waiting: &AtomicUsize,
    signed_in: &AtomicBool,
    from: u64,
    each: &mut Sink,
    read: &mut dyn FnMut(u64, &mut Sink) -> io::Result<()>,
) -> io::Result<()> {
    let mut at = from;
    let mut lost: Option<Instant> = None;
    let mut ours = false;
    let result = loop {
        let before = at;
        let read = read(at, &mut |piece| {
            each(piece).inspect_err(|_| ours = true)?;
            at += piece.len() as u64;
            Ok(())
        });
        let error = match read {
            Err(error) if is_lost(&error) && !ours => error,
            done => break done,
        };
        if lost.is_none() {
            waiting.fetch_add(1, Ordering::Relaxed);
        }
        let since = match lost {
            Some(since) if at == before => since,
            _ => Instant::now(),
        };
        lost = Some(since);
        // The window must not hang, and nothing comes back after the user
        // has disconnected.
        let left = !signed_in.load(Ordering::Relaxed);
        if left || ssh::is_window_thread() || since.elapsed() >= PATIENCE {
            break Err(error);
        }
        // Whoever reads can stop the wait here.
        if let Err(stopped) = each(&[]) {
            break Err(stopped);
        }
        thread::sleep(Duration::from_secs(1));
    };
    if lost.is_some() {
        waiting.fetch_sub(1, Ordering::Relaxed);
    }
    result
}

impl Devices for Webs {
    fn names(&self) -> Vec<String> {
        let own = lock(&WEB.own);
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
        let hosts = lock(&WEB.hosts);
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
        for entry in Client(&Asked(&host, true)).list(&servers::remote_path(dir))? {
            if sink(entry).is_break() {
                break;
            }
        }
        Ok(())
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
        patiently(&host.waiting, &host.signed_in, from, each, &mut read)
    }

    fn write(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Contents,
    ) -> io::Result<()> {
        put(path, size, modified, true, from)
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

    fn delete(&self, path: &Path, _: &mut GoOn) -> io::Result<Failed> {
        let failed = with(path, |client, remote| client.delete(remote))?.into_iter();
        let here = |remote: &[u8]| servers::path_at(device::root_of(path), remote);
        Ok(failed.map(|(path, error)| (here(&path), error)).collect())
    }

    /// Most servers let only the user see the files anyway.
    fn write_private(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        put(path, size, None, true, from)
    }

    fn rewrite(&self, path: &Path, size: u64, from: &mut dyn Contents) -> io::Result<()> {
        put(path, size, None, false, from)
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
        _: Duplicate,
        told: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        if !told(0) {
            return Err(io::Error::other("Stopped."));
        }
        let to = servers::remote_path(target);
        with(source, |client, from| client.copy(from, &to))
    }

    fn space(&self, root: &Path) -> Option<(u64, u64)> {
        // Above the first folder there may be nothing.
        let start = host(root).ok()?.start();
        with(&start, |client, remote| client.space(remote)).ok()?
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Cursor;

    /// Against the server of `scripts/live/dav/run.ps1`. The variable has its
    /// HTTPS port, its HTTP port and the fingerprint of its certificate.
    #[test]
    #[ignore = "needs a server, see scripts/live/dav/run.ps1"]
    fn a_real_server_with_webdav() {
        let known = std::env::var("FERRUM_DAV").expect("FERRUM_DAV");
        let known: Vec<&str> = known.split('|').collect();
        let server = |protocol, name: &str, port: &str| Server {
            protocol,
            name: name.to_owned(),
            host: "127.0.0.1".to_owned(),
            user: "ann".to_owned(),
            port: port.to_owned(),
            folder: "/dav/my files".to_owned(),
            ..Server::default()
        };
        let secure = server(Protocol::Webdav, "secure", known[0]);
        let plain = server(Protocol::WebdavPlain, "plain", known[1]);
        register();
        set_own(&[secure.clone(), plain.clone()]);
        let sign = |server: &Server, password: &str| {
            let host = host(&server.root()).unwrap();
            *lock(&host.password) = Some(password.to_owned());
        };

        // Without a window nobody can say yes, and nothing was sent.
        sign(&secure, "right");
        let error = connect(&secure).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Interrupted, "{error}");
        set_trusted(&[(secure.place(), "00".repeat(32))]);
        assert!(connect(&secure).is_err());
        let print = known[2].to_lowercase();
        set_trusted(&[(secure.place(), print.clone())]);
        let shown = lock(&WEB.trusted).get(&secure.place()).cloned();
        assert_eq!(shown, Some(print));

        for server in [&secure, &plain] {
            sign(server, "wrong");
            assert!(connect(server).is_err());
            sign(server, "right");
            let start = connect(server).unwrap_or_else(|error| panic!("{error}"));
            files_go_there_and_back(&start);
        }
        copies_there(&secure.start().unwrap(), &plain.start().unwrap());
        crate::window::sync_window::tests::with_a_real_server("dav", &secure.start().unwrap());
        // HTTPS where there is none, and a folder that is not there.
        let other = server(Protocol::Webdav, "other", known[1]);
        let mut gone = server(Protocol::Webdav, "gone", known[0]);
        gone.folder = "/dav/none".to_owned();
        set_own(&[other.clone(), gone.clone()]);
        let error = connect(&other).unwrap_err().to_string();
        assert!(error.contains("other"), "{error}");
        sign(&gone, "right");
        let error = connect(&gone).unwrap_err().to_string();
        assert!(error.contains("not on the server"), "{error}");
    }

    /// Both are the same folder.
    pub fn copies_there(one: &Path, other: &Path) {
        use crate::files::copy_ops::tests::run_job;
        use ferrum_core::jobs::job::{Answer, Options};
        use ferrum_core::jobs::plan::Operation;
        let text = |path: &Path| device::read_whole(path, 1 << 20, &|| true).unwrap();
        for folder in ["t", "in", r"t\it's 100% #1"] {
            device::make_folder(&one.join(folder)).unwrap();
        }
        let below = r"t\it's 100% #1\a & b.txt";
        device::write(&one.join(below), 5, None, &mut Cursor::new("hello")).unwrap();
        let how = Duplicate {
            size: 5,
            modified: None,
            owner: false,
        };
        device::duplicate(&one.join(below), &one.join("c"), how, &mut |_| true).unwrap();
        assert_eq!(text(&one.join("c")), b"hello");
        device::remove(&one.join("c")).unwrap();
        let run = |operation, from: &Path, to: &Path| {
            let names = ["t".into()];
            let what = (from, &names[..], to);
            run_job(operation, what, true, Options::default(), Answer::Skip)
        };
        for from in [one, other] {
            let report = run(Operation::Copy, from, &one.join("in"));
            assert!(report.is_clean(), "{report:?}");
            assert_eq!(text(&one.join("in").join(below)), b"hello");
        }
        // It would replace the file with its copy, and remove that.
        let report = run(Operation::Move, other, one);
        assert_eq!(report.failed.len(), 1, "{report:?}");
        assert!(report.leftovers.is_empty());
        assert_eq!(text(&one.join(below)), b"hello");
        for folder in ["t", "in"] {
            device::delete(&one.join(folder), &mut |_| true).unwrap();
        }
    }

    pub fn files_go_there_and_back(start: &Path) {
        let names = |folder: &Path| {
            let mut names = Vec::new();
            let listed = device::enumerate(folder, &mut |entry| {
                names.push(entry.name().to_string_lossy().into_owned());
                ControlFlow::Continue(())
            });
            listed.unwrap_or_else(|error| panic!("{error}"));
            names.sort();
            names
        };
        assert_eq!(names(start), Vec::<String>::new());
        let folder = start.join("new Übung #1");
        device::make_folder(&folder).unwrap();
        let again = device::make_folder(&folder).unwrap_err();
        assert_eq!(again.kind(), ErrorKind::AlreadyExists);
        let big: Vec<u8> = (0..3_000_017u32).map(|i| (i % 251) as u8).collect();
        let file = folder.join("100% & more?.bin".replace('?', "+"));
        let write = |path: &Path, bytes: &[u8]| {
            let size = bytes.len() as u64;
            device::write(path, size, None, &mut Cursor::new(bytes.to_vec()))
        };
        let read = |path: &Path, from: u64| {
            let mut bytes = Vec::new();
            let result = device::read_from(path, from, &mut |piece| {
                bytes.extend_from_slice(piece);
                Ok(())
            });
            result.map(|()| bytes)
        };
        write(&file, &big).unwrap();
        let taken = write(&file, b"x").unwrap_err();
        assert_eq!(taken.kind(), ErrorKind::AlreadyExists);
        assert_eq!(read(&file, 0).unwrap(), big);
        assert_eq!(read(&file, 2_999_999).unwrap(), big[2_999_999..]);
        assert_eq!(read(&file, big.len() as u64).unwrap(), b"");
        let there = device::stat(&file).unwrap().unwrap();
        assert!(there.size() == big.len() as u64 && there.modified().is_some());
        write(&folder.join("empty"), b"").unwrap();
        assert_eq!(read(&folder.join("empty"), 0).unwrap(), b"");

        let other = folder.join("other");
        let taken = device::rename(&file, &folder.join("empty"), false).unwrap_err();
        assert_eq!(taken.kind(), ErrorKind::AlreadyExists);
        device::rename(&file, &other, false).unwrap();
        device::rename(&other, &folder.join("empty"), true).unwrap();
        assert_eq!(names(&folder), ["empty"]);
        device::rewrite(&folder.join("empty"), 3, &mut Cursor::new(b"abc".to_vec())).unwrap();
        assert_eq!(read(&folder.join("empty"), 0).unwrap(), b"abc");
        assert_eq!(read(&other, 0).unwrap_err().kind(), ErrorKind::NotFound);
        device::make_folder(&folder.join("sub")).unwrap();
        assert!(device::rename(&folder.join("empty"), &folder.join("sub"), true).is_err());
        assert!(device::remove(&folder).is_err(), "it is not empty");
        let moved = start.join("moved");
        device::rename(&folder, &moved, false).unwrap();
        assert_eq!(names(&moved), ["empty", "sub"]);
        assert!(device::delete(&moved, &mut |_| true).unwrap().is_empty());
        assert_eq!(names(start), Vec::<String>::new());
        assert!(device::stat(&moved).unwrap().is_none());
    }
}
