//! The window that asks for the password of an archive, or for a server.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use ferrum_core::archive::Archives;
use ferrum_core::archive::rar::Locked;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    EM_SETLIMITTEXT, EM_SETPASSWORDCHAR, EM_SETSEL, WC_BUTTONW, WC_EDITW, WC_STATICW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_PASSWORD, PostMessageW, SendMessageW, SetWindowTextW, WM_COMMAND, WS_TABSTOP,
};
use windows::core::HSTRING;

use crate::ui::dialogs::{self, Dialog, Event, child, item};
use crate::window::find::{checked, get_text};

const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const SS_NOPREFIX: u32 = 0x0080;
const SS_ENDELLIPSIS: u32 = 0x4000;
const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_PASSWORD: u16 = 101;
const ID_SHOW: u16 = 102;
const ID_STATE: u16 = 103;
/// What hides a character.
const DOT: usize = 0x25CF;
/// The program for RAR archives takes no more.
const LONGEST: usize = 127;
const LONGEST_FOR_SERVER: usize = 1000;

type Checked = std::io::Result<()>;

/// Asks for the password of `archive` until it is right, and gives it to
/// `archives`. Returns whether that happened. It is tried on a thread, as
/// the archive may be on a slow drive. Runs a modal loop: hold no borrows.
pub fn unlock(owner: HWND, archives: &Arc<Archives>, archive: &Path, locked: Locked) -> bool {
    let trying: RefCell<Option<Receiver<Checked>>> = RefCell::new(None);
    let done = Cell::new(false);
    let build = |dialog: HWND| {
        let name = archive.file_name().unwrap_or_default().to_string_lossy();
        build(dialog, &name, "&Password of this archive:", LONGEST);
        if locked.wrong {
            say(dialog, WRONG);
        }
    };
    let ready = |dialog: HWND| {
        if done.get() {
            return true;
        }
        let password = get_text(item(dialog, ID_PASSWORD));
        if password.is_empty() || trying.borrow().is_some() {
            return false;
        }
        let (sender, receiver) = channel();
        let (archives, path) = (archives.clone(), archive.to_path_buf());
        let started = std::thread::Builder::new()
            .name("password".to_owned())
            .spawn(move || {
                // Nobody listens after Cancel.
                let _ = sender.send(archives.unlock(&path, &password));
            });
        match started {
            Ok(_) => {
                say(dialog, "Trying the password\u{2026}");
                allow(dialog, false);
                trying.replace(Some(receiver));
            }
            Err(error) => say(dialog, &error.to_string()),
        }
        false
    };
    let on = |dialog: HWND, event: Event| match event {
        Event::Command(ID_SHOW) => show_or_hide(dialog),
        Event::Tick => {
            let result = match trying.borrow().as_ref().map(Receiver::try_recv) {
                None | Some(Err(TryRecvError::Empty)) => return,
                Some(Err(TryRecvError::Disconnected)) => {
                    Err(std::io::Error::other("The password could not be tried."))
                }
                Some(Ok(result)) => result,
            };
            trying.take();
            match result {
                Ok(()) => {
                    done.set(true);
                    let ok = WPARAM(ID_OK.into());
                    // SAFETY: presses OK of this live dialog once more.
                    let _ = unsafe { PostMessageW(Some(dialog), WM_COMMAND, ok, LPARAM(0)) };
                }
                Err(error) => {
                    allow(dialog, true);
                    match Locked::of(&error) {
                        Some(_) => say(dialog, WRONG),
                        None => {
                            say(dialog, "");
                            dialogs::warn(dialog, ferrum_core::APP_NAME, &error.to_string());
                        }
                    }
                    select(dialog);
                }
            }
        }
        _ => {}
    };
    let dialog = Dialog {
        title: "Password",
        build: &build,
        on: &on,
        ready: &ready,
        leave: &|_| true,
    };
    dialogs::run(owner, (256, 92), &dialog) && done.get()
}

/// Asks for something secret that `question` names. `None` after Cancel. Runs
/// a modal loop: hold no borrows.
pub fn ask(owner: HWND, server: &str, question: &str, wrong: bool) -> Option<String> {
    let typed = RefCell::new(String::new());
    let build = |dialog: HWND| {
        build(dialog, server, question, LONGEST_FOR_SERVER);
        if wrong {
            say(dialog, WRONG);
        }
    };
    let ready = |dialog: HWND| {
        typed.replace(get_text(item(dialog, ID_PASSWORD)));
        true
    };
    let on = |dialog: HWND, event: Event| {
        if let Event::Command(ID_SHOW) = event {
            show_or_hide(dialog);
        }
    };
    let dialog = Dialog {
        title: "Sign in",
        build: &build,
        on: &on,
        ready: &ready,
        leave: &|_| true,
    };
    dialogs::run(owner, (256, 92), &dialog).then(|| typed.take())
}

fn show_or_hide(dialog: HWND) {
    let shown = checked(item(dialog, ID_SHOW));
    let dot = if shown { 0 } else { DOT };
    let edit = item(dialog, ID_PASSWORD);
    // SAFETY: plain values for a live child.
    unsafe { SendMessageW(edit, EM_SETPASSWORDCHAR, Some(WPARAM(dot)), None) };
    select(dialog);
}

const WRONG: &str = "This password is wrong. Please try again.";

fn build(dialog: HWND, name: &str, label: &str, longest: usize) {
    let plain = SS_NOPREFIX | SS_ENDELLIPSIS;
    child(dialog, WC_STATICW, name, plain, 0, [7, 7, 242, 9]);
    child(
        dialog,
        WC_STATICW,
        label,
        SS_ENDELLIPSIS,
        0,
        [7, 21, 242, 9],
    );
    let tab = WS_TABSTOP.0;
    let style = tab | (ES_AUTOHSCROLL | ES_PASSWORD) as u32;
    let place = [7, 32, 242, 14];
    child(dialog, WC_EDITW, "", style, ID_PASSWORD, place);
    let limit = Some(WPARAM(longest));
    // SAFETY: plain values for a live child.
    unsafe {
        let edit = item(dialog, ID_PASSWORD);
        SendMessageW(edit, EM_SETLIMITTEXT, limit, None);
        SendMessageW(edit, EM_SETPASSWORDCHAR, Some(WPARAM(DOT)), None);
    }
    let style = tab | BS_AUTOCHECKBOX;
    let place = [7, 51, 120, 11];
    child(dialog, WC_BUTTONW, "&Show it", style, ID_SHOW, place);
    child(dialog, WC_STATICW, "", 0, ID_STATE, [7, 74, 122, 16]);
    let default = tab | BS_DEFPUSHBUTTON;
    let place = [133, 71, 56, 14];
    child(dialog, WC_BUTTONW, "OK", default, ID_OK, place);
    let place = [193, 71, 56, 14];
    child(dialog, WC_BUTTONW, "Cancel", tab, ID_CANCEL, place);
    select(dialog);
}

fn say(dialog: HWND, text: &str) {
    // SAFETY: changes the text of a live child.
    let _ = unsafe { SetWindowTextW(item(dialog, ID_STATE), &HSTRING::from(text)) };
}

fn allow(dialog: HWND, on: bool) {
    // SAFETY: changes live children; Cancel stays, and gets the focus that a
    // disabled control would lose.
    unsafe {
        if !on {
            let _ = SetFocus(Some(item(dialog, ID_CANCEL)));
        }
        for id in [ID_PASSWORD, ID_OK] {
            let _ = EnableWindow(item(dialog, id), on);
        }
    }
}

/// Goes to the field and selects what is in it.
fn select(dialog: HWND) {
    let edit = item(dialog, ID_PASSWORD);
    // SAFETY: plain values for a live child.
    unsafe {
        let _ = SetFocus(Some(edit));
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }
}
