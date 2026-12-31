//! Files on servers that another program edits.
//!
//! Other programs cannot reach a file on a server. They get a copy in a folder
//! of its own below the temporary folder, and this looks once a second whether
//! it was saved. What was, goes back to the server after a question. A record
//! beside each copy tells where it belongs. It is held open while this program
//! runs; one that is not belongs to a run that broke off, and its copy may
//! have changes that never got to the server. The next start offers those.

use std::cell::{Cell, RefCell};
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ferrum_core::archive::zip::crc32;
use ferrum_core::edit::bytes::Stamp;
use ferrum_core::edit::on_device;
use ferrum_core::edit::save::{Failure, Progress};
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, IsWindowEnabled};
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, PostMessageW, SW_RESTORE, SetForegroundWindow, SetTimer, ShowWindow, WM_APP, WM_CLOSE,
};

use crate::ui::dialogs::{self, Weight};
use crate::view::editor;
use crate::window::transfer::{Finished, WM_APP_TRANSFERRED};

/// Of the main window.
pub const TIMER: usize = 0xF406;
/// lParam: a leaked `Box<Event>`.
pub const WM_APP_EDITED: u32 = WM_APP + 91;

/// Folders without a record are left alone for so long: another instance may
/// just be filling one.
const LEFT_OVER: Duration = Duration::from_secs(24 * 60 * 60);

thread_local! {
    static ITEMS: RefCell<Vec<Item>> = const { RefCell::new(Vec::new()) };
    /// Exit was chosen, and waits for uploads.
    static CLOSING: Cell<bool> = const { Cell::new(false) };
    static TIMER_RUNS: Cell<bool> = const { Cell::new(false) };
}

/// What tells contents apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Print {
    len: u64,
    crc: u32,
}

/// Where a copy and what belongs to it are.
#[derive(Debug)]
struct Place {
    /// All paths are this one with an ending.
    base: PathBuf,
    copy: PathBuf,
    /// Open, so that no other instance takes the copy for a lost one.
    record: File,
}

impl Place {
    /// What was saved, as it goes to the server.
    fn outgoing(&self) -> PathBuf {
        self.base.with_extension("up")
    }

    fn write(&mut self, remote: &Path, sent: Print, stamp: Option<Stamp>) -> io::Result<()> {
        let text = to_text(remote, &self.copy, sent, stamp)?;
        self.record.set_len(0)?;
        self.record.rewind()?;
        self.record.write_all(text.as_bytes())?;
        self.record.sync_all()
    }

    /// Deletes the copy. Where a program still has it open, it stays until a
    /// later start.
    fn remove(self) {
        let record = self.base.with_extension("txt");
        let _ = fs::remove_file(self.outgoing());
        let gone = match fs::remove_file(&self.copy) {
            Err(error) => error.kind() == io::ErrorKind::NotFound,
            Ok(()) => true,
        };
        drop(self.record);
        if gone {
            // Also with what an editor left beside the copy.
            let _ = fs::remove_dir_all(&self.base);
            let _ = fs::remove_file(record);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    /// Being read, on a thread.
    Checking,
    /// Has changes to ask about, or a failure to tell.
    Changed,
    /// The question is on the screen.
    Asking,
    Uploading,
}

#[derive(Debug)]
struct Item {
    id: u32,
    remote: PathBuf,
    place: Place,
    /// What the server has.
    sent: Print,
    /// The file on the server then.
    stamp: Option<Stamp>,
    /// The copy when it was last read.
    seen: Option<Stamp>,
    /// How the copy looked a second ago, if not like that.
    moving: Option<Stamp>,
    /// What the outgoing file has.
    outgoing: Option<Print>,
    state: State,
    /// Why it could not be uploaded.
    failure: Option<Failure>,
    /// The copy has something that the server does not.
    unsent: bool,
    /// Uploaded without a question.
    always: bool,
    /// Left by an earlier run.
    lost: bool,
    /// "Later" was chosen: not again before the next start.
    later: bool,
    progress: Arc<Progress>,
}

impl Item {
    fn new(remote: PathBuf, place: Place, sent: Print, stamp: Option<Stamp>) -> Self {
        thread_local!(static COUNT: Cell<u32> = const { Cell::new(0) });
        Self {
            id: COUNT.replace(COUNT.get() + 1),
            seen: here(&place.copy),
            remote,
            place,
            sent,
            stamp,
            moving: None,
            outgoing: None,
            state: State::Idle,
            failure: None,
            unsent: false,
            always: false,
            lost: false,
            later: false,
            progress: Arc::default(),
        }
    }

    fn differs(&self) -> bool {
        self.unsent || self.state != State::Idle || here(&self.place.copy) != self.seen
    }

    fn name(&self) -> String {
        let name = self.remote.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }
}

/// A copy as it comes from the server.
#[derive(Debug)]
pub struct Fetched {
    remote: PathBuf,
    stamp: Option<Stamp>,
    print: Print,
    /// `None` when an earlier copy still is what the server has.
    place: Option<Place>,
}

/// What happened on a thread.
#[derive(Debug)]
pub enum Event {
    /// The copy was read, and put aside to go to the server.
    Read(u32, Option<Stamp>, io::Result<Print>),
    /// An upload began; for the status bar.
    Began,
    Sent(u32, Print, Result<Stamp, Failure>),
    /// Copies with changes that an earlier run did not upload.
    Lost(Vec<Lost>),
}

#[derive(Debug)]
pub struct Lost {
    remote: PathBuf,
    place: Place,
    sent: Print,
    stamp: Option<Stamp>,
}

fn all() -> PathBuf {
    std::env::temp_dir().join("Ferrum Navigator").join("edit")
}

fn here(copy: &Path) -> Option<Stamp> {
    let found = fs::metadata(copy).ok()?;
    Some(Stamp {
        len: found.len(),
        modified: found.modified().ok(),
    })
}

fn find<T>(id: u32, act: impl FnOnce(&mut Item) -> T) -> Option<T> {
    ITEMS.with_borrow_mut(|items| items.iter_mut().find(|item| item.id == id).map(act))
}

fn post(main: usize, event: Event) {
    editor::post(main, WM_APP_EDITED, 0, event);
}

/// Copies `from` to `to` and tells what it was.
fn copy_to(from: &Path, to: &Path) -> io::Result<Print> {
    let mut from = File::open(from)?;
    let mut to = File::create(to)?;
    print_of(&mut from, &mut |piece| to.write_all(piece))
}

fn print_of(
    from: &mut dyn Read,
    each: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<Print> {
    let mut print = Print { len: 0, crc: 0 };
    let mut buffer = vec![0; 256 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(print),
            Ok(count) => {
                print.len += count as u64;
                print.crc = crc32(print.crc, &buffer[..count]);
                each(&buffer[..count])?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Puts the copy aside as it is now. Fails when it changes meanwhile.
fn put_aside(copy: &Path, outgoing: &Path) -> (Option<Stamp>, io::Result<Print>) {
    let before = here(copy);
    let print = copy_to(copy, outgoing).and_then(|print| match here(copy) == before {
        true => Ok(print),
        false => Err(io::Error::other("The file is just being saved.")),
    });
    (before, print)
}

// The record.

fn to_text(remote: &Path, copy: &Path, sent: Print, stamp: Option<Stamp>) -> io::Result<String> {
    let unusual = || io::Error::other("The name of the file cannot be kept.");
    let name = copy.file_name().and_then(|name| name.to_str());
    let (remote, name) = remote.to_str().zip(name).ok_or_else(unusual)?;
    if remote.contains(['\r', '\n']) {
        return Err(unusual());
    }
    let there = match stamp {
        Some(stamp) => {
            let since = |at: SystemTime| at.duration_since(UNIX_EPOCH).ok();
            let modified = match stamp.modified.and_then(since) {
                Some(at) => format!("{}.{:09}", at.as_secs(), at.subsec_nanos()),
                None => "-".to_owned(),
            };
            format!("{} {modified}", stamp.len)
        }
        None => "-".to_owned(),
    };
    let Print { len, crc } = sent;
    Ok(format!("{remote}\n{name}\n{len} {crc}\n{there}\n"))
}

type Record = (PathBuf, String, Print, Option<Stamp>);

fn from_text(text: &str) -> Option<Record> {
    let mut lines = text.lines();
    let (remote, name) = (lines.next()?, lines.next()?);
    let (len, crc) = lines.next()?.split_once(' ')?;
    let sent = Print {
        len: len.parse().ok()?,
        crc: crc.parse().ok()?,
    };
    let stamp = match lines.next()? {
        "-" => None,
        there => {
            let (len, at) = there.split_once(' ')?;
            let modified = match at.split_once('.') {
                Some((secs, nanos)) => {
                    let since = Duration::new(secs.parse().ok()?, nanos.parse().ok()?);
                    Some(UNIX_EPOCH.checked_add(since)?)
                }
                None => None,
            };
            Some(Stamp {
                len: len.parse().ok()?,
                modified,
            })
        }
    };
    // A name, and no way out of the folder.
    let plain = device::usable_name(name) == name && !name.is_empty();
    let remote = PathBuf::from(remote);
    (plain && device::abilities(&remote).far).then(|| (remote, name.to_owned(), sent, stamp))
}

fn open_record(path: &Path, new: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(new)
        .share_mode(0)
        .open(path)
}

// Opening.

/// The copy of a file, if it has something that the server does not.
pub fn copy_of(remote: &Path) -> Option<PathBuf> {
    ITEMS.with_borrow_mut(|items| {
        let item = items.iter_mut().find(|item| item.remote == remote)?;
        if !item.differs() || !item.place.copy.exists() {
            return None;
        }
        item.later = false;
        Some(item.place.copy.clone())
    })
}

/// The file on the server as it was when its copy was made.
pub fn known(remote: &Path) -> Option<(Stamp, Print)> {
    ITEMS.with_borrow(|items| {
        let item = items.iter().find(|item| item.remote == remote)?;
        let there = item.place.copy.exists();
        item.stamp.filter(|_| there).map(|stamp| (stamp, item.sent))
    })
}

/// Copies a file from its server, unless it still is what is `known`. May
/// take long.
pub fn fetch(
    remote: &Path,
    known: Option<(Stamp, Print)>,
    cancel: &AtomicBool,
) -> io::Result<Fetched> {
    fetch_to(&all(), remote, known, cancel)
}

fn fetch_to(
    all: &Path,
    remote: &Path,
    known: Option<(Stamp, Print)>,
    cancel: &AtomicBool,
) -> io::Result<Fetched> {
    let gone = || io::Error::from(io::ErrorKind::NotFound);
    let stamp = on_device::stamp(remote)?.ok_or_else(gone)?;
    if let Some((_, print)) = known.filter(|(before, _)| *before == stamp) {
        return Ok(Fetched {
            remote: remote.to_path_buf(),
            stamp: Some(stamp),
            print,
            place: None,
        });
    }
    fs::create_dir_all(all)?;
    let mut number = 0;
    let base = loop {
        let base = all.join(format!("{}-{number}", std::process::id()));
        // The number of an earlier process may come again.
        if !base.with_extension("txt").exists() {
            match fs::create_dir(&base) {
                Ok(()) => break base,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        number += 1;
    };
    let name = remote.file_name().ok_or_else(gone)?.to_string_lossy();
    let copy = base.join(device::usable_name(&name));
    let fetched = (|| {
        let mut file = File::create_new(&copy)?;
        let mut print = Print { len: 0, crc: 0 };
        device::read(remote, &mut |piece| {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Stopped."));
            }
            print.len += piece.len() as u64;
            print.crc = crc32(print.crc, piece);
            file.write_all(piece)
        })?;
        if let Some(modified) = stamp.modified {
            file.set_times(FileTimes::new().set_modified(modified))?;
        }
        drop(file);
        let mut place = Place {
            record: open_record(&base.with_extension("txt"), true)?,
            copy: copy.clone(),
            base: base.clone(),
        };
        place.write(remote, print, Some(stamp))?;
        Ok(Fetched {
            remote: remote.to_path_buf(),
            stamp: Some(stamp),
            print,
            place: Some(place),
        })
    })();
    if fetched.is_err() {
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_file(base.with_extension("txt"));
    }
    fetched
}

/// Watches a copy from now on, and returns what to open.
pub fn add(main: HWND, fetched: Fetched) -> PathBuf {
    let Fetched {
        remote,
        stamp,
        print,
        place,
    } = fetched;
    let copy = ITEMS.with_borrow_mut(|items| {
        let known = items.iter_mut().find(|item| item.remote == remote);
        let Some(place) = place else {
            return known.map(|item| item.place.copy.clone());
        };
        let Some(item) = known else {
            let copy = place.copy.clone();
            items.push(Item::new(remote, place, print, stamp));
            return Some(copy);
        };
        // The server had something newer. It takes the place of the copy,
        // unless that was changed or is in use: then uploading will ask.
        if !item.differs() && fs::rename(&place.copy, &item.place.copy).is_ok() {
            item.sent = print;
            item.stamp = stamp;
            item.seen = here(&item.place.copy);
            item.moving = None;
            let _ = item.place.write(&item.remote, print, stamp);
        }
        place.remove();
        Some(item.place.copy.clone())
    });
    start_timer(main);
    copy.unwrap_or_default()
}

fn start_timer(main: HWND) {
    if !TIMER_RUNS.replace(true) {
        // SAFETY: a timer of a live window, which gets WM_TIMER.
        unsafe { SetTimer(Some(main), TIMER, 1000, None) };
    }
}

// Watching.

/// Once a second: looks for copies that were saved.
pub fn look(main: HWND) {
    let mut read = Vec::new();
    ITEMS.with_borrow_mut(|items| {
        for item in items.iter_mut().filter(|item| item.state == State::Idle) {
            let now = here(&item.place.copy);
            // Some editors delete the file for a moment.
            if now.is_none() || now == item.seen {
                item.moving = None;
            } else if now != item.moving {
                // Perhaps still being written.
                item.moving = now;
            } else {
                item.state = State::Checking;
                read.push((item.id, item.place.copy.clone(), item.place.outgoing()));
            }
        }
    });
    let target = main.0 as usize;
    for (id, copy, outgoing) in read {
        let started = std::thread::Builder::new()
            .name("edited".to_owned())
            .spawn(move || {
                let (stamp, print) = put_aside(&copy, &outgoing);
                post(target, Event::Read(id, stamp, print));
            });
        if started.is_err() {
            find(id, |item| item.state = State::Idle);
        }
    }
    ask_next(main);
}

/// What the status bar says.
pub fn doing() -> Option<String> {
    ITEMS.with_borrow(|items| {
        let item = items.iter().find(|item| item.state == State::Uploading)?;
        Some(format!("Uploading {}\u{2026}", item.name()))
    })
}

pub fn on_event(main: HWND, event: Event) {
    match event {
        Event::Began => {}
        Event::Read(id, stamp, print) => {
            find(id, |item| {
                if item.state != State::Checking {
                    return;
                }
                item.state = State::Idle;
                // Not readable: the program still has it, so look again.
                let Ok(print) = print else {
                    return;
                };
                item.seen = stamp;
                item.moving = None;
                item.unsent = print != item.sent;
                if item.unsent {
                    item.outgoing = Some(print);
                    item.state = State::Changed;
                }
            });
            ask_next(main);
        }
        Event::Sent(id, print, result) => on_sent(main, id, print, result),
        Event::Lost(found) => {
            if found.is_empty() {
                return;
            }
            ITEMS.with_borrow_mut(|items| {
                items.extend(found.into_iter().map(|lost| {
                    let mut item = Item::new(lost.remote, lost.place, lost.sent, lost.stamp);
                    item.unsent = true;
                    item.lost = true;
                    item.state = State::Changed;
                    item
                }));
            });
            start_timer(main);
        }
    }
}

/// Whether a question may come up now.
fn may_ask(main: HWND) -> bool {
    // SAFETY: plain questions about windows. A menu or the mouse being dragged
    // has the capture.
    unsafe { IsWindowEnabled(main).as_bool() && GetCapture().is_invalid() }
}

/// The user is in another program.
fn come_forward(main: HWND) {
    // SAFETY: plain calls for a live window. Where Windows does not allow it,
    // the button in the taskbar flashes.
    unsafe {
        if IsIconic(main).as_bool() {
            let _ = ShowWindow(main, SW_RESTORE);
        }
        let _ = SetForegroundWindow(main);
    }
}

/// Asks about one copy with changes. The next one has its turn a second later.
fn ask_next(main: HWND) {
    let always = ITEMS.with_borrow(|items| {
        let ready = items
            .iter()
            .filter(|item| item.state == State::Changed && item.failure.is_none());
        Vec::from_iter(ready.filter(|item| item.always).map(|item| item.id))
    });
    for id in always {
        upload(main, id, false);
    }
    if !may_ask(main) {
        return;
    }
    let next = ITEMS.with_borrow_mut(|items| {
        let item = items.iter_mut().find(|item| item.state == State::Changed)?;
        item.state = State::Asking;
        Some((item.id, item.lost, item.remote.clone(), item.failure.take()))
    });
    let Some((id, lost, remote, failure)) = next else {
        return;
    };
    come_forward(main);
    if let Some(failure) = failure {
        return ask_again(main, id, &remote, failure);
    }
    let word = ferrum_core::remote::device::word(&remote);
    let as_root = ferrum_core::remote::device::is_as_root(&remote);
    let remote = remote.shown();
    if lost {
        let text = format!(
            "This file was changed in another program, but the changes did not get to the \
             {word} before Ferrum Navigator ended. Upload them now?\n\n{remote}"
        );
        let answers = ["&Upload", "&Delete the copy", "&Later"];
        match dialogs::choose(main, &text, &answers, Weight::Think) {
            Some(0) => upload_now(main, id),
            Some(1) => {
                let item = ITEMS.with_borrow_mut(|items| {
                    let at = items.iter().position(|item| item.id == id)?;
                    Some(items.remove(at))
                });
                if let Some(item) = item {
                    item.place.remove();
                }
            }
            _ => {
                find(id, |item| {
                    item.state = State::Idle;
                    item.later = true;
                    item.lost = false;
                });
            }
        }
        return;
    }
    if as_root {
        // Asked each time: root may change what the system needs.
        let text = format!(
            "The file was saved in another program. Upload it to the {word} as root?\n\n{remote}"
        );
        match dialogs::choose(main, &text, &["&Upload", "&Not now"], Weight::Think) {
            Some(0) => upload(main, id, false),
            _ => drop(find(id, |item| item.state = State::Idle)),
        }
        return;
    }
    let text = format!(
        "The file was saved in another program. Upload it to the {word}?\n\n{remote}\n\n\
         \"Always\" uploads this file each time it is saved, until Ferrum Navigator is closed."
    );
    match dialogs::choose(
        main,
        &text,
        &["&Upload", "&Always", "&Not now"],
        Weight::Plain,
    ) {
        Some(answer @ (0 | 1)) => {
            find(id, |item| item.always = answer == 1);
            upload(main, id, false);
        }
        _ => {
            find(id, |item| item.state = State::Idle);
        }
    }
}

/// Uploads the copy as it is at this moment.
fn upload_now(main: HWND, id: u32) {
    let aside = find(id, |item| {
        let (stamp, print) = put_aside(&item.place.copy, &item.place.outgoing());
        item.lost = false;
        item.later = false;
        match print {
            Ok(print) => {
                item.seen = stamp;
                item.outgoing = Some(print);
                Ok(())
            }
            Err(error) => {
                item.state = State::Idle;
                Err((item.place.copy.clone(), error))
            }
        }
    });
    match aside {
        Some(Ok(())) => upload(main, id, false),
        Some(Err((copy, error))) => {
            CLOSING.set(false);
            let text = format!("Cannot read {}:\n{error}", copy.shown());
            dialogs::warn(main, ferrum_core::APP_NAME, &text);
        }
        None => {}
    }
}

/// Uploads what was put aside. `over` also replaces what someone else changed
/// on the server.
fn upload(main: HWND, id: u32, over: bool) {
    let work = find(id, |item| {
        let print = item.outgoing?;
        item.state = State::Uploading;
        item.progress = Arc::default();
        let expected = item.stamp.filter(|_| !over);
        let progress = item.progress.clone();
        let outgoing = item.place.outgoing();
        Some((item.remote.clone(), outgoing, print, expected, progress))
    });
    let Some((remote, outgoing, print, expected, progress)) = work.flatten() else {
        return;
    };
    let target = main.0 as usize;
    let started = std::thread::Builder::new()
        .name("upload".to_owned())
        .spawn(move || {
            let result = send(&remote, &outgoing, print, expected, &progress);
            post(target, Event::Sent(id, print, result));
        });
    match started {
        Ok(_) => post(target, Event::Began),
        Err(error) => post(target, Event::Sent(id, print, Err(error.into()))),
    }
}

fn send(
    remote: &Path,
    outgoing: &Path,
    print: Print,
    expected: Option<Stamp>,
    progress: &Progress,
) -> Result<Stamp, Failure> {
    // It may be hours since the server was last asked something.
    ferrum_core::remote::device::reach(remote)?;
    let mut from = File::open(outgoing)?;
    on_device::save_there(&mut from, print.len, remote, expected, progress)
}

fn on_sent(main: HWND, id: u32, print: Print, result: Result<Stamp, Failure>) {
    let failure = match result {
        Ok(stamp) => {
            let folder = find(id, |item| {
                item.state = State::Idle;
                item.sent = print;
                item.stamp = Some(stamp);
                item.unsent = false;
                let _ = fs::remove_file(item.place.outgoing());
                let _ = item.place.write(&item.remote, print, Some(stamp));
                item.remote.clone()
            });
            if let Some(remote) = folder {
                show_there(main, &remote);
            }
            return close_when_done(main);
        }
        Err(failure) => failure,
    };
    CLOSING.set(false);
    find(id, |item| {
        item.state = State::Changed;
        item.failure = Some(failure);
    });
    ask_next(main);
}

/// Tells why an upload failed, and what can be done.
fn ask_again(main: HWND, id: u32, remote: &Path, failure: Failure) {
    let word = ferrum_core::remote::device::word(remote);
    let remote = remote.shown();
    let copy = find(id, |item| item.place.copy.clone()).unwrap_or_default();
    let kept = format!("Your changes are in this copy:\n{}", copy.shown());
    let (text, again, over) = match failure {
        Failure::Changed => (
            format!(
                "The file on the {} was changed since it was opened. Uploading replaces \
                 those changes.\n\n{remote}\n\n{kept}",
                word
            ),
            "&Upload anyway",
            true,
        ),
        Failure::Cancelled => (
            format!("The upload was stopped.\n\n{remote}\n\n{kept}"),
            "&Try again",
            false,
        ),
        Failure::Failed(reason) => (
            format!("Cannot upload the file:\n{reason}\n\n{remote}\n\n{kept}"),
            "&Try again",
            false,
        ),
    };
    match dialogs::choose(main, &text, &[again, "&Not now"], Weight::Think) {
        Some(0) => upload(main, id, over),
        _ => {
            find(id, |item| {
                item.state = State::Idle;
                // Whatever went wrong would go wrong with each save.
                item.always = false;
            });
        }
    }
}

/// Panels that show the folder read it again.
fn show_there(main: HWND, remote: &Path) {
    let Some(folder) = remote.parent() else {
        return;
    };
    let finished = Finished {
        folder: folder.to_path_buf(),
        target: folder.to_path_buf(),
        names: Vec::from_iter(remote.file_name().map(Into::into)),
        done: Vec::new(),
        renamed: None,
        left: None,
    };
    editor::post(main.0 as usize, WM_APP_TRANSFERRED, 0, finished);
}

// The end.

fn uploading() -> bool {
    ITEMS.with_borrow(|items| items.iter().any(|item| item.state == State::Uploading))
}

fn close_when_done(main: HWND) {
    if CLOSING.get() && !uploading() {
        CLOSING.set(false);
        // SAFETY: carries no pointers.
        let _ = unsafe { PostMessageW(Some(main), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// What is not on its server yet, of those that `there` says; an error while
/// one is on its way.
pub fn unsent(there: &dyn Fn(&Path) -> bool) -> Result<Vec<String>, String> {
    ITEMS.with_borrow(|items| {
        let there = items.iter().filter(|item| there(&item.remote));
        let there = Vec::from_iter(there);
        if let Some(item) = there.iter().find(|item| item.state == State::Uploading) {
            return Err(item.remote.shown());
        }
        let unsent = there.iter().filter(|item| item.unsent || item.differs());
        Ok(unsent.map(|item| item.remote.shown()).collect())
    })
}

/// Asks about changes that are not on their servers. Returns whether the
/// program may end now.
pub fn may_close(main: HWND) -> bool {
    if uploading() {
        let text = "A changed file is still being uploaded. Exit anyway?\n\n\
                    The changes stay on this computer, and the next start offers them again.";
        if !dialogs::ask(main, ferrum_core::APP_NAME, text, Weight::Careful) {
            return false;
        }
        CLOSING.set(false);
        ITEMS.with_borrow(|items| {
            for item in items.iter().filter(|item| item.state == State::Uploading) {
                item.progress.cancel.store(true, Ordering::Relaxed);
            }
        });
        return true;
    }
    // Also what was saved just now.
    let unsent = ITEMS.with_borrow_mut(|items| {
        for item in items.iter_mut() {
            if !item.unsent && item.differs() {
                let print = File::open(&item.place.copy)
                    .and_then(|mut copy| print_of(&mut copy, &mut |_| Ok(())));
                match print {
                    Ok(print) if print == item.sent => {
                        item.state = State::Idle;
                        item.seen = here(&item.place.copy);
                    }
                    Ok(_) => item.unsent = true,
                    // Deleted, there is nothing to upload.
                    Err(error) => item.unsent = error.kind() != io::ErrorKind::NotFound,
                }
            }
        }
        let unsent = items.iter().filter(|item| item.unsent && !item.later);
        Vec::from_iter(unsent.map(|item| (item.id, item.remote.shown())))
    });
    if unsent.is_empty() {
        return true;
    }
    let shown = unsent.iter().take(10).map(|(_, remote)| remote.as_str());
    let mut list = Vec::from_iter(shown).join("\n");
    if unsent.len() > 10 {
        list.push_str(&format!("\nand {} more", unsent.len() - 10));
    }
    let text = format!(
        "These files were changed in another program and are not on the server yet. Upload \
         them? Otherwise the changes are lost.\n\n{list}"
    );
    let answers = ["&Upload", "&Don't upload", "Cancel"];
    match dialogs::choose(main, &text, &answers, Weight::Think) {
        Some(0) => {
            CLOSING.set(true);
            for (id, _) in unsent {
                upload_now(main, id);
            }
            false
        }
        Some(1) => {
            for (id, _) in unsent {
                find(id, |item| {
                    item.unsent = false;
                    item.state = State::Idle;
                    item.seen = here(&item.place.copy);
                });
            }
            true
        }
        _ => false,
    }
}

/// At the end of the program. What did not get to its server stays.
pub fn take_back() {
    for item in ITEMS.take() {
        if !item.differs() {
            item.place.remove();
        }
    }
    // Only when they are empty.
    let _ = fs::remove_dir(all());
}

/// Looks on a thread for copies that an earlier run left.
pub fn find_lost(main: HWND) {
    let target = main.0 as usize;
    let _ = std::thread::Builder::new()
        .name("find-lost".to_owned())
        .spawn(move || {
            let found = lost_in(&all(), LEFT_OVER);
            if !found.is_empty() {
                post(target, Event::Lost(found));
            }
        });
}

fn lost_in(all: &Path, age: Duration) -> Vec<Lost> {
    let mut found = Vec::new();
    let paths = fs::read_dir(all).into_iter().flatten().flatten();
    for path in Vec::from_iter(paths.map(|entry| entry.path())) {
        let ending = path.extension().and_then(|ending| ending.to_str());
        if ending == Some("txt") {
            // Refused while its instance runs.
            let Ok(mut record) = open_record(&path, false) else {
                continue;
            };
            let base = path.with_extension("");
            let mut text = String::new();
            let read = record.read_to_string(&mut text);
            let Some((remote, name, sent, stamp)) = read.ok().and_then(|_| from_text(&text)) else {
                // Written only half; the copy was not open in a program yet,
                // or had just been uploaded. Its folder goes by age.
                drop(record);
                if is_old(&path, age) {
                    let _ = fs::remove_file(&path);
                }
                continue;
            };
            let copy = base.join(name);
            let print = File::open(&copy).and_then(|mut copy| print_of(&mut copy, &mut |_| Ok(())));
            let place = Place { base, copy, record };
            match print {
                Ok(print) if print == sent => place.remove(),
                Err(error) if error.kind() == io::ErrorKind::NotFound => place.remove(),
                // Another program has it; the next start may read it.
                Err(_) => {}
                Ok(_) => found.push(Lost {
                    remote,
                    place,
                    sent,
                    stamp,
                }),
            }
        } else if !path.with_extension("txt").exists() && is_old(&path, age) {
            let _ = match path.is_dir() {
                true => fs::remove_dir_all(&path),
                false => fs::remove_file(&path),
            };
        }
    }
    found
}

fn is_old(path: &Path, age: Duration) -> bool {
    let modified = fs::metadata(path).and_then(|found| found.modified());
    modified.is_ok_and(|at| at.elapsed().is_ok_and(|passed| passed >= age))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_core::testing::{FolderDevice, temp_root};

    fn folder(name: &str) -> PathBuf {
        let folder = temp_root().join(format!("ferrum-edited-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn records_say_where_a_copy_belongs() {
        let remote = device::root_at(device::Kind::Ssh, "web")
            .join("etc")
            .join("a b.txt");
        let sent = Print { len: 7, crc: 99 };
        let at = UNIX_EPOCH + Duration::new(1_700_000_000, 5_000_000);
        for modified in [None, Some(at)] {
            for stamp in [None, Some(Stamp { len: 7, modified })] {
                let text = to_text(&remote, Path::new(r"C:\x\a b.txt"), sent, stamp).unwrap();
                let read = from_text(&text).unwrap();
                assert_eq!(read, (remote.clone(), "a b.txt".into(), sent, stamp));
            }
        }
        let good = to_text(&remote, Path::new("a"), sent, None).unwrap();
        assert!(from_text(&good.replace("\na\n", "\n..\\a\n")).is_none());
        assert!(from_text(&good.replace("\na\n", "\n..\n")).is_none());
        assert!(from_text("C:\\Windows\\x\nx\n1 1\n-\n").is_none());
        assert!(from_text(&good[..good.len() - 3]).is_none());
    }

    #[test]
    fn a_copy_with_changes_outlives_the_program() {
        let server = FolderDevice::serve("edited");
        server.put("a.txt", "hello");
        let all = folder("lost");
        let remote = server.root().join("a.txt");
        let go = AtomicBool::new(false);
        let fetch = || fetch_to(&all, &remote, None, &go).unwrap();
        let (one, two) = (fetch(), fetch());
        let known = one.stamp.map(|stamp| (stamp, one.print));
        let same = fetch_to(&all, &remote, known, &go).unwrap();
        assert!(same.place.is_none());
        let (one, two) = (one.place.unwrap(), two.place.unwrap());
        assert_ne!(one.copy, two.copy);
        fs::write(&one.copy, "changed").unwrap();

        // Both are in use.
        assert!(lost_in(&all, Duration::ZERO).is_empty());
        assert!(one.copy.exists() && two.copy.exists());

        let (first, second) = (one.copy.clone(), two.copy.clone());
        drop((one, two));
        let mut found = lost_in(&all, Duration::ZERO);
        assert_eq!(found.len(), 1);
        let lost = found.remove(0);
        assert_eq!((&lost.remote, &lost.place.copy), (&remote, &first));
        assert!(!second.exists());

        let outgoing = lost.place.outgoing();
        let (_, print) = put_aside(&lost.place.copy, &outgoing);
        let mut from = File::open(&outgoing).unwrap();
        let len = print.unwrap().len;
        let go = Progress::default();
        on_device::save_there(&mut from, len, &remote, lost.stamp, &go).unwrap();
        assert_eq!(server.files(), ["a.txt=changed"]);
        drop(from);
        lost.place.remove();
        assert_eq!(fs::read_dir(&all).unwrap().count(), 0);
        fs::remove_dir_all(&all).unwrap();
    }

    #[test]
    fn a_stopped_copy_leaves_nothing() {
        let server = FolderDevice::serve("edited-stop");
        server.put("a.txt", "hello");
        let all = folder("stop");
        let remote = server.root().join("a.txt");
        assert!(fetch_to(&all, &remote, None, &AtomicBool::new(true)).is_err());
        assert_eq!(fs::read_dir(&all).unwrap().count(), 0);
        fs::remove_dir_all(&all).unwrap();
    }
}
