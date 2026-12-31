//! What the main window does with each message.

use std::ffi::OsString;
use std::path::PathBuf;

use ferrum_core::jobs::journal::Interrupted;
use ferrum_core::jobs::rename::{Preset, Typed};
use ferrum_core::remote::device;
use ferrum_core::settings::CopySettings;
use ferrum_core::{Command, Found, Side};
use windows::Win32::Foundation::POINT;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{FillRect, HDC, SetBkColor, SetTextColor};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, LVIF_IMAGE, LVIF_STATE, LVN_COLUMNCLICK, LVN_GETDISPINFOW, NM_CLICK,
    NM_CUSTOMDRAW, NM_RCLICK, NMHDR, NMLISTVIEW, NMLVCUSTOMDRAW, NMLVDISPINFOW, TCN_SELCHANGE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, IsWindowEnabled, ReleaseCapture, SetCapture, SetFocus, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, EN_CHANGE, GetClientRect, GetMenu, HTCLIENT,
    IDC_ARROW, IDC_SIZEWE, LoadCursorW, MF_CHECKED, MF_SEPARATOR, MF_STRING, PostQuitMessage,
    STN_CLICKED, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetWindowPos,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenuEx, WM_CAPTURECHANGED, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED,
    WM_DRAWITEM, WM_ENDSESSION, WM_ERASEBKGND, WM_INITMENUPOPUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MEASUREITEM, WM_MENUCHAR, WM_MOUSEMOVE, WM_NOTIFY, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS,
    WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_TIMER,
};
use windows::core::HSTRING;

use super::{
    App, Compared, Connected, FolderSize, LEAVE_TIMER, PromptKind, QUICK_TIMER, QuickLoaded,
    TRANSFER_TIMER, Unpacked, WM_APP_COMPARED, WM_APP_COMPARING, WM_APP_CONNECTED, WM_APP_DELETED,
    WM_APP_DELETING, WM_APP_ERROR, WM_APP_QUICK_LOADED, WM_APP_RESULTS, WM_APP_SIZED,
    WM_APP_UNPACKED, point, pointer, post_error,
};
use crate::app::chrome;
use crate::app::chrome::{MenuCommand, PopupItem};
use crate::app::drop_target;
use crate::app::drop_target::Dropped;
use crate::app::panel_view::column_sort_key;
use crate::files::drives::{Space, WM_APP_SPACE};
use crate::files::shell;
use crate::files::shell_items;
use crate::remote::edited;
use crate::remote::lent;
use crate::remote::ssh;
use crate::ui::icons::WM_APP_ICONS;
use crate::ui::menu_bar;
use crate::update_check::{Checked, WM_APP_UPDATE};
use crate::view::editor;
use crate::view::viewer;
use crate::window::background;
use crate::window::find;
use crate::window::multi_rename;
use crate::window::sync_window;
use crate::window::transfer::{self, Finished};

impl App {
    /// Shows a popup menu at a point on the screen. Returns the id of the
    /// chosen item. Runs a modal loop: hold no borrows.
    pub(super) fn popup(&self, items: &[PopupItem], at: POINT) -> Option<usize> {
        // SAFETY: builds, shows and destroys a menu owned by this thread.
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for item in items {
                let flags = match item {
                    PopupItem { text, .. } if text.is_empty() => MF_SEPARATOR,
                    PopupItem { checked: true, .. } => MF_STRING | MF_CHECKED,
                    _ => MF_STRING,
                };
                let _ = AppendMenuW(menu, flags, item.id, &HSTRING::from(&item.text));
            }
            let flags = (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0;
            let chosen = TrackPopupMenuEx(menu, flags, at.x, at.y, self.hwnd, None).0;
            let _ = DestroyMenu(menu);
            usize::try_from(chosen).ok().filter(|&id| id != 0)
        }
    }

    /// The right mouse button on the gap between the panels: how to share
    /// the width.
    fn show_split_menu(&self) {
        const LOCK: usize = 1000;
        let locked = self.prefs.borrow().lock_split;
        let mut items: Vec<PopupItem> = (20..=80)
            .filter(|_| !locked)
            .step_by(10)
            .map(|left| PopupItem {
                text: format!("{left}/{}", 100 - left),
                id: left,
                checked: (self.split.get() * 100.0).round() as usize == left,
            })
            .collect();
        if !locked {
            items.push(PopupItem {
                text: String::new(),
                id: 0,
                checked: false,
            });
        }
        items.push(PopupItem {
            text: "Lock the separator".to_owned(),
            id: LOCK,
            checked: locked,
        });
        match self.popup(&items, pointer()) {
            Some(LOCK) => {
                self.prefs.borrow_mut().lock_split = !locked;
                self.save_settings();
            }
            Some(left) => {
                self.split.set(left as f32 / 100.0);
                self.layout();
            }
            None => {}
        }
    }

    fn on_notify(&self, header: &NMHDR, lparam: LPARAM) -> Option<LRESULT> {
        if header.code == TCN_SELCHANGE
            && let Some(view) = self.views.iter().find(|v| v.tabs == header.hwndFrom)
        {
            let side = view.side;
            self.tab_chosen.set(true);
            if let Some(index) = view.selected_tab() {
                self.execute(Command::Activate(side));
                self.execute(Command::SelectTab(index));
            }
            // SAFETY: moves focus to a live list of this thread.
            let _ = unsafe { SetFocus(Some(self.view(side).list)) };
            return Some(LRESULT(0));
        }
        if let Some(view) = self.views.iter().find(|v| v.tabs == header.hwndFrom) {
            match header.code {
                NM_RCLICK => self.show_tab_menu(view.side),
                // A click on the tab that is shown already.
                NM_CLICK if !self.tab_chosen.replace(false) && view.tab_at(pointer()).is_some() => {
                    self.execute(Command::Activate(view.side));
                    self.edit_model(|nav| nav.tab_home(view.side));
                }
                _ => return None,
            }
            return Some(LRESULT(1));
        }
        let side = [Side::Left, Side::Right]
            .into_iter()
            .find(|&s| self.view(s).list == header.hwndFrom)?;
        match header.code {
            LVN_GETDISPINFOW => {
                // SAFETY: for LVN_GETDISPINFOW, lParam is an NMLVDISPINFOW
                // owned by the list for the duration of the message.
                let info = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
                if let Ok(nav) = self.nav.try_borrow() {
                    let panel = nav.panel(side);
                    let wants_icon = (info.item.mask & (LVIF_IMAGE | LVIF_STATE)).0 != 0;
                    let icon = wants_icon
                        .then(|| {
                            let index = usize::try_from(info.item.iItem).ok()?;
                            let row = panel.row(index)?;
                            let mut icons = self.icons.try_borrow_mut().ok()?;
                            // Files in an archive have no icons of their own.
                            let location = panel.location().filter(|_| !panel.in_archive());
                            icons.icon(side, location, row)
                        })
                        .flatten();
                    // SAFETY: `info` is the structure the list just sent.
                    unsafe {
                        self.view(side)
                            .fill_display_info(info, panel, &self.separator, icon)
                    };
                }
                Some(LRESULT(0))
            }
            NM_CUSTOMDRAW => {
                // SAFETY: a list view's NM_CUSTOMDRAW carries an NMLVCUSTOMDRAW.
                let draw = unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) };
                let nav = self.nav.try_borrow().ok()?;
                let theme = self.theme.try_borrow().ok()?;
                let active = nav.active() == side;
                Some(
                    self.view(side)
                        .custom_draw(draw, nav.panel(side), active, &theme),
                )
            }
            LVN_COLUMNCLICK => {
                // SAFETY: LVN_COLUMNCLICK carries an NMLISTVIEW.
                let info = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                if let Some(key) = column_sort_key(info.iSubItem) {
                    self.execute(Command::Activate(side));
                    self.execute(Command::SortBy(key));
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    /// Colors of the path bars (the active panel's highlighted), status
    /// lines and prompt labels, from the theme's palette.
    fn on_ctl_color_static(&self, hdc: HDC, control: HWND) -> Option<LRESULT> {
        let active = self.nav.try_borrow().ok()?.active();
        let theme = self.theme.try_borrow().ok()?;
        let palette = &theme.palette;
        let view = self
            .views
            .iter()
            .find(|v| [v.path, v.status, v.prompt_label, v.space].contains(&control))?;
        let (text, back, brush) = if view.path == control && view.side == active {
            (
                palette.bar_active_text,
                palette.bar_active,
                theme.brushes[4],
            )
        } else if view.path == control {
            (palette.bar_text, palette.bar, theme.brushes[1])
        } else {
            (palette.bar_text, palette.bar, theme.brushes[2])
        };
        let nav = self.nav.try_borrow().ok();
        let as_root = nav.is_some_and(|nav| {
            let here = nav.panel(view.side).location();
            here.is_some_and(device::is_as_root)
        });
        let text = match view.space == control && as_root {
            true => palette.danger,
            false => text,
        };
        // SAFETY: `hdc` is the control's DC for this message; the brush is
        // owned by the theme and outlives the paint.
        unsafe {
            SetTextColor(hdc, text);
            SetBkColor(hdc, back);
        }
        Some(LRESULT(brush.0 as isize))
    }

    pub(super) fn on_menu_command(&self, command: MenuCommand) {
        let side = self.nav.try_borrow().map_or(Side::Left, |nav| nav.active());
        match command {
            MenuCommand::Action(action) => {
                self.run_action(side, action);
            }
            MenuCommand::CheckUpdates => self.check_for_update(true),
            MenuCommand::ShowUpdate => self.show_update(),
            MenuCommand::EditSettings => {
                // Save first, so the file shows this session; edits apply on
                // Reload fn.ini.
                self.save_settings();
                let target = self.hwnd.0 as usize;
                let file = self.settings.borrow().path().to_path_buf();
                shell::open(file, move |message| post_error(target, message));
                return;
            }
            MenuCommand::ReloadSettings => {
                self.reload_settings();
                self.check_when_due();
            }
        }
        // Unless the command opened a prompt or a window of its own, which
        // the focus would send to the back.
        // SAFETY: reads the state of the live main window and this thread.
        let elsewhere =
            unsafe { !IsWindowEnabled(self.hwnd).as_bool() || GetActiveWindow() != self.hwnd };
        if self.prompt.get().is_some() || elsewhere {
            return;
        }
        // Menus and buttons take focus; give it back to the panel.
        let list = self
            .nav
            .try_borrow()
            .map_or(self.views[0].list, |nav| self.view(nav.active()).list);
        // SAFETY: moves focus to a live list of this thread.
        let _ = unsafe { SetFocus(Some(list)) };
    }

    pub(super) fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        // Not borrowed while Windows paints the frame.
        let palette = self.theme.try_borrow().map(|theme| theme.palette);
        if let Ok(palette) = palette
            && let Some(done) = menu_bar::handle(self.hwnd, msg, wparam, lparam, &palette)
        {
            return Some(done);
        }
        match msg {
            WM_SIZE => {
                self.layout();
                Some(LRESULT(0))
            }
            WM_APP_SIZED => {
                // SAFETY: posted only by `size_folder`, with a box from
                // `Box::into_raw` that is taken back once.
                let sized = unsafe { Box::from_raw(lparam.0 as *mut FolderSize) };
                let (side, request, key, size) = *sized;
                self.edit_model(|nav| nav.set_folder_size(side, request, &key, size));
                Some(LRESULT(0))
            }
            background::WM_APP_BACKGROUND => {
                self.show_transfers();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == QUICK_TIMER => {
                self.load_quick();
                Some(LRESULT(0))
            }
            WM_APP_QUICK_LOADED => {
                // SAFETY: posted only by `load_quick`, which leaks the box
                // into lParam; ownership returns here.
                let loaded = unsafe { Box::from_raw(lparam.0 as *mut QuickLoaded) };
                self.on_quick_loaded(*loaded);
                Some(LRESULT(0))
            }
            viewer::WM_APP_QUICK_KEY => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                Some(LRESULT(self.on_quick_key(key, lparam.0 != 0).into()))
            }
            WM_TIMER if wparam.0 == edited::TIMER => {
                edited::look(self.hwnd);
                Some(LRESULT(0))
            }
            edited::WM_APP_EDITED => {
                // SAFETY: posted only by `edited`, which leaks the box into
                // lParam; ownership returns here.
                let event = unsafe { Box::from_raw(lparam.0 as *mut edited::Event) };
                edited::on_event(self.hwnd, *event);
                if let Ok(side) = self.nav.try_borrow().map(|nav| nav.active()) {
                    match edited::doing() {
                        Some(text) => self.view(side).show_message(&text),
                        None => self.restore_status(side),
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == LEAVE_TIMER => {
                self.on_leave_timer();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TRANSFER_TIMER => {
                self.show_transfers();
                Some(LRESULT(0))
            }
            WM_DRAWITEM if wparam.0 == usize::from(chrome::background_id()) => {
                let theme = self.theme.try_borrow().ok()?;
                // SAFETY: a control's WM_DRAWITEM carries a DRAWITEMSTRUCT.
                let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                self.transfers.draw(item, &theme);
                Some(LRESULT(1))
            }
            // The splitter gap and any uncovered edge take the bar color.
            WM_ERASEBKGND => {
                let theme = self.theme.try_borrow().ok()?;
                let mut client = RECT::default();
                // SAFETY: `wparam` is the DC for this message; the brush is
                // owned by the theme.
                unsafe {
                    GetClientRect(self.hwnd, &mut client).ok()?;
                    FillRect(HDC(wparam.0 as *mut _), &client, theme.brushes[1]);
                }
                Some(LRESULT(1))
            }
            // Windows may end the process after this without WM_DESTROY.
            WM_ENDSESSION if wparam.0 != 0 => {
                transfer::cancel_and_wait(std::time::Duration::from_secs(3));
                self.save_settings();
                Some(LRESULT(0))
            }
            WM_NOTIFY => {
                // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
                let header = unsafe { &*(lparam.0 as *const NMHDR) };
                self.on_notify(header, lparam)
            }
            WM_APP_RESULTS => {
                self.drain_results();
                Some(LRESULT(0))
            }
            WM_APP_ICONS => {
                self.receive_icons();
                Some(LRESULT(0))
            }
            transfer::WM_APP_TRANSFERRED => {
                // SAFETY: posted only by a transfer window, which leaks a
                // Box<Finished> into lParam; ownership returns here.
                let finished = unsafe { Box::from_raw(lparam.0 as *mut Finished) };
                self.on_transferred(*finished);
                Some(LRESULT(0))
            }
            WM_APP_DELETING => {
                let sides: Vec<Side> = self
                    .deleting
                    .borrow()
                    .iter()
                    .map(|(_, side)| *side)
                    .collect();
                for side in sides {
                    let text = match lparam.0 {
                        0 => format!("Deleting\u{2026} {}%. Esc stops.", wparam.0),
                        // On a server nobody knows how many there will be.
                        _ => format!("{} done\u{2026} Esc stops.", wparam.0),
                    };
                    self.view(side).show_message(&text);
                }
                Some(LRESULT(0))
            }
            WM_APP_DELETED => {
                self.stop_deleting(false);
                // SAFETY: posted only by `delete_targets`, which leaks the
                // box into lParam; ownership returns here.
                let (folder, names) =
                    *unsafe { Box::from_raw(lparam.0 as *mut (PathBuf, Vec<OsString>)) };
                // Other panels watch their folders, but not on a device.
                self.edit_model(|nav| nav.refresh_branches(&folder, &names, &[], None, None));
                if device::is_on(&folder) {
                    self.restore_status(Side::Left);
                    self.restore_status(Side::Right);
                    self.edit_model(|nav| nav.refresh_folder(&folder, &[], None));
                }
                Some(LRESULT(0))
            }
            transfer::WM_APP_INTERRUPTED => {
                // SAFETY: as above, from the thread that looks for them.
                let jobs = unsafe { Box::from_raw(lparam.0 as *mut Vec<Interrupted>) };
                self.explain_interrupted(*jobs);
                Some(LRESULT(0))
            }
            drop_target::WM_APP_DROPPED => {
                // SAFETY: as above, from the drop target.
                let dropped = unsafe { Box::from_raw(lparam.0 as *mut Dropped) };
                // SAFETY: raises this thread's window after a drop from
                // another program.
                let _ = unsafe { SetForegroundWindow(self.hwnd) };
                self.on_dropped(*dropped);
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                if editor::may_close_all() && self.may_close() && edited::may_close(self.hwnd) {
                    None
                } else {
                    Some(LRESULT(0))
                }
            }
            find::WM_APP_GOTO => {
                // SAFETY: posted only by the find window, which leaks a
                // Box<PathBuf> into lParam; ownership returns here.
                let path = unsafe { Box::from_raw(lparam.0 as *mut PathBuf) };
                self.go_to_found(&path);
                Some(LRESULT(0))
            }
            multi_rename::WM_APP_RENAMED => {
                // SAFETY: posted only by the multi-rename window, which leaks
                // the box into lParam; ownership returns here.
                let renamed = unsafe { Box::from_raw(lparam.0 as *mut Vec<(PathBuf, PathBuf)>) };
                self.edit_model(|nav| nav.items_renamed(&renamed));
                Some(LRESULT(0))
            }
            multi_rename::WM_APP_PRESETS => {
                // SAFETY: as above.
                let presets = unsafe { Box::from_raw(lparam.0 as *mut Vec<Preset>) };
                self.prefs.borrow_mut().rename_presets = *presets;
                self.save_settings();
                Some(LRESULT(0))
            }
            multi_rename::WM_APP_TYPED => {
                // SAFETY: as above.
                let typed = unsafe { Box::from_raw(lparam.0 as *mut Typed) };
                self.prefs.borrow_mut().rename_typed = *typed;
                self.save_settings();
                Some(LRESULT(0))
            }
            sync_window::WM_APP_SYNC_MASKS => {
                // SAFETY: posted only by the window for synchronizing, as
                // above.
                let masks = unsafe { Box::from_raw(lparam.0 as *mut Vec<String>) };
                self.prefs.borrow_mut().sync_masks = *masks;
                self.save_settings();
                Some(LRESULT(0))
            }
            multi_rename::WM_APP_SET_EDITOR => {
                self.on_menu_command(MenuCommand::EditSettings);
                Some(LRESULT(0))
            }
            transfer::WM_APP_COPY_SETTINGS => {
                // SAFETY: posted only by a transfer window, as above.
                let copy = unsafe { Box::from_raw(lparam.0 as *mut CopySettings) };
                self.prefs.borrow_mut().copy = *copy;
                self.save_settings();
                Some(LRESULT(0))
            }
            WM_APP_UNPACKED => {
                // SAFETY: posted only by `unpack`, which leaks the box into
                // lParam; ownership returns here.
                let unpacked = unsafe { Box::from_raw(lparam.0 as *mut Unpacked) };
                self.on_unpacked(*unpacked, wparam.0 != 0);
                Some(LRESULT(0))
            }
            ssh::WM_APP_ASK => {
                // SAFETY: posted only by `ssh`, which leaks the box into
                // lParam; ownership returns here.
                let question = unsafe { Box::from_raw(lparam.0 as *mut ssh::Question) };
                self.on_question(*question);
                Some(LRESULT(0))
            }
            WM_APP_CONNECTED => {
                // SAFETY: posted only by `connect`, which leaks the box into
                // lParam; ownership returns here.
                let connected = unsafe { Box::from_raw(lparam.0 as *mut Connected) };
                self.on_connected(*connected);
                Some(LRESULT(0))
            }
            WM_APP_SPACE => {
                // SAFETY: posted only by `drives`, which leaks the box into
                // lParam; ownership returns here.
                let space = unsafe { Box::from_raw(lparam.0 as *mut Space) };
                self.on_space(*space);
                Some(LRESULT(0))
            }
            WM_APP_UPDATE => {
                // SAFETY: posted only by `update_check`, which leaks the box
                // into lParam; ownership returns here.
                let checked = unsafe { Box::from_raw(lparam.0 as *mut Checked) };
                self.on_update_checked(*checked);
                Some(LRESULT(0))
            }
            WM_APP_COMPARED => {
                // SAFETY: posted only by `compare_panels`, which leaks the
                // box into lParam; ownership returns here.
                let compared = unsafe { Box::from_raw(lparam.0 as *mut Compared) };
                self.on_compared(*compared);
                Some(LRESULT(0))
            }
            WM_APP_COMPARING => {
                let side = self.comparing.borrow().as_ref().map(|c| c.side);
                if let Some(side) = side {
                    self.view(side)
                        .show_message(&format!("Comparing contents: {}% (Esc stops)", wparam.0));
                }
                Some(LRESULT(0))
            }
            find::WM_APP_FEED => {
                // SAFETY: posted only by the find window, which leaks a
                // Box<Found> into lParam; ownership returns here.
                let found = unsafe { Box::from_raw(lparam.0 as *mut Found) };
                self.edit_model(|nav| nav.show_found(*found));
                self.come_forward();
                Some(LRESULT(0))
            }
            find::WM_APP_EDIT => {
                // SAFETY: as for WM_APP_GOTO.
                let path = unsafe { Box::from_raw(lparam.0 as *mut PathBuf) };
                self.edit_path(&path);
                Some(LRESULT(0))
            }
            WM_APP_ERROR => {
                // SAFETY: WM_APP_ERROR is only posted by `post_error`, which
                // leaks a Box<String> into lParam; ownership returns here.
                let message = unsafe { Box::from_raw(lparam.0 as *mut String) };
                self.warn(&message);
                Some(LRESULT(0))
            }
            WM_CTLCOLORSTATIC => {
                self.on_ctl_color_static(HDC(wparam.0 as *mut _), HWND(lparam.0 as *mut _))
            }
            // What shows around the function-key buttons.
            WM_CTLCOLORBTN => {
                let theme = self.theme.try_borrow().ok()?;
                Some(LRESULT(theme.brushes[1].0 as isize))
            }
            WM_CTLCOLOREDIT => {
                let theme = self.theme.try_borrow().ok()?;
                let hdc = HDC(wparam.0 as *mut _);
                // SAFETY: `hdc` is the text field's DC for this message; the
                // brush is owned by the theme and outlives the paint.
                unsafe {
                    SetTextColor(hdc, theme.palette.text);
                    SetBkColor(hdc, theme.palette.window);
                }
                Some(LRESULT(theme.brushes[3].0 as isize))
            }
            // Menu items (lParam 0) and function-key buttons.
            WM_COMMAND
                if (wparam.0 >> 16) as u32 == 0
                    && let Some(view) =
                        self.views.iter().find(|v| v.drive.0 as isize == lparam.0) =>
            {
                self.show_drive_menu(view.side);
                // The button took the focus.
                // SAFETY: moves focus to a live list of this thread.
                let _ = unsafe { SetFocus(Some(view.list)) };
                Some(LRESULT(0))
            }
            WM_COMMAND
                if (wparam.0 >> 16) as u32 == 0
                    && let Some(view) =
                        self.views.iter().find(|v| v.leave.0 as isize == lparam.0) =>
            {
                // The button took the focus.
                // SAFETY: moves focus to a live list of this thread.
                let _ = unsafe { SetFocus(Some(view.list)) };
                let nav = self.nav.try_borrow();
                let here = nav
                    .ok()
                    .and_then(|nav| nav.panel(view.side).location().map(device::root_of));
                self.disconnect(here.into_iter().collect());
                Some(LRESULT(0))
            }
            WM_COMMAND
                if (wparam.0 >> 16) as u32 == 0
                    && (lparam.0 == 0
                        || self.strip.contains(HWND(lparam.0 as *mut _))
                        || self.transfers.hwnd.0 as isize == lparam.0) =>
            {
                if let Some(command) = chrome::command_for(wparam.0 as u16) {
                    self.on_menu_command(command);
                }
                Some(LRESULT(0))
            }
            WM_COMMAND if (wparam.0 >> 16) as u32 == EN_CHANGE => {
                self.on_prompt_changed();
                Some(LRESULT(0))
            }
            WM_COMMAND if (wparam.0 >> 16) as u32 == STN_CLICKED => {
                let control = HWND(lparam.0 as *mut _);
                // A click on the path bar edits the location.
                if let Some(view) = self.views.iter().find(|v| v.path == control) {
                    self.open_prompt(view.side, PromptKind::Path);
                }
                Some(LRESULT(0))
            }
            WM_SETFOCUS => {
                let list = self
                    .nav
                    .try_borrow()
                    .ok()
                    .map(|n| self.view(n.active()).list);
                if let Some(list) = list {
                    // SAFETY: moves focus to a live list.
                    let _ = unsafe { SetFocus(Some(list)) };
                }
                Some(LRESULT(0))
            }
            // The main window's own client area is only the splitter gap.
            WM_SETCURSOR
                if HWND(wparam.0 as *mut _) == self.hwnd
                    && (lparam.0 & 0xFFFF) as u32 == HTCLIENT =>
            {
                let locked = self.prefs.borrow().lock_split;
                let cursor = if locked { IDC_ARROW } else { IDC_SIZEWE };
                // SAFETY: loads and sets a shared system cursor.
                unsafe { SetCursor(LoadCursorW(None, cursor).ok()) };
                Some(LRESULT(1))
            }
            // Only the gap between the panels is not covered by a control.
            WM_RBUTTONUP => {
                self.show_split_menu();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if !self.prefs.borrow().lock_split => {
                self.dragging.set(true);
                // SAFETY: captures the mouse for our own window.
                unsafe { SetCapture(self.hwnd) };
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.dragging.get() => {
                let mut client = RECT::default();
                // SAFETY: valid window and out-parameter.
                if unsafe { GetClientRect(self.hwnd, &mut client) }.is_ok() && client.right > 0 {
                    let (x, _) = point(lparam);
                    let ratio = x as f32 / client.right as f32;
                    self.split.set(ratio.clamp(0.1, 0.9));
                    self.layout();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                // SAFETY: releases a capture this window holds, if any.
                let _ = unsafe { ReleaseCapture() };
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED => {
                self.dragging.set(false);
                Some(LRESULT(0))
            }
            WM_DPICHANGED => {
                let new_dpi = ((wparam.0 >> 16) & 0xFFFF) as u32;
                let old_dpi = self.dpi.replace(new_dpi.max(96));
                for view in &self.views {
                    view.rescale_columns(old_dpi, self.dpi.get());
                }
                self.refresh_theme();
                // SAFETY: lParam is the suggested RECT, valid during the message.
                let suggested = unsafe { &*(lparam.0 as *const RECT) };
                // SAFETY: resizes our own window.
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                self.refresh_theme();
                None
            }
            WM_INITMENUPOPUP
                if self
                    .shell_menu
                    .try_borrow()
                    .is_ok_and(|menu| menu.is_none()) =>
            {
                if let Ok(nav) = self.nav.try_borrow() {
                    // SAFETY: reads the menu of the live main window.
                    let bar = unsafe { GetMenu(self.hwnd) };
                    let quick = self.quick.try_borrow().is_ok_and(|quick| quick.is_some());
                    chrome::show_state(bar, nav.panel(nav.active()), quick);
                }
                None
            }
            WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
                let menu = self.shell_menu.try_borrow().ok()?.clone()?;
                shell_items::forward_menu_message(&menu, msg, wparam, lparam)
            }
            WM_DESTROY => {
                find::close();
                sync_window::close();
                multi_rename::close();
                editor::close_all();
                self.save_settings();
                edited::take_back();
                lent::take_back();
                // SAFETY: posts WM_QUIT to this thread's queue.
                unsafe { PostQuitMessage(0) };
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}
