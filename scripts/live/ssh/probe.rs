//! Does Windows' ssh.exe do what the program needs? One console program, no packages.
//! Started by ssh.exe as SSH_ASKPASS it plays our password window; started by hand it runs the checks.
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const NO_WINDOW: u32 = 0x0800_0000;
const WAIT: Duration = Duration::from_secs(20);
/// Answers are split by this; an answer CANCEL is the user closing the window.
const SPLIT: char = '|';
const ROOT: &str = r#"sudo -S -p FN-ASKS sh -c 'for p in /usr/lib/openssh/sftp-server /usr/libexec/openssh/sftp-server /usr/lib/ssh/sftp-server; do [ -x $p ] && echo FN-READY >&2 && exec $p; done; echo FN-NONE >&2'"#;

fn askpass(log: &str) -> i32 {
    let prompt = env::args().nth(1).unwrap_or_default();
    let before = fs::read_to_string(log).unwrap_or_default();
    let turn = before.lines().count();
    let _ = fs::write(log, format!("{before}{}\n", prompt.replace(['\r', '\n'], " ")));
    let answers = env::var("FN_ANSWERS").unwrap_or_default();
    match answers.split(SPLIT).nth(turn) {
        Some(a) if a != "CANCEL" && !a.is_empty() => {
            let _ = std::io::stdout().write_all(format!("{a}\n").as_bytes());
            0
        }
        _ => 1,
    }
}

struct Session {
    child: Child,
    input: ChildStdin,
    packets: Receiver<Vec<u8>>,
    errors: Arc<Mutex<Vec<u8>>>,
    next: u32,
}

struct Setup<'a> {
    user: &'a str,
    key: Option<&'a str>,
    known: &'a str,
    strict: &'a str,
    answers: &'a str,
    root: bool,
}

fn text(s: &[u8]) -> Vec<u8> {
    let mut v = (s.len() as u32).to_be_bytes().to_vec();
    v.extend(s);
    v
}

impl Session {
    fn start(work: &str, port: &str, s: &Setup) -> Session {
        let log = format!("{work}\\prompts.txt");
        let _ = fs::remove_file(&log);
        let mut c = Command::new(format!("{}\\System32\\OpenSSH\\ssh.exe", env::var("SystemRoot").unwrap()));
        // No console, as in the real program. "-F none": the user's own config stays out.
        c.creation_flags(NO_WINDOW).args(["-F", "none", "-T", "-p", port, "-l", s.user]);
        let key = s.key.map_or("none".to_owned(), |k| format!("{work}\\{k}"));
        for o in [
            format!("IdentityFile=\"{key}\""),
            "IdentitiesOnly=yes".into(),
            "IdentityAgent=none".into(),
            format!("UserKnownHostsFile=\"{work}\\{}\"", s.known),
            "GlobalKnownHostsFile=none".into(),
            format!("StrictHostKeyChecking={}", s.strict),
            "ConnectTimeout=10".into(),
        ] {
            c.args(["-o", &o]);
        }
        if s.root { c.args(["127.0.0.1", ROOT]) } else { c.args(["-s", "127.0.0.1", "sftp"]) };
        c.env("SSH_ASKPASS", env::current_exe().unwrap())
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("FN_ASKPASS_LOG", &log)
            .env("FN_ANSWERS", s.answers)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().expect("ssh.exe starts");
        let (tx, packets) = channel();
        let mut out = child.stdout.take().unwrap();
        thread::spawn(move || {
            let mut n = [0; 4];
            while out.read_exact(&mut n).is_ok() {
                let len = u32::from_be_bytes(n) as usize;
                let mut p = vec![0; len.min(1 << 20)];
                if out.read_exact(&mut p).is_err() || tx.send(p).is_err() { break }
            }
        });
        let errors = Arc::new(Mutex::new(Vec::new()));
        let (mut err, keep) = (child.stderr.take().unwrap(), errors.clone());
        thread::spawn(move || {
            let mut b = [0; 1024];
            while let Ok(n @ 1..) = err.read(&mut b) { keep.lock().unwrap().extend(&b[..n]) }
        });
        let input = child.stdin.take().unwrap();
        Session { child, input, packets, errors, next: 0 }
    }

    fn said(&self) -> String {
        String::from_utf8_lossy(&self.errors.lock().unwrap()).into_owned()
    }

    fn send(&mut self, kind: u8, body: &[u8]) -> Result<(), String> {
        let mut p = (body.len() as u32 + 1).to_be_bytes().to_vec();
        p.push(kind);
        p.extend(body);
        self.input.write_all(&p).map_err(|e| format!("write: {e}"))
    }

    fn ask(&mut self, kind: u8, body: &[u8]) -> Result<(), String> {
        self.next += 1;
        let mut b = self.next.to_be_bytes().to_vec();
        b.extend(body);
        self.send(kind, &b)
    }

    fn get(&self) -> Result<Vec<u8>, String> {
        self.packets.recv_timeout(WAIT).map_err(|e| {
            thread::sleep(Duration::from_millis(100));
            format!("{e}; ssh said: {}", self.said().trim())
        })
    }

    /// Answers sudo, then says hello to the SFTP server. Gives how often sudo asked.
    fn hello(&mut self, root: Option<&[&str]>) -> Result<usize, String> {
        let mut asked = 0;
        if let Some(words) = root {
            let end = Instant::now() + WAIT;
            loop {
                let said = self.said();
                if said.contains("FN-READY") { break }
                if said.matches("FN-ASKS").count() > asked {
                    let Some(w) = words.get(asked) else { return Err("sudo asked again".into()) };
                    asked += 1;
                    self.input.write_all(format!("{w}\n").as_bytes()).map_err(|e| e.to_string())?;
                }
                let gone = self.child.try_wait().map_err(|e| e.to_string())?.is_some();
                if gone || Instant::now() > end { return Err(format!("no root: {}", self.said().trim())) }
                thread::sleep(Duration::from_millis(10));
            }
        }
        self.send(1, &3u32.to_be_bytes())?;
        let v = self.get()?;
        if v[0] != 2 || v[1..5] != [0, 0, 0, 3] { return Err(format!("not SFTP 3: {:?}", &v[..5.min(v.len())])) }
        Ok(asked)
    }

    fn open(&mut self, path: &str, flags: u32) -> Result<Vec<u8>, String> {
        let mut b = text(path.as_bytes());
        b.extend(flags.to_be_bytes());
        b.extend([0; 4]);
        self.ask(3, &b)?;
        let r = self.get()?;
        if r[0] == 102 { Ok(r[5..].to_vec()) } else { Err(format!("open {path}: status {}", r[8])) }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const BLOCK: usize = 32 * 1024;
const AHEAD: usize = 64;

fn read_all(s: &mut Session, path: &str) -> Result<Vec<u8>, String> {
    let h = s.open(path, 1)?;
    let (mut data, mut asked, mut open, first) = (Vec::new(), 0usize, 0, s.next + 1);
    let mut done = false;
    loop {
        while !done && open < AHEAD {
            let mut b = h.clone();
            b.extend((asked as u64).to_be_bytes());
            b.extend((BLOCK as u32).to_be_bytes());
            s.ask(5, &b)?;
            asked += BLOCK;
            open += 1;
        }
        if open == 0 { return Ok(data) }
        let r = s.get()?;
        open -= 1;
        if r[0] != 103 { done = true; continue }
        let at = (u32::from_be_bytes(r[1..5].try_into().unwrap()) - first) as usize * BLOCK;
        let part = &r[9..];
        if data.len() < at + part.len() { data.resize(at + part.len(), 0) }
        data[at..at + part.len()].copy_from_slice(part);
    }
}

fn write_all(s: &mut Session, path: &str, data: &[u8]) -> Result<(), String> {
    let h = s.open(path, 2 | 8 | 16)?;
    let (mut parts, mut open) = (data.chunks(BLOCK).enumerate(), 0);
    loop {
        while open < AHEAD {
            let Some((i, part)) = parts.next() else { break };
            let mut b = h.clone();
            b.extend(((i * BLOCK) as u64).to_be_bytes());
            b.extend(text(part));
            s.ask(6, &b)?;
            open += 1;
        }
        if open == 0 { return Ok(()) }
        let r = s.get()?;
        if r[0] != 101 || r[5..9] != [0; 4] { return Err(format!("write: {:?}", &r[..9])) }
        open -= 1;
    }
}

fn main() {
    if let Ok(log) = env::var("FN_ASKPASS_LOG") { std::process::exit(askpass(&log)) }
    let a: Vec<String> = env::args().collect();
    let (work, port) = (a[1].as_str(), a[2].as_str());
    let prompts = || fs::read_to_string(format!("{work}\\prompts.txt")).unwrap_or_default();
    let fails = std::cell::Cell::new(0);
    let report = |name: &str, ok: bool, took: Instant, note: String| {
        if !ok { fails.set(fails.get() + 1) }
        println!("{} {name} ({} ms)", if ok { "PASS" } else { "FAIL" }, took.elapsed().as_millis());
        for l in note.lines().chain(prompts().lines().map(str::trim)).filter(|l| !l.trim().is_empty()) { println!("       {l}") }
    };
    let known = format!("{work}\\known");
    let _ = fs::remove_file(&known);
    let base = Setup { user: "key", key: Some("plain"), known: "known", strict: "ask", answers: "", root: false };

    // name, setup, sudo's answers, should it work, how many questions, what ssh must say if it fails
    type Case<'a> = (&'a str, Setup<'a>, Option<&'a [&'a str]>, bool, usize, &'a str);
    let other = fs::read_to_string(format!("{work}\\other.pub")).unwrap();
    let other: Vec<&str> = other.split_whitespace().collect();
    fs::write(format!("{work}\\known-changed"), format!("[127.0.0.1]:{port} {} {}\n", other[0], other[1])).unwrap();
    let cases: Vec<Case> = vec![
        ("new server, fingerprint refused", Setup { answers: "no", ..base }, None, false, 1, "verification failed"),
        ("new server, fingerprint accepted", Setup { answers: "yes", ..base }, None, true, 1, ""),
        ("known server, key", Setup { ..base }, None, true, 0, ""),
        ("changed fingerprint", Setup { known: "known-changed", ..base }, None, false, 0, "IDENTIFICATION HAS CHANGED"),
        ("key with passphrase", Setup { key: Some("locked"), answers: "right-Phrase1", ..base }, None, true, 1, ""),
        ("wrong passphrase, then right", Setup { key: Some("locked"), answers: "wrong|right-Phrase1", ..base }, None, true, 2, ""),
        ("password", Setup { user: "secret", key: None, answers: "right-Pass1", ..base }, None, true, 1, ""),
        ("wrong password, then right", Setup { user: "secret", key: None, answers: "wrong|right-Pass1", ..base }, None, true, 2, ""),
        ("password window cancelled", Setup { user: "secret", key: None, answers: "CANCEL|CANCEL|CANCEL", ..base }, None, false, 3, "Permission denied"),
        ("password with ä, ö and €", Setup { user: "unicode", key: None, answers: "pässwörd €1", ..base }, None, true, 1, ""),
        ("server asks its own question", Setup { user: "asks", key: None, answers: "right-Asks1", ..base }, None, true, 1, ""),
        ("root, sudo without password", Setup { root: true, ..base }, Some(&[]), true, 0, ""),
        ("root, sudo with password", Setup { user: "secret", key: None, answers: "right-Pass1", root: true, ..base }, Some(&["right-Pass1"]), true, 1, ""),
        ("root, wrong sudo password, then right", Setup { user: "secret", key: None, answers: "right-Pass1", root: true, ..base }, Some(&["wrong", "right-Pass1"]), true, 1, ""),
        ("root without the right to sudo", Setup { user: "unicode", key: None, answers: "pässwörd €1", root: true, ..base }, Some(&["pässwörd €1"]), false, 1, "sudoers"),
    ];
    for (name, setup, sudo, works, questions, says) in cases {
        let t = Instant::now();
        let mut s = Session::start(work, port, &setup);
        let mut r = s.hello(sudo).map(|n| format!("sudo asked {n}"));
        if r.is_ok() {
            // Only root may read this file, so it tells who we are.
            let shadow = s.open("/etc/shadow", 1).is_ok();
            if shadow != setup.root { r = Err(format!("root expected {}, got {shadow}", setup.root)) }
        }
        let asked = prompts().lines().count();
        let ok = r.is_ok() == works && asked == questions && (works || r.as_ref().is_err_and(|e| e.contains(says)));
        let note = match r { Ok(n) if setup.root => n, Ok(_) => String::new(), Err(e) => e };
        report(name, ok, t, note);
    }

    let t = Instant::now();
    let mut s = Session::start(work, port, &base);
    let r = s.hello(None).and_then(|_| {
        let t = Instant::now();
        let data = read_all(&mut s, "/srv/big.bin")?;
        let down = t.elapsed().as_secs_f64();
        let t = Instant::now();
        write_all(&mut s, "/srv/copy.bin", &data)?;
        let up = t.elapsed().as_secs_f64();
        let same = read_all(&mut s, "/srv/copy.bin")? == data;
        let mb = data.len() as f64 / 1e6;
        if same && data.len() == 200 << 20 { Ok(format!("{mb:.0} MB: down {:.0} MB/s, up {:.0} MB/s, same content", mb / down, mb / up)) } else { Err(format!("differs, {mb} MB")) }
    });
    report("200 MB down and up", r.is_ok(), t, r.unwrap_or_else(|e| e));
    println!("{} failed", fails.get());
    std::process::exit(i32::from(fails.get() > 0));
}
