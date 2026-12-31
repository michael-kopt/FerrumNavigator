//! The window with the containers that run on this computer or on a server.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, channel};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{WC_BUTTONW, WC_LISTBOXW, WC_STATICW};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY,
    PostMessageW, SendMessageW, SetWindowTextW, WM_COMMAND, WS_BORDER, WS_TABSTOP, WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::remote::containers::{self, Container};
use crate::ui::dialogs::{self, Dialog, Event, child, item};

const BS_DEFPUSHBUTTON: u32 = 0x0001;
const ID_OPEN: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_LIST: u16 = 101;
const ID_AGAIN: u16 = 102;
const ID_NOTE: u16 = 103;

const NOTE: &str = "Changes in a container are lost when it is made anew, unless they are in a \
                    volume.";

type Listed = std::io::Result<Vec<Container>>;

/// Shows the containers, those on a server if one is given, and gives the name
/// of the one to open. Runs a modal loop: hold no borrows.
pub fn open(owner: HWND, server: Option<&str>) -> Option<String> {
    let known: RefCell<Vec<Container>> = RefCell::default();
    let asked: RefCell<Option<Receiver<Listed>>> = RefCell::new(None);
    let ask = |dialog: HWND| {
        known.borrow_mut().clear();
        fill(dialog, &[]);
        set_note(
            dialog,
            &match server {
                Some(server) => format!("Asking {server}\u{2026}"),
                None => "Asking Docker\u{2026}".to_owned(),
            },
        );
        asked.replace(Some(list(server.map(str::to_owned))));
    };
    let build = |dialog: HWND| {
        build(dialog);
        ask(dialog);
        // SAFETY: moves the focus to a live child.
        let _ = unsafe { SetFocus(Some(item(dialog, ID_LIST))) };
    };
    let chosen = |dialog: HWND| usize::try_from(send(item(dialog, ID_LIST), LB_GETCURSEL, 0, 0));
    let picked = RefCell::new(None);
    let ready = |dialog: HWND| {
        let known = known.borrow();
        let container = chosen(dialog).ok().and_then(|at| known.get(at));
        picked.replace(container.map(|container| match server {
            Some(server) => format!("{}@{server}", container.name),
            None => container.name.clone(),
        }));
        container.is_some()
    };
    let on = |dialog: HWND, event: Event| match event {
        Event::Command(ID_AGAIN) if asked.borrow().is_none() => ask(dialog),
        Event::Double(ID_LIST) => {
            let ok = WPARAM(ID_OPEN.into());
            // SAFETY: presses OK of this live dialog.
            let _ = unsafe { PostMessageW(Some(dialog), WM_COMMAND, ok, LPARAM(0)) };
        }
        Event::Tick => {
            let said = asked.borrow().as_ref().map(Receiver::try_recv);
            let Some(Ok(result)) = said else {
                return;
            };
            asked.replace(None);
            match result {
                Ok(found) => {
                    fill(dialog, &found);
                    set_note(
                        dialog,
                        &match (found.is_empty(), server.is_some_and(containers::uses_sudo)) {
                            (true, _) => "No container runs.".to_owned(),
                            (_, false) => NOTE.to_owned(),
                            (_, true) => format!("{NOTE} Docker is asked as root."),
                        },
                    );
                    known.replace(found);
                }
                Err(error) if containers::needs_root(&error) => {
                    let name = server.unwrap_or_default();
                    let text = format!(
                        "Docker on {name} does not let this user in.\n\nAsk it as root, with sudo? \
                         This is until Ferrum Navigator is closed. Files are still opened as the \
                         container's own user."
                    );
                    set_note(dialog, "Docker does not let this user in.");
                    let title = ferrum_core::APP_NAME;
                    if dialogs::ask(dialog, title, &text, dialogs::Weight::Think) {
                        containers::use_sudo(name, true);
                        ask(dialog);
                    }
                }
                Err(error) => {
                    // Then it is asked again before the next try.
                    containers::use_sudo(server.unwrap_or_default(), false);
                    let text = error.to_string();
                    // Signing in failed: there is more to say than fits.
                    let (first, more) = text.split_once('\n').unwrap_or((&text, ""));
                    set_note(dialog, first.trim_end_matches(':'));
                    if !more.is_empty() {
                        dialogs::warn(dialog, ferrum_core::APP_NAME, &text);
                    }
                }
            }
        }
        _ => {}
    };
    let title = match server {
        Some(server) => format!("Docker containers on {server}"),
        None => "Docker containers on this computer".to_owned(),
    };
    let dialog = Dialog {
        title: &title,
        build: &build,
        on: &on,
        ready: &ready,
        leave: &|_| true,
    };
    if !dialogs::run(owner, (260, 150), &dialog) {
        return None;
    }
    picked.into_inner()
}

/// Asks Docker on a thread, as it may take some seconds.
fn list(server: Option<String>) -> Receiver<Listed> {
    let (tell, said) = channel();
    let unasked = tell.clone();
    let started = std::thread::Builder::new()
        .name("containers".to_owned())
        .spawn(move || {
            let _ = tell.send(containers::running(server.as_deref()));
        });
    if let Err(error) = started {
        let _ = unasked.send(Err(error));
    }
    said
}

fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: a message with plain values, or a string that outlives it, for
    // a live child.
    unsafe { SendMessageW(hwnd, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
}

fn set_note(dialog: HWND, text: &str) {
    // SAFETY: changes the text of a live child.
    let _ = unsafe { SetWindowTextW(item(dialog, ID_NOTE), &HSTRING::from(text)) };
}

fn fill(dialog: HWND, containers: &[Container]) {
    let list = item(dialog, ID_LIST);
    send(list, LB_RESETCONTENT, 0, 0);
    for container in containers {
        let Container {
            name,
            image,
            status,
        } = container;
        let text = HSTRING::from(format!(
            "{name}  \u{2013}  {image}, {}",
            status.to_lowercase()
        ));
        send(list, LB_ADDSTRING, 0, text.as_ptr() as isize);
    }
    if !containers.is_empty() {
        send(list, LB_SETCURSEL, 0, 0);
    }
    // SAFETY: changes a live child.
    let _ = unsafe { EnableWindow(item(dialog, ID_OPEN), !containers.is_empty()) };
}

fn build(dialog: HWND) {
    let tab = WS_TABSTOP.0;
    let look = (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32;
    let style = tab | WS_BORDER.0 | WS_VSCROLL.0 | look;
    child(dialog, WC_LISTBOXW, "", style, ID_LIST, [7, 7, 246, 94]);
    child(dialog, WC_STATICW, "", 0, ID_NOTE, [7, 105, 246, 18]);
    let button = |text: &str, id: u16, more: u32, x: i32| {
        child(dialog, WC_BUTTONW, text, tab | more, id, [x, 129, 56, 14]);
    };
    button("&Refresh", ID_AGAIN, 0, 7);
    button("&Open", ID_OPEN, BS_DEFPUSHBUTTON, 137);
    button("Cancel", ID_CANCEL, 0, 197);
}
