//! The window with the properties of files on a server: who has them, and who
//! may do what with them.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use ferrum_core::panel::entry::Rights;
use ferrum_core::remote::device::{self, Modes};
use ferrum_core::remote::servers;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    EM_SETLIMITTEXT, WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_STATICW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CBS_AUTOHSCROLL, CBS_DROPDOWN, ES_AUTOHSCROLL, SendMessageW, SetWindowTextW,
    WS_TABSTOP, WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::ui::dialogs::{self, Dialog, Event, child, item};
use crate::window::find::{checked, get_text};

const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_AUTO3STATE: u32 = 0x0006;
const SS_NOPREFIX: u32 = 0x0080;
const SS_ENDELLIPSIS: u32 = 0x4000;
const SS_PATHELLIPSIS: u32 = 0x8000;
const SS_ETCHEDHORZ: u32 = 0x0010;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_OCTAL: u16 = 101;
const ID_BELOW: u16 = 102;
const ID_USER: u16 = 103;
const ID_GROUP: u16 = 104;
/// The boxes, in the order of [`BITS`].
const ID_BIT: u16 = 110;

const BITS: [u32; 12] = [
    0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001, 0o4000, 0o2000, 0o1000,
];
const ALL: u32 = 0o7777;

/// Which bits all items have, and which only some.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct State {
    on: u32,
    mixed: u32,
}

impl State {
    fn of(modes: &[u32]) -> Self {
        let all = modes.iter().fold(ALL, |all, mode| all & mode);
        let any = modes.iter().fold(0, |any, mode| any | mode) & ALL;
        Self {
            on: all,
            mixed: any & !all,
        }
    }

    /// Four digits. Nothing where the items differ.
    fn octal(self) -> String {
        match self.mixed {
            0 => format!("{:04o}", self.on),
            _ => String::new(),
        }
    }

    fn changes(self) -> Modes {
        Modes {
            on: self.on,
            off: ALL & !self.on & !self.mixed,
            ..Modes::default()
        }
    }
}

fn parse(octal: &str) -> Option<u32> {
    let octal = octal.trim();
    let digits = octal.bytes().all(|b| matches!(b, b'0'..=b'7'));
    let mode = u32::from_str_radix(octal, 8).ok()?;
    (digits && matches!(octal.len(), 3 | 4)).then_some(mode)
}

/// Names and numbers of users or groups.
type Accounts = Vec<(String, u32)>;

/// What the window tells about the items.
#[derive(Debug)]
pub struct About<'a> {
    /// Their names.
    pub what: &'a str,
    pub location: &'a str,
    pub size: &'a str,
    pub modified: &'a str,
    pub rights: &'a [Rights],
    /// Some are folders.
    pub folders: bool,
    /// Where they are, to ask who the users there are.
    pub folder: &'a Path,
}

/// Shows the properties of items on a server. Returns what to change, and
/// whether also below the folders among them. Runs a modal loop: hold no
/// borrows.
pub fn open(owner: HWND, about: &About) -> Option<(Modes, bool)> {
    let modes: Vec<u32> = about.rights.iter().map(mode_of).collect();
    let before = State::of(&modes);
    let owners = [
        common(about.rights, |r| &r.user),
        common(about.rights, |r| &r.group),
    ];
    let known: RefCell<Option<[Accounts; 2]>> = RefCell::new(None);
    let asked = RefCell::new(Some(ask_accounts(about.folder.to_path_buf())));
    let answer = Cell::new(None);
    let build = |dialog: HWND| build(dialog, about, &owners, before);
    let on = |dialog: HWND, event: Event| match event {
        Event::Command(ID_OCTAL) => {
            if let Some(mode) = parse(&get_text(item(dialog, ID_OCTAL)))
                && read(dialog) != (State { on: mode, mixed: 0 })
            {
                show(dialog, State { on: mode, mixed: 0 });
            }
        }
        Event::Command(id) if (ID_BIT..ID_BIT + BITS.len() as u16).contains(&id) => {
            set(item(dialog, ID_OCTAL), &read(dialog).octal());
        }
        Event::Tick => {
            let said = asked.borrow().as_ref().map(Receiver::try_recv);
            let Some(Ok(accounts)) = said else {
                return;
            };
            asked.replace(None);
            for (id, accounts) in [ID_USER, ID_GROUP].into_iter().zip(&accounts) {
                offer(item(dialog, id), accounts);
            }
            known.replace(Some(accounts));
        }
        _ => {}
    };
    let ready = |dialog: HWND| {
        let refuse = |text: &str, id: u16| {
            dialogs::warn(dialog, ferrum_core::APP_NAME, text);
            // SAFETY: goes to a live child.
            let _ = unsafe { SetFocus(Some(item(dialog, id))) };
            false
        };
        let typed = get_text(item(dialog, ID_OCTAL));
        if parse(&typed).is_none() && (!typed.trim().is_empty() || read(dialog).mixed == 0) {
            let text = "Type three or four digits from 0 to 7, such as 644 or 0755.";
            return refuse(text, ID_OCTAL);
        }
        let known = known.borrow();
        let mut ids = [None; 2];
        let words = [("user", ID_USER), ("group", ID_GROUP)];
        for (at, (word, id)) in words.into_iter().enumerate() {
            let typed = get_text(item(dialog, id));
            let typed = typed.trim();
            if typed.is_empty() || typed == owners[at] {
                continue;
            }
            match id_of(typed, known.as_ref().map(|known| &known[at]), word) {
                Ok(id) => ids[at] = Some(id),
                Err(text) => return refuse(&text, id),
            }
        }
        let below = about.folders && checked(item(dialog, ID_BELOW));
        let state = read(dialog);
        let [user, group] = ids;
        let owned = user.is_some() || group.is_some();
        // With a new owner for all that is inside, nothing there gets the
        // permissions of the folder unless those were changed as well.
        let modes = match state == before && (owned || !below) {
            true => Modes::default(),
            false => state.changes(),
        };
        answer.set(Some((
            Modes {
                user,
                group,
                ..modes
            },
            below,
        )));
        true
    };
    let dialog = Dialog {
        title: "Properties",
        build: &build,
        on: &on,
        ready: &ready,
        leave: &|_| true,
    };
    dialogs::run(owner, SIZE, &dialog)
        .then(|| answer.get())
        .flatten()
        .filter(|(modes, _)| *modes != Modes::default())
}

/// Reads the users and groups on a thread. Empty where there are none, as on
/// Windows.
fn ask_accounts(folder: PathBuf) -> Receiver<[Accounts; 2]> {
    /// More than any computer has.
    const MOST: u64 = 4 << 20;
    let (tell, said) = channel();
    let _ = std::thread::Builder::new()
        .name("accounts".to_owned())
        .spawn(move || {
            let etc = device::root_of(&folder).join("etc");
            let read = |name: &str| {
                let file = device::read_whole(&etc.join(name), MOST, &|| true);
                servers::accounts(&file.unwrap_or_default())
            };
            let _ = tell.send([read("passwd"), read("group")]);
        });
    said
}

/// The number of a user or group: the name counts first, as it may consist of
/// digits.
fn id_of(typed: &str, known: Option<&Accounts>, word: &str) -> Result<u32, String> {
    let known = known.map(Vec::as_slice).unwrap_or_default();
    if let Some((_, id)) = known.iter().find(|(name, _)| name == typed) {
        return Ok(*id);
    }
    let digits = typed.bytes().all(|b| b.is_ascii_digit());
    if let Some(id) = typed.parse().ok().filter(|_| digits) {
        return Ok(id);
    }
    Err(match known.is_empty() {
        true => format!(
            "The names of the {word}s cannot be read on this server. Type the number of the \
             {word} instead of \"{typed}\"."
        ),
        false => format!(
            "This server does not list a {word} called \"{typed}\". Choose one from the list, \
             or type its number."
        ),
    })
}

/// What all have; empty when they differ.
fn common<'a>(rights: &'a [Rights], of: impl Fn(&'a Rights) -> &'a String) -> &'a str {
    let mut names = rights.iter().map(of);
    match names.next() {
        Some(first) if names.all(|next| next == first) => first,
        _ => "",
    }
}

fn offer(list: HWND, accounts: &[(String, u32)]) {
    for (name, _) in accounts {
        let name = HSTRING::from(name);
        let text = LPARAM(name.as_ptr() as isize);
        // SAFETY: the string outlives the call to the live control, which
        // copies it.
        unsafe { SendMessageW(list, CB_ADDSTRING, None, Some(text)) };
    }
}

/// Of what a link leads to: the link has none.
fn mode_of(rights: &Rights) -> u32 {
    match rights.there {
        0 => rights.mode,
        there => there,
    }
}

/// Of the window, in dialog units.
const SIZE: (i16, i16) = (262, 236);

fn build(dialog: HWND, about: &About, owners: &[&str; 2], state: State) {
    let what = about.what.lines().next().unwrap_or_default();
    let plain = SS_NOPREFIX | SS_ENDELLIPSIS;
    let path = SS_NOPREFIX | SS_PATHELLIPSIS;
    child(dialog, WC_STATICW, what, plain, 0, [7, 7, 248, 9]);
    let line = |y: i32| child(dialog, WC_STATICW, "", SS_ETCHEDHORZ, 0, [7, y, 248, 1]);
    line(20);
    let lines = [
        ("Location:", about.location, path),
        ("Size:", about.size, plain),
        ("Changed:", about.modified, plain),
    ];
    for (row, (label, text, look)) in lines.into_iter().enumerate() {
        let y = 25 + 11 * row as i32;
        child(dialog, WC_STATICW, label, 0, 0, [7, y, 50, 9]);
        child(dialog, WC_STATICW, text, look, 0, [60, y, 195, 9]);
    }
    line(61);
    let tab = WS_TABSTOP.0;
    let look = tab | WS_VSCROLL.0 | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32;
    let fields = [("O&wner:", ID_USER), ("&Group:", ID_GROUP)];
    for (row, (label, id)) in fields.into_iter().enumerate() {
        let y = 66 + 17 * row as i32;
        child(dialog, WC_STATICW, label, 0, 0, [7, y + 2, 50, 9]);
        child(dialog, WC_COMBOBOXW, "", look, id, [60, y, 130, 160]);
        set(item(dialog, id), owners[row]);
        crate::ui::accessible::name(item(dialog, id), &label.replace(['&', ':'], ""));
    }
    line(103);
    let style = tab
        | match state.mixed {
            0 => BS_AUTOCHECKBOX,
            _ => BS_AUTO3STATE,
        };
    child(dialog, WC_STATICW, "Permissions:", 0, 0, [7, 109, 50, 9]);
    // The bit of each box, by its place.
    let rows = [
        ("Owner", [0, 1, 2, 9], "Set UID"),
        ("Group", [3, 4, 5, 10], "Set GID"),
        ("Others", [6, 7, 8, 11], "Sticky bit"),
    ];
    for (row, (label, bits, special)) in rows.into_iter().enumerate() {
        let y = 108 + 13 * row as i32;
        child(dialog, WC_STATICW, label, 0, 0, [60, y + 1, 34, 9]);
        let boxes = [
            ("R", "Read", 96, 24),
            ("W", "Write", 122, 24),
            ("X", "Execute", 148, 24),
            (special, special, 180, 70),
        ];
        for (bit, (text, name, x, width)) in bits.into_iter().zip(boxes) {
            let id = ID_BIT + bit;
            child(dialog, WC_BUTTONW, text, style, id, [x, y, width, 11]);
            crate::ui::accessible::name(item(dialog, id), &format!("{label}: {name}"));
        }
    }
    child(dialog, WC_STATICW, "O&ctal:", 0, 0, [60, 151, 34, 9]);
    let look = tab | ES_AUTOHSCROLL as u32;
    child(dialog, WC_EDITW, "", look, ID_OCTAL, [96, 149, 40, 14]);
    let look = tab | BS_AUTOCHECKBOX;
    let text = "&Also everything inside the folders";
    child(dialog, WC_BUTTONW, text, look, ID_BELOW, [7, 170, 248, 11]);
    let text = "Inside, X is only given to folders and to files that can be run already, and the \
                special ones stay as they are.";
    child(dialog, WC_STATICW, text, 0, 0, [17, 182, 238, 18]);
    line(207);
    let look = tab | BS_DEFPUSHBUTTON;
    child(dialog, WC_BUTTONW, "OK", look, ID_OK, [139, 215, 56, 14]);
    let place = [199, 215, 56, 14];
    child(dialog, WC_BUTTONW, "Cancel", tab, ID_CANCEL, place);
    show(dialog, state);
    set(item(dialog, ID_OCTAL), &state.octal());
    // SAFETY: plain values for live children.
    unsafe {
        let _ = EnableWindow(item(dialog, ID_BELOW), about.folders);
        let octal = item(dialog, ID_OCTAL);
        SendMessageW(octal, EM_SETLIMITTEXT, Some(WPARAM(4)), None);
        let _ = SetFocus(Some(item(dialog, ID_USER)));
    }
}

fn set(field: HWND, text: &str) {
    if get_text(field) != text {
        // SAFETY: changes the text of a live child.
        let _ = unsafe { SetWindowTextW(field, &HSTRING::from(text)) };
    }
}

fn show(dialog: HWND, state: State) {
    for (id, bit) in (ID_BIT..).zip(BITS) {
        let check = match (state.mixed & bit != 0, state.on & bit != 0) {
            (true, _) => 2,
            (false, on) => usize::from(on),
        };
        let look = Some(WPARAM(check));
        // SAFETY: a plain value for a live child.
        unsafe { SendMessageW(item(dialog, id), BM_SETCHECK, look, Some(LPARAM(0))) };
    }
}

fn read(dialog: HWND) -> State {
    let mut state = State { on: 0, mixed: 0 };
    for (id, bit) in (ID_BIT..).zip(BITS) {
        // SAFETY: asks a live child.
        match unsafe { SendMessageW(item(dialog, id), BM_GETCHECK, None, None) }.0 {
            1 => state.on |= bit,
            2 => state.mixed |= bit,
            _ => {}
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_is_found_by_name_or_number() {
        let known = vec![("root".to_owned(), 0), ("7".to_owned(), 1007)];
        let id = |typed, known| id_of(typed, known, "user");
        assert_eq!(id("root", Some(&known)), Ok(0));
        assert_eq!(id("7", Some(&known)), Ok(1007));
        assert_eq!(id("1026", Some(&known)), Ok(1026));
        assert!(
            id("Root", Some(&known))
                .unwrap_err()
                .contains("from the list")
        );
        for typed in ["root", "+1", "99999999999"] {
            assert!(id(typed, None).unwrap_err().contains("number of the"));
        }
    }

    #[test]
    fn only_what_was_chosen_changes() {
        let state = State::of(&[0o100_644, 0o100_755]);
        assert_eq!((state.on, state.mixed), (0o644, 0o111));
        assert_eq!(state.octal(), "");
        let modes = state.changes();
        assert_eq!((modes.apply(0o644), modes.apply(0o755)), (0o644, 0o755));
        let state = State::of(&[0o104_711]);
        assert_eq!(state.octal(), "4711");
        assert_eq!(State::of(&[0o40]).octal(), "0040");
        assert_eq!(state.changes().apply(0o666), 0o4711);
        assert_eq!(parse("0644"), Some(0o644));
        for wrong in ["", "64", "648", "+64", "06440"] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
    }
}
