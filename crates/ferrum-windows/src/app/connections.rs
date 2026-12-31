//! Connections to servers and containers: signing in, leaving, and commands there.

use std::path::{Path, PathBuf};
use std::time::Instant;

use ferrum_core::keymap::Action;
use ferrum_core::panel::location;
use ferrum_core::remote::device;
use ferrum_core::{Command, Side};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    GetLastActivePopup, KillTimer, PostMessageW, SetTimer,
};

use super::{App, Connected, LEAVE_TIMER, LEAVE_WAIT, WM_APP_CONNECTED};
use crate::remote::connected;
use crate::remote::edited;
use crate::remote::ssh;
use crate::ui::dialogs::{self, Weight};
use crate::window::command_window;
use crate::window::servers_window;
use crate::window::transfer;

impl App {
    /// Leaves servers and containers. Asks first when something is not done.
    pub(super) fn disconnect(&self, places: Vec<PathBuf>) {
        if places.is_empty() {
            return;
        }
        let there = |path: &Path| places.iter().any(|place| connected::goes_with(place, path));
        let names: Vec<String> = places
            .iter()
            .map(|place| connected::label(place).0)
            .collect();
        let names = names.join(", ");
        let unsent = match edited::unsent(&there) {
            Ok(unsent) => unsent,
            Err(file) => {
                return self.warn(&format!(
                    "This file is being uploaded. Disconnect from {names} when that is \
                     done.\n\n{file}"
                ));
            }
        };
        let running = transfer::using(&there);
        let working = self.nav.try_borrow().is_ok_and(|nav| {
            let sides = self.deleting.borrow();
            let mut places = sides.iter().map(|(_, side)| nav.panel(*side).location());
            places.any(|location| location.is_some_and(there))
        });
        let mut question = String::new();
        if !running.is_empty() || working {
            question.push_str("\n\nFiles there are still being worked on. That stops.");
        }
        if !unsent.is_empty() {
            let more = unsent.len().saturating_sub(10);
            let mut list = unsent[..unsent.len() - more].join("\n");
            if more > 0 {
                list.push_str(&format!("\nand {more} more"));
            }
            question.push_str(&format!(
                "\n\nThese files were changed in another program and are not on the server yet. \
                 The changes stay in the copies on this computer; uploading them signs in \
                 again.\n\n{list}"
            ));
        }
        if !question.is_empty()
            && !self.confirm(
                &format!("Disconnect from {names}?{question}"),
                Weight::Think,
            )
        {
            return;
        }
        if working {
            self.stop_deleting(true);
        }
        if running.is_empty() {
            return self.leave(&places);
        }
        // They tidy up on the server, and need the connection for that.
        transfer::stop(&running);
        self.leaving.replace(Some((places, Instant::now())));
        // SAFETY: starts a timer of a live window.
        unsafe { SetTimer(Some(self.hwnd), LEAVE_TIMER, 100, None) };
    }

    pub(super) fn on_leave_timer(&self) {
        let Some((places, since)) = self.leaving.take() else {
            return;
        };
        let there = |path: &Path| places.iter().any(|place| connected::goes_with(place, path));
        if !transfer::using(&there).is_empty() && since.elapsed() < LEAVE_WAIT {
            self.leaving.replace(Some((places, since)));
            return;
        }
        // SAFETY: ends a timer of a live window.
        let _ = unsafe { KillTimer(Some(self.hwnd), LEAVE_TIMER) };
        self.leave(&places);
    }

    pub(super) fn leave(&self, places: &[PathBuf]) {
        let there = |path: &Path| places.iter().any(|place| connected::goes_with(place, path));
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let home = home.filter(|home| home.is_dir());
        let home = home.unwrap_or_else(|| location::drive_root('C'));
        self.edit_model(|nav| nav.leave(&there, &home));
        for place in places {
            device::leave(place);
        }
    }

    /// Opens a server or a container on a thread, and then goes there.
    pub(super) fn connect(
        &self,
        side: Side,
        name: String,
        connect: impl FnOnce() -> std::io::Result<PathBuf> + Send + 'static,
    ) {
        self.execute(Command::Activate(side));
        self.view(side)
            .show_message(&format!("Connecting to {name}\u{2026}"));
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("connect".to_owned())
            .spawn(move || {
                let start = connect();
                let raw = Box::into_raw(Box::new((side, name, start) as Connected));
                // SAFETY: on success the main window takes ownership of the
                // box; on failure it is reclaimed here.
                unsafe {
                    let main = Some(HWND(target as *mut _));
                    let lparam = LPARAM(raw as isize);
                    if PostMessageW(main, WM_APP_CONNECTED, WPARAM(0), lparam).is_err() {
                        drop(Box::from_raw(raw));
                    }
                }
            });
        if let Err(error) = started {
            self.restore_status(side);
            self.warn(&format!("Cannot connect:\n{error}"));
        }
    }

    pub(super) fn on_connected(&self, (side, _, start): Connected) {
        self.restore_status(side);
        match start {
            Ok(folder) => {
                self.edit_model(|nav| nav.navigate(side, folder, None));
                // SAFETY: moves focus to a live list of this thread.
                let _ = unsafe { SetFocus(Some(self.view(side).list)) };
            }
            // The user has just closed the window that asked.
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => self.warn(&error.to_string()),
        }
    }

    /// Ctrl+F: the servers, to connect to one or change them.
    pub(super) fn show_connections(&self, side: Side, new: bool) {
        // The window would hide what the file says otherwise.
        self.reload_settings();
        let before = self.prefs.borrow().servers.clone();
        let Some((servers, chosen)) =
            servers_window::open(self.hwnd, &before, &ssh::configured(), new)
        else {
            return;
        };
        ssh::set_own(&servers);
        self.prefs.borrow_mut().servers = servers;
        self.save_settings();
        if let Some(server) = chosen {
            self.connect(side, server.name.clone(), move || ssh::connect(&server));
        }
    }

    /// Opens the folder of the panel again, as root or as the usual user.
    pub(super) fn work_as_root(&self, side: Side) {
        let nav = self.nav.try_borrow();
        let here = nav
            .ok()
            .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
        let Some(folder) = here.filter(|folder| device::abilities(folder).permissions) else {
            return self.warn(
                "Working as root is for servers with SSH and for containers. Open one first, \
                 with Remote > Connections list or Remote > Docker containers.",
            );
        };
        let on = !device::is_as_root(&folder);
        let there = device::as_root(&folder, on);
        let name = device::name_of(&folder).unwrap_or_default();
        let name = if on { format!("{name} as root") } else { name };
        self.connect(side, name, move || {
            device::reach(&there).map_err(ssh::told_already)?;
            Ok(there)
        });
    }

    /// Runs commands on the server or in the container of the panel, in its folder.
    pub(super) fn send_command(&self, side: Side) {
        let nav = self.nav.try_borrow();
        let here = nav
            .ok()
            .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
        let Some(folder) = here.filter(|folder| device::abilities(folder).commands) else {
            return self.warn(
                "Commands go to the server with SSH or the container that the panel shows. Open \
                 one first, with Remote > Connections list or Remote > Docker containers.",
            );
        };
        command_window::open(self.hwnd, &folder);
        // The command may have changed something in the folder.
        self.run_action(side, Action::Refresh);
    }

    /// What `ssh.exe` wants to know while it signs in.
    pub(super) fn on_question(&self, question: ssh::Question) {
        // Another window of the program may be open, and wait for this one.
        // SAFETY: reads which window of this live one was last in front.
        let owner = unsafe { GetLastActivePopup(self.hwnd) };
        let yes = |text: &str, weight| {
            dialogs::ask(owner, ferrum_core::APP_NAME, text, weight).then(|| "yes".to_owned())
        };
        let server = &question.server;
        let answer = match question.kind {
            ssh::Kinds::Trust => {
                let said = question
                    .text
                    .lines()
                    .filter(|line| !line.contains("(yes/no"));
                let said: Vec<&str> = said.map(str::trim).filter(|l| !l.is_empty()).collect();
                let text = format!(
                    "{server} is not known on this computer yet.\n\n{}\n\nConnect, and trust it \
                     from now on?",
                    said.join("\n")
                );
                yes(&text, Weight::Careful)
            }
            ssh::Kinds::Changed => {
                let text = format!(
                    "{server} has another fingerprint than before.\n\nEither the server was set \
                     up anew, or someone else answers in its place, so there is no connection.\n\n\
                     If you know that it was set up anew, remove its line from the file \
                     known_hosts in your .ssh folder."
                );
                dialogs::warn(owner, ferrum_core::APP_NAME, &text);
                None
            }
            ssh::Kinds::Certificate { place, changed } => {
                let bytes: Vec<&str> = (0..question.text.len() / 2)
                    .filter_map(|at| question.text.get(2 * at..2 * at + 2))
                    .collect();
                let rows: Vec<String> = bytes.chunks(16).map(|row| row.join(":")).collect();
                let before = match changed {
                    true => {
                        "has another certificate than the one you trusted. Either it was renewed, \
                         or someone else answers in its place."
                    }
                    false => {
                        "has a certificate that Windows cannot check. That is usual for a server \
                         at home that has made its own. It could also be that someone else \
                         answers in its place."
                    }
                };
                let text = format!(
                    "{server} {before}\n\nIts SHA-256 fingerprint:\n{}\n\nTrust this certificate \
                     from now on?",
                    rows.join("\n").to_uppercase()
                );
                let answer = yes(&text, Weight::Careful);
                if answer.is_some() {
                    let mut prefs = self.prefs.borrow_mut();
                    prefs.certificates.retain(|(known, _)| *known != place);
                    prefs.certificates.push((place, question.text.clone()));
                    drop(prefs);
                    self.save_settings();
                }
                answer
            }
            ssh::Kinds::Confirm => yes(&format!("{server}:\n\n{}", question.text), Weight::Think),
            ssh::Kinds::Secret { wrong } => {
                crate::window::password::ask(owner, server, &ssh::short(&question.text), wrong)
            }
        };
        // Nobody waits any more if the server has ended the connection.
        let _ = question.reply.send(answer);
    }

    /// Ctrl+P: a terminal in the panel's folder.
    pub(super) fn open_terminal(&self, side: Side) {
        let folder = match self.nav.try_borrow() {
            Ok(nav) => nav.panel(side).location().map(Path::to_path_buf),
            Err(_) => return,
        };
        let is_local = |path: &Path| !device::is_on(path) || device::abilities(path).commands;
        let Some(folder) = folder.filter(|path| is_local(path) && !self.in_archive(side)) else {
            return self.warn(
                "A terminal can only be opened in a folder on a drive, a server with SSH or in a \
                 container.",
            );
        };
        if let Err(error) = ssh::open_terminal(&folder) {
            self.warn(&format!("Cannot open a terminal:\n{error}"));
        }
    }
}
