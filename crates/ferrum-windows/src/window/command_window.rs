//! The window that runs commands on a server or in a container and shows what
//! they say.

use std::cell::{Cell, RefCell};
use std::path::Path;

use ferrum_core::remote::device;
use ferrum_core::remote::servers;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::UI::Controls::{
    EM_REPLACESEL, EM_SETLIMITTEXT, EM_SETSEL, WC_BUTTONW, WC_EDITW, WC_STATICW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, SendMessageW, SetWindowTextW,
    WM_SETFONT, WS_HSCROLL, WS_TABSTOP, WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::remote::ssh::{self, Running, Said};
use crate::ui::dialogs::{self, Dialog, Event, Weight, child, item};
use crate::window::find::get_text;

const BS_DEFPUSHBUTTON: u32 = 0x0001;
const SS_NOPREFIX: u32 = 0x0080;
const SS_ENDELLIPSIS: u32 = 0x4000;
/// "Send": it does not close the window.
const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_COMMAND: u16 = 101;
const ID_OUTPUT: u16 = 102;
const ID_STATUS: u16 = 103;
const ID_STOP: u16 = 104;

/// How much is shown; a field gets slow with more.
const MOST: usize = 2 * 1024 * 1024;

thread_local! {
    /// The last command. Not saved: it may have a password in it.
    static LAST: RefCell<String> = const { RefCell::new(String::new()) };
}

/// The command that runs, and what it said so far.
struct Current {
    running: Running,
    /// The beginning of a character whose end has not come yet.
    half: Vec<u8>,
    shown: usize,
    /// The last piece ended with a carriage return.
    returned: bool,
}

/// Runs a modal loop: hold no borrows.
pub fn open(owner: HWND, folder: &Path) {
    let current: RefCell<Option<Current>> = RefCell::new(None);
    let font = Cell::new(None);
    let build = |dialog: HWND| {
        build(dialog, folder);
        let (fixed, ..) = crate::view::viewer::fixed_font(dialog);
        let look = Some(WPARAM(fixed.0 as usize));
        // SAFETY: a font that lives until the window is gone.
        unsafe { SendMessageW(item(dialog, ID_OUTPUT), WM_SETFONT, look, None) };
        font.set(Some(fixed));
    };
    let finish = |dialog: HWND, status: &str| {
        current.replace(None);
        set(dialog, ID_STATUS, status);
        enable(dialog, false);
    };
    let ready = |dialog: HWND| {
        let command = get_text(item(dialog, ID_COMMAND));
        // Enter in the field also comes while one runs.
        if command.trim().is_empty() || current.borrow().is_some() {
            return false;
        }
        LAST.set(command.clone());
        set(dialog, ID_OUTPUT, "");
        match ssh::run(folder, &command) {
            Ok(running) => {
                current.replace(Some(Current {
                    running,
                    half: Vec::new(),
                    shown: 0,
                    returned: false,
                }));
                set(dialog, ID_STATUS, "Running\u{2026}");
                enable(dialog, true);
            }
            Err(error) => set(dialog, ID_STATUS, &format!("Not sent: {error}")),
        }
        false
    };
    let leave = |dialog: HWND| {
        let text = "The command is still running. Close anyway?\n\nThis ends the connection. The \
                    command may go on running there.";
        let runs = current.borrow().is_some();
        !runs || dialogs::ask(dialog, ferrum_core::APP_NAME, text, Weight::Careful)
    };
    let on = |dialog: HWND, event: Event| match event {
        Event::Command(ID_STOP) if current.borrow().is_some() => {
            finish(dialog, "Stopped. The command may still be running there.");
        }
        Event::Tick => {
            let mut text = String::new();
            let mut end = None;
            if let Some(current) = &mut *current.borrow_mut() {
                // Not all at once if there is much: the window has to live.
                for _ in 0..64 {
                    match current.running.said.try_recv() {
                        Ok(Said::Text(piece)) => text.push_str(&current.take(&piece)),
                        Ok(Said::End(result)) => {
                            end = Some(result);
                            break;
                        }
                        Err(_) => break,
                    }
                }
            }
            if !text.is_empty() {
                append(item(dialog, ID_OUTPUT), &text);
            }
            match end {
                Some(Ok(Some(0))) => finish(dialog, "Done."),
                Some(Ok(Some(code))) => finish(dialog, &format!("Ended with code {code}.")),
                Some(Ok(None)) => finish(dialog, "Stopped."),
                Some(Err(error)) => finish(dialog, &format!("Not sent: {error}")),
                None => {}
            }
        }
        _ => {}
    };
    let dialog = Dialog {
        title: "Send command",
        build: &build,
        on: &on,
        ready: &ready,
        leave: &leave,
    };
    dialogs::run(owner, (420, 260), &dialog);
    if let Some(font) = font.get() {
        // SAFETY: made above, and its window is gone.
        let _ = unsafe { DeleteObject(font.into()) };
    }
}

impl Current {
    /// What to show of the next piece.
    fn take(&mut self, piece: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.half);
        bytes.extend_from_slice(piece);
        if let Err(error) = std::str::from_utf8(&bytes)
            && error.error_len().is_none()
        {
            self.half = bytes.split_off(error.valid_up_to());
        }
        if self.shown >= MOST {
            return String::new();
        }
        let text = lines(&String::from_utf8_lossy(&bytes), &mut self.returned);
        self.shown += text.len();
        match self.shown >= MOST {
            true => text + "\r\n\r\nThere is more, which is not shown.\r\n",
            false => text,
        }
    }
}

/// With line ends as fields need them. A return alone, with which programs
/// write over a line, becomes a new line.
fn lines(text: &str, returned: &mut bool) -> String {
    let mut shown = String::with_capacity(text.len() + text.len() / 16);
    for c in text.chars() {
        match c {
            '\n' if *returned => {}
            '\r' | '\n' => shown.push_str("\r\n"),
            // It would end the text.
            '\0' => shown.push(' '),
            c => shown.push(c),
        }
        *returned = c == '\r';
    }
    shown
}

fn set(dialog: HWND, id: u16, text: &str) {
    // SAFETY: changes the text of a live child.
    let _ = unsafe { SetWindowTextW(item(dialog, id), &HSTRING::from(text)) };
}

fn append(output: HWND, text: &str) {
    let text = HSTRING::from(text);
    let end = Some(WPARAM(usize::MAX >> 1));
    // SAFETY: plain values, and a string that outlives the call.
    unsafe {
        SendMessageW(output, EM_SETSEL, end, Some(LPARAM(isize::MAX)));
        let text = Some(LPARAM(text.as_ptr() as isize));
        SendMessageW(output, EM_REPLACESEL, Some(WPARAM(0)), text);
    }
}

fn enable(dialog: HWND, runs: bool) {
    // SAFETY: changes live children. The focus leaves a button before that is
    // off.
    unsafe {
        let _ = SetFocus(Some(item(dialog, ID_COMMAND)));
        let _ = EnableWindow(item(dialog, ID_OK), !runs);
        let _ = EnableWindow(item(dialog, ID_STOP), runs);
    }
}

fn build(dialog: HWND, folder: &Path) {
    let tab = WS_TABSTOP.0;
    let name = device::name_of(folder).unwrap_or_default();
    let there = match ssh::runs_in(folder) {
        true => String::from_utf8_lossy(&servers::remote_path(folder)).into_owned(),
        false => "the home folder".to_owned(),
    };
    let who = if device::is_as_root(folder) {
        " as root"
    } else {
        ""
    };
    let label = format!("Command for {name}{who}, runs in {there}:");
    let plain = SS_NOPREFIX | SS_ENDELLIPSIS;
    child(dialog, WC_STATICW, &label, plain, 0, [7, 7, 406, 9]);
    let style = tab | ES_AUTOHSCROLL as u32;
    child(dialog, WC_EDITW, "", style, ID_COMMAND, [7, 18, 286, 14]);
    let style = tab | BS_DEFPUSHBUTTON;
    child(dialog, WC_BUTTONW, "&Send", style, ID_OK, [297, 18, 56, 14]);
    child(dialog, WC_BUTTONW, "S&top", tab, ID_STOP, [357, 18, 56, 14]);
    let look = ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL;
    let style = tab | look as u32 | WS_VSCROLL.0 | WS_HSCROLL.0;
    child(dialog, WC_EDITW, "", style, ID_OUTPUT, [7, 38, 406, 197]);
    let status = "The command gets no input and no terminal. For more use \"Open terminal here\".";
    child(
        dialog,
        WC_STATICW,
        status,
        plain,
        ID_STATUS,
        [7, 242, 340, 9],
    );
    child(
        dialog,
        WC_BUTTONW,
        "Close",
        tab,
        ID_CANCEL,
        [357, 239, 56, 14],
    );
    crate::ui::accessible::name(item(dialog, ID_COMMAND), &label);
    crate::ui::accessible::name(item(dialog, ID_OUTPUT), "Output");
    let last = LAST.with_borrow(Clone::clone);
    set(dialog, ID_COMMAND, &last);
    enable(dialog, false);
    let all = Some(LPARAM(-1));
    // SAFETY: plain values for live children.
    unsafe {
        SendMessageW(item(dialog, ID_COMMAND), EM_SETSEL, Some(WPARAM(0)), all);
        SendMessageW(
            item(dialog, ID_OUTPUT),
            EM_SETLIMITTEXT,
            Some(WPARAM(0)),
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_gets_line_ends_of_windows() {
        let mut returned = false;
        assert_eq!(lines("a\nb\r", &mut returned), "a\r\nb\r\n");
        // The other half of the same line end.
        assert_eq!(lines("\nc\0\n\n", &mut returned), "c \r\n\r\n");
        assert_eq!(lines("10%\r20%\r\n", &mut returned), "10%\r\n20%\r\n");
    }
}
