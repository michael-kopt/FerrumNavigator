//! The window that asks for the name of a new folder, with the names typed
//! before and a menu of placeholders.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    EM_GETSEL, EM_REPLACESEL, EM_SETSEL, WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_STATICW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CBS_AUTOHSCROLL, CBS_DROPDOWN, ES_AUTOHSCROLL, SendMessageW, SetWindowTextW,
    WS_TABSTOP, WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::ui::dialogs::{self, Dialog, Event, MenuItem, child, edit_of, item};
use crate::window::find::get_text;
use crate::window::multi_rename::OTHERS;

const BS_DEFPUSHBUTTON: u32 = 0x0001;
const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_LABEL: u16 = 100;
const ID_NAME: u16 = 101;
const ID_PLACEHOLDERS: u16 = 102;

/// What the menu has above those of the multi-rename window.
const FIRST: [(&str, &str); 4] = [
    ("[N]", "Name"),
    ("<1-10>[C]", "Counter: makes ten folders"),
    ("[YMD]", "Date"),
    ("[hms]", "Time"),
];

/// Asks for the name of a new file. `check` is as below.
pub fn ask_file<T>(owner: HWND, check: &dyn Fn(&str) -> Result<T, String>) -> Option<T> {
    let answer = RefCell::new(None);
    let build = |dialog: HWND| {
        child(
            dialog,
            WC_STATICW,
            "&New file:",
            0,
            ID_LABEL,
            [7, 7, 262, 9],
        );
        let style = WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
        child(dialog, WC_EDITW, "", style, ID_NAME, [7, 20, 262, 14]);
        buttons(dialog);
        // SAFETY: goes to a live child.
        let _ = unsafe { SetFocus(Some(item(dialog, ID_NAME))) };
    };
    let ready = |dialog: HWND| match check(&get_text(item(dialog, ID_NAME))) {
        Ok(made) => {
            answer.replace(Some(made));
            true
        }
        Err(why) => {
            dialogs::warn(dialog, ferrum_core::APP_NAME, &why);
            // SAFETY: goes to a live child.
            let _ = unsafe { SetFocus(Some(item(dialog, ID_NAME))) };
            false
        }
    };
    let dialog = Dialog {
        title: "New file",
        build: &build,
        on: &|_, _| {},
        ready: &ready,
        leave: &|_| true,
    };
    let ok = dialogs::run(owner, (276, 64), &dialog);
    answer.take().filter(|_| ok)
}

/// Asks for a name, offering `name` and what was `typed` before. The window
/// stays until `check` accepts what is typed. Returns that, and what `check`
/// made of it. Runs a modal loop: hold no borrows.
pub fn ask<T>(
    owner: HWND,
    name: &str,
    typed: &[String],
    check: &dyn Fn(&str) -> Result<T, String>,
) -> Option<(String, T)> {
    let answer: RefCell<Option<(String, T)>> = RefCell::new(None);
    // Where the menu inserts: what was selected while the field had the
    // focus.
    let selected = Cell::new((0u32, u32::MAX));
    let build = |dialog: HWND| {
        build(dialog, typed);
        // SAFETY: changes the text of a live child.
        let _ = unsafe { SetWindowTextW(item(dialog, ID_NAME), &HSTRING::from(name)) };
        select(dialog, 0, -1);
    };
    let on = |dialog: HWND, event: Event| {
        if matches!(event, Event::Command(ID_PLACEHOLDERS)) {
            offer(dialog, selected.get());
        }
        let edit = edit_of(item(dialog, ID_NAME));
        // SAFETY: asks a live control, with out-parameters that outlive the
        // call.
        unsafe {
            if GetFocus() == edit {
                let (mut from, mut to) = (0u32, 0u32);
                let first = WPARAM((&raw mut from) as usize);
                let last = LPARAM((&raw mut to) as isize);
                SendMessageW(edit, EM_GETSEL, Some(first), Some(last));
                selected.set((from, to));
            }
        }
    };
    let ready = |dialog: HWND| {
        let text = get_text(item(dialog, ID_NAME));
        match check(&text) {
            Ok(made) => {
                answer.replace(Some((text.trim().to_owned(), made)));
                true
            }
            Err(why) => {
                dialogs::warn(dialog, ferrum_core::APP_NAME, &why);
                select(dialog, 0, -1);
                false
            }
        }
    };
    let dialog = Dialog {
        title: "New folder",
        build: &build,
        on: &on,
        ready: &ready,
        leave: &|_| true,
    };
    let ok = dialogs::run(owner, (276, 64), &dialog);
    answer.take().filter(|_| ok)
}

fn build(dialog: HWND, typed: &[String]) {
    let label = "&New folder (directory):";
    child(dialog, WC_STATICW, label, 0, ID_LABEL, [7, 7, 262, 9]);
    let style = WS_TABSTOP.0 | WS_VSCROLL.0 | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32;
    let place = [7, 20, 240, 150];
    child(dialog, WC_COMBOBOXW, "", style, ID_NAME, place);
    for text in typed {
        let text = HSTRING::from(text);
        let text = LPARAM(text.as_ptr() as isize);
        // SAFETY: the string outlives the call to the live control, which
        // copies it.
        unsafe { SendMessageW(item(dialog, ID_NAME), CB_ADDSTRING, None, Some(text)) };
    }
    let tab = WS_TABSTOP.0;
    let place = [250, 19, 19, 15];
    child(dialog, WC_BUTTONW, "&+", tab, ID_PLACEHOLDERS, place);
    crate::ui::accessible::name(item(dialog, ID_PLACEHOLDERS), "Placeholders");
    buttons(dialog);
}

fn buttons(dialog: HWND) {
    let tab = WS_TABSTOP.0;
    let default = tab | BS_DEFPUSHBUTTON;
    let place = [153, 43, 56, 14];
    child(dialog, WC_BUTTONW, "OK", default, ID_OK, place);
    let place = [213, 43, 56, 14];
    child(dialog, WC_BUTTONW, "Cancel", tab, ID_CANCEL, place);
}

/// Goes to the field and selects characters in it.
fn select(dialog: HWND, from: usize, to: isize) {
    let edit = edit_of(item(dialog, ID_NAME));
    // SAFETY: plain values for live children.
    unsafe {
        let _ = SetFocus(Some(edit));
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(from)), Some(LPARAM(to)));
    }
}

/// The menu under the button +; what is chosen replaces the selected text.
fn offer(dialog: HWND, (from, to): (u32, u32)) {
    let all: Vec<_> = FIRST.iter().chain(&OTHERS).collect();
    let lines: Vec<String> = all
        .iter()
        .map(|(sign, what)| format!("{sign}\t{what}"))
        .collect();
    let mut menu: Vec<MenuItem> = lines.iter().map(|line| MenuItem::Item(line)).collect();
    menu.insert(FIRST.len(), MenuItem::Line);
    let chosen = dialogs::menu_below(dialog, item(dialog, ID_PLACEHOLDERS), &menu);
    let length = get_text(item(dialog, ID_NAME)).encode_utf16().count() as u32;
    let (from, to) = (from.min(length), to.min(length));
    select(dialog, from as usize, to as isize);
    // The line counts as well.
    let sign = chosen.map(|at| all[at - usize::from(at > FIRST.len())].0);
    if let Some(sign) = sign {
        let edit = edit_of(item(dialog, ID_NAME));
        let sign = HSTRING::from(sign);
        let text = LPARAM(sign.as_ptr() as isize);
        // SAFETY: the string outlives the call to the live control.
        unsafe { SendMessageW(edit, EM_REPLACESEL, Some(WPARAM(1)), Some(text)) };
    }
}
