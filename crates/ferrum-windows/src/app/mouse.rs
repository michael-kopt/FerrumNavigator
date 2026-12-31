//! The mouse in the panels: menus, marking, dragging, and renaming by clicks.

use std::ffi::OsString;
use std::path::Path;
use std::time::Instant;

use ferrum_core::keymap::Action;
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::tuning;
use ferrum_core::{Command, Row, Side};
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Input::KeyboardAndMouse::DragDetect;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetFocus, ReleaseCapture, SetCapture, SetFocus,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{App, HOLD_TIMER, PromptKind, RENAME_TIMER, SLOW_CLICK, point, post_error};
use crate::app::chrome;
use crate::app::chrome::MenuCommand;
use crate::files::shell_items;

impl App {
    /// Shows the Explorer context menu for the targets of `side`: at `at`
    /// (screen coordinates, from a right-click), or at the cursor row. A
    /// click on empty space, or no targets, gives the folder's own menu.
    pub(super) fn show_context_menu(&self, side: Side, at: Option<(POINT, Option<usize>)>) {
        if self.refused(side, Action::ContextMenu) {
            return;
        }
        let Some((folder, names, row)) = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let folder = panel.location()?.to_path_buf();
            // The mouse means the item it points at, and the marked ones only
            // if that is one of them.
            let names = match at {
                Some((_, Some(row))) => panel.drag_names(row),
                Some((_, None)) => Vec::new(),
                None => panel.target_names(),
            };
            Some((folder, names, panel.cursor()))
        }) else {
            return;
        };
        let point = at.map_or_else(|| self.view(side).menu_point(row), |(point, _)| point);
        if device::is_on(&folder) {
            let clicked = at.and_then(|(_, row)| row);
            return self.show_file_menu(side, &folder, &names, clicked, point);
        }
        let shown = shell_items::context_menu(self.hwnd, &folder, &names).and_then(|menu| {
            shell_items::track(self.hwnd, &menu, point, &folder, &self.shell_menu)
        });
        if let Err(error) = shown {
            post_error(
                self.hwnd.0 as usize,
                format!(
                    "The Explorer menu failed for {}:\n{}",
                    folder.shown(),
                    error.message()
                ),
            );
        }
        // SAFETY: moves focus back to a live list of this thread.
        let _ = unsafe { SetFocus(Some(self.view(side).list)) };
    }

    /// The menu where Explorer's cannot be used. A click on an item that is
    /// not marked takes the marks off the others: the commands are for the
    /// marked ones.
    fn show_file_menu(
        &self,
        side: Side,
        folder: &Path,
        names: &[OsString],
        clicked: Option<usize>,
        point: POINT,
    ) {
        self.execute(Command::Activate(side));
        if let Some(row) = clicked {
            let marked = self.nav.try_borrow().is_ok_and(|nav| {
                matches!(
                    nav.panel(side).row(row),
                    Some(Row::Entry { marked: true, .. })
                )
            });
            if !marked {
                self.execute(Command::UnmarkAll);
            }
            self.execute(Command::SetCursor(row));
        }
        let can = device::abilities(folder);
        let items = match self.keymap.try_borrow() {
            Ok(keymap) => chrome::file_menu(&keymap, !names.is_empty(), can.far, can.permissions),
            Err(_) => return,
        };
        // SAFETY: moves focus to a live list of this thread.
        let _ = unsafe { SetFocus(Some(self.view(side).list)) };
        let chosen = self.popup(&items, point);
        match chosen.and_then(|id| chrome::command_for(id as u16)) {
            Some(MenuCommand::Action(Action::CopyServerPath)) => {
                self.copy_server_paths(side, folder, names);
            }
            Some(command) => self.on_menu_command(command),
            None => {}
        }
    }

    /// The right button went down: a short click marks the item, holding the
    /// button opens the menu.
    pub(super) fn on_right_down(&self, side: Side, lparam: LPARAM) {
        let (x, y) = point(lparam);
        let list = self.view(side).list;
        let row = self.view(side).hit_row(x, y);
        // SAFETY: captures the mouse and sets a timer on a live list of this
        // thread; both end in `take_right_press`.
        unsafe {
            SetCapture(list);
            if row.is_some() {
                SetTimer(
                    Some(list),
                    HOLD_TIMER,
                    tuning::numbers().hold_ms as u32,
                    None,
                );
            }
        }
        self.right_press.set(Some((side, row, POINT { x, y })));
    }

    /// Ends a press of the right button, if one is on.
    pub(super) fn take_right_press(&self) -> Option<(Side, Option<usize>, POINT)> {
        let press = self.right_press.take()?;
        // SAFETY: ends what `on_right_down` began.
        unsafe {
            let _ = KillTimer(Some(self.view(press.0).list), HOLD_TIMER);
            let _ = ReleaseCapture();
        }
        Some(press)
    }

    pub(super) fn on_right_up(&self) {
        match self.take_right_press() {
            Some((side, Some(row), _)) => {
                self.execute(Command::Activate(side));
                self.execute(Command::ToggleMark(row));
            }
            // Nothing to mark there: the folder's menu.
            Some((side, None, at)) => self.menu_at(side, at, None),
            None => {}
        }
    }

    pub(super) fn on_right_held(&self) {
        if let Some((side, row, at)) = self.take_right_press() {
            self.menu_at(side, at, row);
        }
    }

    fn menu_at(&self, side: Side, mut at: POINT, row: Option<usize>) {
        // SAFETY: converts a point of a live list to screen coordinates.
        let _ = unsafe { ClientToScreen(self.view(side).list, &mut at) };
        // Beside the pointer: letting the button go must not choose an item.
        at.x += self.scale(2);
        at.y += self.scale(2);
        self.show_context_menu(side, Some((at, row)));
    }

    /// A click on `row` that was not a drag. The second one on the same name,
    /// too late for a double click, renames in place; whether a double click
    /// follows is known when the timer ends.
    pub(super) fn on_slow_click(&self, side: Side, lparam: LPARAM) {
        let (x, y) = point(lparam);
        let view = self.view(side);
        let name = view
            .hit_name(x, y)
            .and_then(|row| Some((side, row, self.name_in_row(side, row)?)));
        let before = self
            .clicked
            .replace(name.clone().map(|n| (n, Instant::now())));
        if let (Some(name), Some((last, at))) = (name, before)
            && name == last
            && at.elapsed() < SLOW_CLICK
        {
            // SAFETY: sets a timer on a live list of this thread.
            unsafe { SetTimer(Some(view.list), RENAME_TIMER, GetDoubleClickTime(), None) };
        }
    }

    /// Forgets the clicks, on a double click or a key.
    pub(super) fn forget_clicks(&self, side: Side) {
        if self.clicked.take().is_some() {
            // SAFETY: a timer that is not set is no error.
            let _ = unsafe { KillTimer(Some(self.view(side).list), RENAME_TIMER) };
        }
    }

    fn name_in_row(&self, side: Side, row: usize) -> Option<OsString> {
        let nav = self.nav.try_borrow().ok()?;
        let panel = nav.panel(side);
        if panel.in_archive() || panel.cursor() != row {
            return None;
        }
        panel.cursor_name()
    }

    /// Renames in place, if the clicked item is still there.
    pub(super) fn on_rename_timer(&self, side: Side) {
        let view = self.view(side);
        // SAFETY: ends the timer of `on_slow_click`; reads the focus.
        let focused = unsafe {
            let _ = KillTimer(Some(view.list), RENAME_TIMER);
            GetFocus() == view.list
        };
        let Some(((clicked, row, name), _)) = self.clicked.take() else {
            return;
        };
        if focused && clicked == side && self.name_in_row(side, row) == Some(name) {
            self.open_prompt(side, PromptKind::Rename);
            if self.prompt.get() == Some((side, PromptKind::Rename)) {
                view.prompt_over_name(row);
            }
        }
    }

    /// Starts dragging from `row` once the mouse moves far enough with the
    /// button down. Returns true when a drag ran.
    pub(super) fn drag_from(&self, side: Side, lparam: LPARAM) -> bool {
        let view = self.view(side);
        let (x, y) = point(lparam);
        let Some(row) = view.hit_row(x, y) else {
            return false;
        };
        let mut at = POINT { x, y };
        // SAFETY: a live list; DragDetect runs a short modal mouse loop.
        let started = unsafe {
            let _ = ClientToScreen(view.list, &mut at);
            DragDetect(view.list, at).as_bool()
        };
        if !started {
            return false;
        }
        let Some((folder, names)) = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            // Other programs cannot reach files in an archive or on a device.
            if panel.needs_reading() {
                return None;
            }
            Some((panel.location()?.to_path_buf(), panel.drag_names(row)))
        }) else {
            return false;
        };
        if names.is_empty() {
            return false;
        }
        if let Err(error) = shell_items::drag(self.hwnd, &folder, &names) {
            post_error(
                self.hwnd.0 as usize,
                format!("Cannot drag from {}:\n{}", folder.shown(), error.message()),
            );
        }
        true
    }

    pub(super) fn on_mouse_down(&self, side: Side, lparam: LPARAM, open: bool) {
        let view = self.view(side);
        // SAFETY: moves focus to a live list of this thread.
        unsafe {
            if GetFocus() != view.list {
                let _ = SetFocus(Some(view.list));
            }
        }
        let (x, y) = point(lparam);
        if let Some(row) = view.hit_row(x, y) {
            self.execute(Command::SetCursor(row));
            if open {
                self.execute(Command::Open);
            }
        }
    }
}
