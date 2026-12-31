//! The servers and containers that the user is signed in to, and leaving them.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use ferrum_core::remote::device;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{WC_BUTTONW, WC_LISTBOXW, WC_STATICW};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    LB_ADDSTRING, LB_GETSEL, LB_SETSEL, LBS_MULTIPLESEL, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY,
    SendMessageW, WS_BORDER, WS_TABSTOP, WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::remote::containers;
use crate::remote::dav;
use crate::remote::s3;
use crate::remote::shells;
use crate::remote::ssh;
use crate::ui::dialogs::{self, Dialog, Event, child, item};

/// Their addresses: servers by name, then containers.
pub fn all() -> Vec<PathBuf> {
    let mut servers = ssh::connected();
    servers.extend(dav::connected());
    servers.extend(s3::connected());
    let by_name = |root: &PathBuf| {
        let name = device::name_of(root).unwrap_or_default().to_lowercase();
        (name, device::is_as_root(root))
    };
    servers.sort_by_key(by_name);
    // Those are kept in lower case, but for the name of the container.
    let names: Vec<String> = servers
        .iter()
        .filter_map(|root| device::name_of(root))
        .collect();
    let as_named = |root: PathBuf| {
        let (container, server) = containers::parts(&root);
        let same = |name: &&String| {
            let server = server.as_deref();
            server.is_some_and(|server| name.eq_ignore_ascii_case(server))
        };
        match names.iter().find(same) {
            Some(name) => {
                let named = containers::root(&container, Some(name));
                device::as_root(&named, device::is_as_root(&root))
            }
            None => root,
        }
    };
    let mut containers: Vec<PathBuf> = shells::containers().into_iter().map(as_named).collect();
    containers.sort_by_key(by_name);
    servers.extend(containers);
    servers
}

/// What to call one in a list, and its kind.
pub fn label(root: &Path) -> (String, &'static str) {
    let name = device::name_of(root).unwrap_or_default();
    let name = match device::is_as_root(root) {
        true => format!("{name} as root"),
        false => name,
    };
    let kind = match root {
        _ if device::is_container(root) => "Container",
        _ if device::is_web(root) => "WebDAV",
        _ if device::is_s3(root) => "S3",
        _ => "SSH",
    };
    (name, kind)
}

/// Whether `path` cannot be reached any more without `place`. With a server
/// goes what is done there as root, and its containers.
pub fn goes_with(place: &Path, path: &Path) -> bool {
    if device::same_place(place, path) {
        return true;
    }
    if !device::is_ssh(place) || device::is_as_root(place) {
        return false;
    }
    let server = match device::is_container(path) {
        true => containers::parts(path).1,
        false if device::is_ssh(path) => device::name_of(path),
        false => None,
    };
    let here = device::name_of(place);
    server
        .zip(here)
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(&b))
}

/// Ends the connections, and forgets the passwords.
pub fn end(place: &Path) {
    let name = device::name_of(place).unwrap_or_default();
    if device::is_container(place) {
        shells::forget_place(place);
    } else if device::is_web(place) {
        dav::disconnect(&name);
    } else if device::is_s3(place) {
        s3::disconnect(&name);
    } else {
        ssh::disconnect(&name, device::is_as_root(place));
    }
}

const BS_DEFPUSHBUTTON: u32 = 0x0001;
const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_LIST: u16 = 101;
const ID_ALL: u16 = 102;

/// Asks which of `places` to leave; `here` is chosen already. Runs a modal
/// loop: hold no borrows.
pub fn choose(owner: HWND, places: &[PathBuf], here: Option<&Path>) -> Vec<PathBuf> {
    let count = places.len();
    let chosen = |dialog: HWND| -> Vec<usize> {
        let list = item(dialog, ID_LIST);
        let is_chosen = |at: &usize| send(list, LB_GETSEL, *at, 0) > 0;
        (0..count).filter(is_chosen).collect()
    };
    let refresh = |dialog: HWND| {
        let any = !chosen(dialog).is_empty();
        // SAFETY: changes a live child.
        let _ = unsafe { EnableWindow(item(dialog, ID_OK), any) };
    };
    let build = |dialog: HWND| {
        build(dialog, places);
        let list = item(dialog, ID_LIST);
        for (at, place) in places.iter().enumerate() {
            if count == 1 || here.is_some_and(|here| device::same_place(here, place)) {
                send(list, LB_SETSEL, 1, at as isize);
            }
        }
        refresh(dialog);
        // SAFETY: moves the focus to a live child.
        let _ = unsafe { SetFocus(Some(list)) };
    };
    let on = |dialog: HWND, event: Event| match event {
        Event::Command(ID_ALL) => {
            send(item(dialog, ID_LIST), LB_SETSEL, 1, -1);
            refresh(dialog);
        }
        Event::Command(ID_LIST) | Event::Tick => refresh(dialog),
        _ => {}
    };
    let picked = RefCell::new(Vec::new());
    let ready = |dialog: HWND| {
        let chosen = chosen(dialog);
        picked.replace(chosen.iter().map(|&at| places[at].clone()).collect());
        !chosen.is_empty()
    };
    let dialog = Dialog {
        title: "Disconnect",
        build: &build,
        on: &on,
        ready: &ready,
        leave: &|_| true,
    };
    match dialogs::run(owner, (220, 136), &dialog) {
        true => picked.into_inner(),
        false => Vec::new(),
    }
}

fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: a message with plain values, or a string that outlives it, for
    // a live child.
    unsafe { SendMessageW(hwnd, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
}

fn build(dialog: HWND, places: &[PathBuf]) {
    let tab = WS_TABSTOP.0;
    let look = (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_MULTIPLESEL) as u32;
    let style = tab | WS_BORDER.0 | WS_VSCROLL.0 | look;
    let text = "&Connected. Click those to disconnect:";
    child(dialog, WC_STATICW, text, 0, 0, [7, 7, 206, 9]);
    child(dialog, WC_LISTBOXW, "", style, ID_LIST, [7, 18, 206, 72]);
    let list = item(dialog, ID_LIST);
    for place in places {
        let (name, kind) = label(place);
        let text = HSTRING::from(format!("{name}  \u{2013}  {kind}"));
        send(list, LB_ADDSTRING, 0, text.as_ptr() as isize);
    }
    let text = "With a server go its containers and what is open there as root. Passwords are \
                asked for again.";
    child(dialog, WC_STATICW, text, 0, 0, [7, 94, 206, 18]);
    let button = |text: &str, id: u16, more: u32, x: i32| {
        child(dialog, WC_BUTTONW, text, tab | more, id, [x, 115, 60, 14]);
    };
    button("Select &all", ID_ALL, 0, 7);
    button("&Disconnect", ID_OK, BS_DEFPUSHBUTTON, 89);
    button("Cancel", ID_CANCEL, 0, 153);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_a_server_goes_what_is_reached_through_it() {
        let nas = device::server_root("Nas");
        let gone = |place: &Path, path: &str| goes_with(place, Path::new(path));
        for path in [
            r"\\ssh:\nas\etc",
            r"\\ssh-root:\nas\etc",
            r"\\docker:\web@nas\srv",
            r"\\docker-root:\web@Nas\srv",
        ] {
            assert!(gone(&nas, path), "{path}");
        }
        for path in [
            r"\\ssh:\other\etc",
            r"\\docker:\web\srv",
            r"\\dav:\nas\a",
            r"C:\nas",
        ] {
            assert!(!gone(&nas, path), "{path}");
        }
        let root = device::as_root(&nas, true);
        assert!(gone(&root, r"\\ssh-root:\nas\etc") && !gone(&root, r"\\ssh:\nas\etc"));
        let web = Path::new(r"\\docker:\web@nas\");
        assert!(gone(web, r"\\docker:\web@nas\srv") && !gone(web, r"\\ssh:\nas\etc"));
        assert_eq!(label(&root), ("Nas as root".to_owned(), "SSH"));
    }
}
