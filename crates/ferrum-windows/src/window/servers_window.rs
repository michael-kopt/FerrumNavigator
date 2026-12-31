//! The window with the servers of the settings, and those of the config file
//! of OpenSSH, which can only be connected to here.

use std::cell::{Cell, RefCell};
use std::io;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use ferrum_core::remote::servers::{Protocol, Server};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    CB_SETCUEBANNER, EM_SETLIMITTEXT, EM_SETSEL, WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_LISTBOXW,
    WC_STATICW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBS_AUTOHSCROLL, CBS_DROPDOWN, CBS_DROPDOWNLIST,
    ES_AUTOHSCROLL, ES_NUMBER, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL,
    LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, PostMessageW, SW_HIDE, SW_SHOWNA, SendMessageW,
    SetWindowTextW, ShowWindow, WM_COMMAND, WS_BORDER, WS_TABSTOP, WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::remote::ssh::{self, Testing};
use crate::ui::dialogs::{self, Dialog, Event, child, item};
use crate::window::find::get_text;

const BS_DEFPUSHBUTTON: u32 = 0x0001;
const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_LIST: u16 = 101;
const ID_NEW: u16 = 102;
const ID_REMOVE: u16 = 103;
const ID_CONNECT: u16 = 104;
const ID_BROWSE: u16 = 105;
const ID_TEST: u16 = 106;
const ID_NOTE: u16 = 107;
const ID_PROTOCOL: u16 = 108;
/// The fields, in the order of [`FIELDS`].
const ID_FIELD: u16 = 110;
/// The profiles of the AWS CLI, in the place of the user.
const ID_PROFILE: u16 = 120;
/// Their labels.
const ID_LABEL: u16 = 130;

const HOST: u16 = 1;
const USER: u16 = 2;
const PORT: u16 = 3;
const KEY: u16 = 4;

const WEB_NOTE: &str = "Only the address is needed; a whole one with its folder can be pasted. \
                        Passwords are asked for and never saved.";
const PLAIN_NOTE: &str = "Without encryption everyone on the way can read the files and the \
                          password. Use it only in a network that you trust.";

const S3_NOTE: &str = "The AWS CLI signs in with this profile, also at other services if it has \
                       their endpoint_url. Keys are never saved here. Without a bucket all of \
                       them are shown.";
const NO_CLI: &str = "The AWS CLI is needed for S3 and was not found. Get it from \
                      aws.amazon.com/cli, then run in a terminal: aws login";
const NO_PROFILE: &str = "The AWS CLI has no profile yet. Run one of these in a terminal, and it \
                          appears here: aws login, aws configure sso, aws configure";
/// How long after the AWS CLI had no profile it is asked again.
const ASK_AGAIN: Duration = Duration::from_secs(3);

const NOTE: &str = "Only the address is needed. Without a private key your usual ones in .ssh are \
                    used. Passwords are asked for and never saved. Those of .ssh\\config are \
                    changed in that file.";

const FIELDS: [&str; 6] = [
    "&Name:",
    "&Address:",
    "&User:",
    "&Port:",
    "Private &key:",
    "&First folder:",
];

/// The profiles of the AWS CLI, which the user may still be setting up.
#[derive(Default)]
struct Profiles {
    asked: Option<(Receiver<io::Result<Vec<String>>>, Instant)>,
    offered: bool,
    /// Why there are none.
    problem: Option<&'static str>,
}

/// The list, and which of them is in the fields.
struct Edited {
    servers: Vec<Server>,
    /// From the config file. They come after the others.
    fixed: Vec<Server>,
    current: Option<usize>,
}

impl Edited {
    fn all(&self) -> impl Iterator<Item = &Server> {
        self.servers.iter().chain(&self.fixed)
    }

    fn shown(&self) -> Option<&Server> {
        self.all().nth(self.current?)
    }

    /// The one in the fields, if it can be changed.
    fn own(&self) -> Option<usize> {
        self.current.filter(|&at| at < self.servers.len())
    }

    fn add(&mut self) {
        self.servers.push(Server::default());
        self.current = Some(self.servers.len() - 1);
    }
}

/// Lets the user change `servers`, beginning with a `new` one if wanted, and
/// connect to one, also of the `configured`. Returns the new list, and the one to
/// connect to if that was chosen; `None` after Cancel. Runs a modal loop:
/// hold no borrows.
pub fn open(
    owner: HWND,
    servers: &[Server],
    configured: &[Server],
    new: bool,
) -> Option<(Vec<Server>, Option<Server>)> {
    let own = |name: &str| servers.iter().any(|s| s.name.eq_ignore_ascii_case(name));
    let fixed = configured.iter().filter(|s| !own(&s.name));
    let mut edited = Edited {
        servers: servers.to_vec(),
        fixed: fixed.cloned().collect(),
        current: None,
    };
    let any = edited.all().next().is_some();
    edited.current = any.then_some(0);
    if new {
        edited.add();
    }
    let edited = RefCell::new(edited);
    let connects = Cell::new(false);
    let testing: RefCell<Option<Testing>> = RefCell::new(None);
    let profiles = RefCell::new(Profiles::default());
    let build = |dialog: HWND| {
        build(dialog);
        show(dialog, &edited.borrow());
        if new {
            return focus_field(dialog, 1);
        }
        let first = if edited.borrow().current.is_some() {
            item(dialog, ID_LIST)
        } else {
            item(dialog, ID_NEW)
        };
        // SAFETY: moves the focus to a live child.
        let _ = unsafe { SetFocus(Some(first)) };
    };
    let ready = |dialog: HWND| {
        let ok = take(dialog, &edited);
        if !ok {
            connects.set(false);
        }
        ok
    };
    let on = |dialog: HWND, event: Event| match event {
        // Also sent when the choice in the list changes.
        Event::Command(ID_LIST) => {
            let chosen = send(item(dialog, ID_LIST), LB_GETCURSEL, 0, 0);
            let chosen = usize::try_from(chosen).ok();
            if chosen == edited.borrow().current {
                return;
            }
            if take(dialog, &edited) {
                edited.borrow_mut().current = chosen;
            }
            show(dialog, &edited.borrow());
        }
        Event::Command(ID_NEW) if take(dialog, &edited) => {
            edited.borrow_mut().add();
            show(dialog, &edited.borrow());
            focus_field(dialog, 1);
        }
        Event::Command(ID_REMOVE) => {
            {
                let mut edited = edited.borrow_mut();
                if let Some(current) = edited.own() {
                    edited.servers.remove(current);
                    let last = edited.all().count().checked_sub(1);
                    edited.current = last.map(|last| current.min(last));
                }
            }
            show(dialog, &edited.borrow());
            // SAFETY: the pressed button may be off now.
            let _ = unsafe { SetFocus(Some(item(dialog, ID_LIST))) };
        }
        Event::Command(ID_BROWSE) => {
            if let Some(file) = crate::ui::file_dialog::ask_key(dialog) {
                set(item(dialog, ID_FIELD + KEY), &file.to_string_lossy());
            }
        }
        Event::Command(ID_PROTOCOL) if testing.borrow().is_none() => {
            fit(dialog, edited.borrow().own().is_some());
        }
        Event::Command(ID_TEST) => {
            if testing.take().is_some() {
                return show_test(dialog, None);
            }
            if !take(dialog, &edited) {
                return;
            }
            show(dialog, &edited.borrow());
            let Some(server) = edited.borrow().shown().cloned() else {
                return;
            };
            show_test(dialog, Some(&server.name));
            match ssh::test(server) {
                Ok(started) => drop(testing.replace(Some(started))),
                Err(error) => {
                    show_test(dialog, None);
                    dialogs::warn(dialog, ferrum_core::APP_NAME, &error.to_string());
                }
            }
        }
        Event::Tick => {
            if protocol(dialog) == Protocol::S3 {
                offer_profiles(dialog, &mut profiles.borrow_mut());
            }
            let said = testing.borrow().as_ref().map(|t| t.said.try_recv());
            let Some(Ok(result)) = said else {
                return;
            };
            testing.replace(None);
            show_test(dialog, None);
            match result {
                Ok(text) => dialogs::tell(dialog, ferrum_core::APP_NAME, &text),
                // The user has just closed the window that asked.
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => dialogs::warn(dialog, ferrum_core::APP_NAME, &error.to_string()),
            }
        }
        Event::Command(ID_CONNECT) | Event::Double(ID_LIST) => {
            if edited.borrow().current.is_none() {
                return;
            }
            connects.set(true);
            let ok = WPARAM(ID_OK.into());
            // SAFETY: presses OK of this live dialog.
            let _ = unsafe { PostMessageW(Some(dialog), WM_COMMAND, ok, LPARAM(0)) };
        }
        _ => {}
    };
    let dialog = Dialog {
        title: "Connections",
        build: &build,
        on: &on,
        ready: &ready,
        leave: &|_| true,
    };
    if !dialogs::run(owner, (330, 194), &dialog) {
        return None;
    }
    let edited = edited.into_inner();
    let chosen = edited.shown().filter(|_| connects.get()).cloned();
    Some((edited.servers, chosen))
}

fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: a message with plain values, or a string that outlives it, for
    // a live child.
    unsafe { SendMessageW(hwnd, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
}

fn set(field: HWND, text: &str) {
    // SAFETY: changes the text of a live child.
    let _ = unsafe { SetWindowTextW(field, &HSTRING::from(text)) };
}

/// Says that the server with this name is tested, or that none is.
fn show_test(dialog: HWND, name: Option<&str>) {
    if let Some(name) = name {
        set(item(dialog, ID_TEST), "Stop &test");
        let text = format!("Testing the connection to {name}\u{2026}");
        return set(item(dialog, ID_NOTE), &text);
    }
    set(item(dialog, ID_TEST), "&Test connection");
    // SAFETY: reads the state of a live child.
    let can_change = unsafe { IsWindowEnabled(item(dialog, ID_PROTOCOL)) }.as_bool();
    fit(dialog, can_change);
}

fn protocol(dialog: HWND) -> Protocol {
    let chosen = send(item(dialog, ID_PROTOCOL), CB_GETCURSEL, 0, 0);
    let chosen = usize::try_from(chosen).ok();
    chosen
        .and_then(|at| Protocol::ALL.get(at).copied())
        .unwrap_or_default()
}

/// Asks the AWS CLI for its profiles until it has some, and puts them into the
/// list. Says why there are none.
fn offer_profiles(dialog: HWND, profiles: &mut Profiles) {
    if !profiles.offered {
        let new = || (crate::remote::s3::profiles(), Instant::now());
        let (told, since) = profiles.asked.get_or_insert_with(new);
        match told.try_recv() {
            Ok(Ok(names)) if !names.is_empty() => {
                for name in names {
                    let name = HSTRING::from(name);
                    let list = item(dialog, ID_PROFILE);
                    send(list, CB_ADDSTRING, 0, name.as_ptr() as isize);
                }
                profiles.offered = true;
                profiles.problem = None;
            }
            Ok(Ok(_)) => profiles.problem = Some(NO_PROFILE),
            Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => {
                profiles.problem = Some(NO_CLI);
            }
            Err(TryRecvError::Disconnected) if since.elapsed() > ASK_AGAIN => {
                profiles.asked = None;
            }
            _ => {}
        }
    }
    let note = item(dialog, ID_NOTE);
    let text = profiles.problem.unwrap_or(S3_NOTE);
    if get_text(note) != text {
        set(note, text);
    }
}

/// Shows what goes with the chosen protocol.
fn fit(dialog: HWND, can_change: bool) {
    let protocol = protocol(dialog);
    let note = match protocol {
        Protocol::Sftp => NOTE,
        Protocol::Webdav => WEB_NOTE,
        Protocol::WebdavPlain => PLAIN_NOTE,
        Protocol::S3 => S3_NOTE,
    };
    set(item(dialog, ID_NOTE), note);
    let is_s3 = protocol == Protocol::S3;
    let labels = match is_s3 {
        true => ["&Bucket:", "&AWS profile:"],
        false => [FIELDS[usize::from(HOST)], FIELDS[usize::from(USER)]],
    };
    for (index, label) in [HOST, USER].into_iter().zip(labels) {
        set(item(dialog, ID_LABEL + index), label);
    }
    let on = [
        (ID_FIELD + PORT, !is_s3),
        (ID_FIELD + KEY, protocol == Protocol::Sftp),
        (ID_BROWSE, protocol == Protocol::Sftp),
        (ID_PROFILE, true),
    ];
    for (id, on) in on {
        // SAFETY: changes a live child.
        let _ = unsafe { EnableWindow(item(dialog, id), can_change && on) };
    }
    for (id, shown) in [(ID_FIELD + USER, !is_s3), (ID_PROFILE, is_s3)] {
        // SAFETY: shows or hides a live child.
        let _ = unsafe { ShowWindow(item(dialog, id), if shown { SW_SHOWNA } else { SW_HIDE }) };
    }
}

fn focus_field(dialog: HWND, field: u16) {
    let field = match field {
        USER if protocol(dialog) == Protocol::S3 => item(dialog, ID_PROFILE),
        field => item(dialog, ID_FIELD + field),
    };
    // SAFETY: moves the focus to a live child.
    let _ = unsafe { SetFocus(Some(field)) };
    send(field, EM_SETSEL, 0, -1);
}

/// Takes over what is in the fields. Says what is wrong with it.
fn take(dialog: HWND, edited: &RefCell<Edited>) -> bool {
    let Some(current) = edited.borrow().own() else {
        return true;
    };
    let field = |index: u16| get_text(item(dialog, ID_FIELD + index));
    let protocol = protocol(dialog);
    let server = Server {
        protocol,
        name: field(0),
        host: field(1),
        user: match protocol {
            Protocol::S3 => get_text(item(dialog, ID_PROFILE)),
            _ => field(2),
        },
        port: field(3),
        key: field(4),
        folder: field(5),
    }
    .tidy();
    let same = |(index, other): (usize, &Server)| {
        index != current && other.name.eq_ignore_ascii_case(&server.name)
    };
    let taken = edited.borrow().servers.iter().enumerate().any(same);
    let problem = server
        .wrong()
        .or_else(|| taken.then_some((0, "Another server has this name already.")));
    if let Some((field, problem)) = problem {
        dialogs::warn(dialog, ferrum_core::APP_NAME, problem);
        focus_field(dialog, field);
        return false;
    }
    edited.borrow_mut().servers[current] = server;
    true
}

fn show(dialog: HWND, edited: &Edited) {
    let list = item(dialog, ID_LIST);
    send(list, LB_RESETCONTENT, 0, 0);
    for (index, server) in edited.all().enumerate() {
        let name = match server.name.is_empty() {
            true => "(new)".to_owned(),
            false if index < edited.servers.len() => server.name.clone(),
            false => format!("{} (.ssh\\config)", server.name),
        };
        send(list, LB_ADDSTRING, 0, HSTRING::from(name).as_ptr() as isize);
    }
    if let Some(current) = edited.current {
        send(list, LB_SETCURSEL, current, 0);
    }
    let on = edited.own().is_some();
    let server = edited.shown().cloned().unwrap_or_default();
    let texts = [
        &server.name,
        &server.host,
        &server.user,
        &server.port,
        &server.key,
        &server.folder,
    ];
    for (index, text) in (0..).zip(texts) {
        set(item(dialog, ID_FIELD + index), text);
    }
    set(item(dialog, ID_PROFILE), &server.user);
    let fields = ID_FIELD..ID_FIELD + FIELDS.len() as u16;
    for id in [ID_CONNECT, ID_TEST] {
        // SAFETY: changes a live child.
        let _ = unsafe { EnableWindow(item(dialog, id), edited.current.is_some()) };
    }
    for id in fields.chain([ID_REMOVE, ID_PROTOCOL]) {
        // SAFETY: changes a live child.
        let _ = unsafe { EnableWindow(item(dialog, id), on) };
    }
    let at = Protocol::ALL.iter().position(|p| *p == server.protocol);
    send(item(dialog, ID_PROTOCOL), CB_SETCURSEL, at.unwrap_or(0), 0);
    fit(dialog, on);
}

fn build(dialog: HWND) {
    let tab = WS_TABSTOP.0;
    let look = (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32;
    let style = tab | WS_BORDER.0 | WS_VSCROLL.0 | look;
    child(dialog, WC_LISTBOXW, "", style, ID_LIST, [7, 7, 96, 142]);
    let button = |text: &str, id: u16, place: [i32; 4]| {
        let default = if id == ID_CONNECT {
            BS_DEFPUSHBUTTON
        } else {
            0
        };
        child(dialog, WC_BUTTONW, text, tab | default, id, place);
    };
    button("Ne&w", ID_NEW, [7, 153, 46, 14]);
    button("&Remove", ID_REMOVE, [57, 153, 46, 14]);
    child(dialog, WC_STATICW, "&Protocol:", 0, 0, [112, 9, 50, 9]);
    let style = tab | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32;
    child(
        dialog,
        WC_COMBOBOXW,
        "",
        style,
        ID_PROTOCOL,
        [165, 7, 158, 80],
    );
    let protocols = item(dialog, ID_PROTOCOL);
    for protocol in Protocol::ALL {
        let text = HSTRING::from(protocol.title());
        send(protocols, CB_ADDSTRING, 0, text.as_ptr() as isize);
    }
    for (index, label) in (0u16..).zip(FIELDS) {
        let y = 25 + 18 * i32::from(index);
        let place = [112, y + 2, 50, 9];
        child(dialog, WC_STATICW, label, 0, ID_LABEL + index, place);
        let (width, digits) = match index {
            PORT => (40, ES_NUMBER),
            KEY => (140, 0),
            _ => (158, 0),
        };
        let style = tab | (ES_AUTOHSCROLL | digits) as u32;
        let place = [165, y, width, 14];
        child(dialog, WC_EDITW, "", style, ID_FIELD + index, place);
        if index == PORT {
            send(item(dialog, ID_FIELD + index), EM_SETLIMITTEXT, 5, 0);
        }
        if index == USER {
            let style = tab | WS_VSCROLL.0 | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32;
            let place = [165, y, 158, 100];
            child(dialog, WC_COMBOBOXW, "", style, ID_PROFILE, place);
            // The one that the AWS CLI takes if none is given.
            let usual = std::env::var("AWS_PROFILE").unwrap_or_else(|_| "default".to_owned());
            let usual = HSTRING::from(usual);
            let list = item(dialog, ID_PROFILE);
            send(list, CB_SETCUEBANNER, 0, usual.as_ptr() as isize);
        }
        if index == KEY {
            button("\u{2026}", ID_BROWSE, [308, y, 15, 14]);
        }
    }
    child(dialog, WC_STATICW, NOTE, 0, ID_NOTE, [112, 135, 211, 32]);
    button("&Test connection", ID_TEST, [7, 173, 96, 14]);
    button("&Connect", ID_CONNECT, [147, 173, 56, 14]);
    button("Save", ID_OK, [207, 173, 56, 14]);
    button("Cancel", ID_CANCEL, [267, 173, 56, 14]);
}
