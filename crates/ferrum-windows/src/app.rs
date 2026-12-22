//! Main window: two panels in a resizable split, input routing and the
//! message loop.
//!
//! Threading contract: everything here runs on the UI thread. Background
//! workers only post `WM_APP_RESULTS` / `WM_APP_ERROR`.
//!
//! Re-entrancy contract: list-view messages sent while applying a change can
//! synchronously call back into `window_proc` (display info, custom draw,
//! focus). The navigator is therefore only borrowed mutably for the duration
//! of a model call, never while messages are sent to controls.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use ferrum_core::{Command, Effects, Navigator, Side, SortKey, Waker, metrics};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
    CreateFontIndirectW, DeleteObject, GetSysColor, GetSysColorBrush, HBRUSH, HDC, InvalidateRect,
    SetBkColor, SetTextColor, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{
    ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
    InitCommonControlsEx, LVIF_IMAGE, LVIF_STATE, LVN_COLUMNCLICK, LVN_GETDISPINFOW, NM_CUSTOMDRAW,
    NMHDR, NMLISTVIEW, NMLVCUSTOMDRAW, NMLVDISPINFOW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
    SystemParametersInfoForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VIRTUAL_KEY, VK_BACK, VK_CONTROL,
    VK_DOWN, VK_END, VK_F3, VK_F4, VK_F5, VK_F6, VK_HOME, VK_INSERT, VK_LEFT, VK_MENU, VK_NEXT,
    VK_PRIOR, VK_R, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA,
    GetClientRect, GetMessageTime, GetMessageW, GetWindowLongPtrW, HTCLIENT, IDC_ARROW, IDC_SIZEWE,
    LoadCursorW, MB_ICONERROR, MB_ICONWARNING, MB_OK, MSG, MessageBoxW, NONCLIENTMETRICSW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SPI_GETHIGHCONTRAST, SPI_GETNONCLIENTMETRICS,
    STN_CLICKED, SW_SHOWDEFAULT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetCursor, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WM_APP,
    WM_CAPTURECHANGED, WM_CHAR, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE,
    WM_NCDESTROY, WM_NOTIFY, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SIZE,
    WM_SYSCOLORCHANGE, WM_THEMECHANGED, WNDCLASSEXW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::fs_enum::FindFileEnumerator;
use crate::icons::{IconCache, IconMode, WM_APP_ICONS, destroy_list};
use crate::panel_view::{PanelView, Theme, column_sort_key};
use crate::shell;
use crate::watch::DirectoryWatcher;

const CLASS_NAME: PCWSTR = w!("FerrumNavigatorMain");

/// Posted by loader workers when results are waiting.
const WM_APP_RESULTS: u32 = WM_APP + 1;
/// Posted with a `Box<String>` in lParam to show an error.
const WM_APP_ERROR: u32 = WM_APP + 2;

/// Initial window size at 96 DPI.
const INITIAL_WIDTH: i32 = 1200;
const INITIAL_HEIGHT: i32 = 760;
/// Splitter gap at 96 DPI.
const SPLITTER: i32 = 6;

/// Creates the main window and runs the message loop until it closes.
pub fn run() -> Result<u8> {
    ensure_dpi_awareness();
    init_common_controls();
    if std::env::var_os("FERRUM_TIMINGS").is_some() {
        metrics::set_sink(|line| eprintln!("[timing] {line}"));
    }

    // SAFETY: a null module name returns the running executable's handle.
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();
    register_class(instance)?;
    let result = create_main_window(instance).and_then(|hwnd| {
        let app = App::create(hwnd, instance)?;
        let app = Box::into_raw(Box::new(app));
        // SAFETY: stores a pointer that stays valid until after the message
        // loop; WM_NCDESTROY clears it before the box is freed below.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize) };
        // SAFETY: `app` was just created from a live Box.
        unsafe { (*app).start(initial_locations()) };
        let outcome = message_loop();
        // SAFETY: the window is destroyed and its userdata cleared, so no
        // other reference to the App remains.
        drop(unsafe { Box::from_raw(app) });
        outcome
    });
    // SAFETY: the class's only window is gone once the loop returns.
    unsafe {
        let _ = UnregisterClassW(CLASS_NAME, Some(instance));
    }
    result
}

/// Shows a fatal startup error.
pub fn report_fatal(error: &windows::core::Error) {
    let text = HSTRING::from(format!(
        "{} could not start.\n\n{error}",
        ferrum_core::APP_NAME
    ));
    let caption = HSTRING::from(ferrum_core::APP_NAME);
    // SAFETY: both strings outlive the call; a null owner is allowed.
    unsafe {
        MessageBoxW(None, &text, &caption, MB_OK | MB_ICONERROR);
    }
}

/// `fn.exe [left] [right]`; defaults to the current directory and the profile.
fn initial_locations() -> [PathBuf; 2] {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from(r"C:\"));
    let home = std::env::var_os("USERPROFILE").map_or_else(|| current.clone(), PathBuf::from);
    let absolute = |path: PathBuf| std::path::absolute(&path).unwrap_or(path);
    let left = args.next().map_or_else(|| current.clone(), absolute);
    let right = args.next().map_or(home, absolute);
    [left, right]
}

struct App {
    hwnd: HWND,
    nav: RefCell<Navigator>,
    views: [PanelView; 2],
    theme: RefCell<Theme>,
    dpi: Cell<u32>,
    split: Cell<f32>,
    dragging: Cell<bool>,
    separator: String,
    icons: RefCell<IconCache>,
}

impl App {
    fn create(hwnd: HWND, instance: HINSTANCE) -> Result<Self> {
        // SAFETY: `hwnd` is the live main window.
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let views = [
            PanelView::create(hwnd, instance, Side::Left, dpi)?,
            PanelView::create(hwnd, instance, Side::Right, dpi)?,
        ];
        for view in &views {
            subclass_list(view, hwnd);
        }
        let theme = create_theme(dpi);
        for view in &views {
            view.set_font(theme.font);
        }

        // HWND is not Send; carry the raw value to the worker threads.
        let target = hwnd.0 as usize;
        let waker: Waker = Arc::new(move || {
            // SAFETY: posting to a destroyed window fails harmlessly.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_RESULTS,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        });
        Ok(Self {
            hwnd,
            nav: RefCell::new(Navigator::new(
                Arc::new(FindFileEnumerator),
                Some(Arc::new(DirectoryWatcher)),
                waker,
            )),
            views,
            theme: RefCell::new(theme),
            dpi: Cell::new(dpi),
            split: Cell::new(0.5),
            dragging: Cell::new(false),
            separator: crate::format::thousands_separator(),
            icons: RefCell::new(IconCache::new(IconMode::from_env(), hwnd)),
        })
    }

    /// Builds the icons for the current DPI and contrast and hands them to
    /// the panels.
    fn rebuild_icons(&self) {
        let size = self.scale(16);
        let high_contrast = self.theme.borrow().high_contrast;
        let Ok(mut icons) = self.icons.try_borrow_mut() else {
            return;
        };
        let (new, old) = icons.rebuild(size, high_contrast);
        drop(icons);
        // Setting the image list makes the lists ask for display info, which
        // borrows the cache again, so no borrow is held here.
        if let Some(list) = new {
            for view in &self.views {
                view.set_image_list(list);
            }
        }
        if let Some(old) = old {
            destroy_list(old);
        }
    }

    fn receive_icons(&self) {
        let Ok(mut icons) = self.icons.try_borrow_mut() else {
            return;
        };
        let repaint = icons.receive();
        drop(icons);
        for side in [Side::Left, Side::Right] {
            if repaint[side.index()] {
                self.view(side).repaint_rows();
            }
        }
    }

    fn start(&self, [left, right]: [PathBuf; 2]) {
        let effects = {
            let mut nav = self.nav.borrow_mut();
            let mut effects = nav.navigate(Side::Left, left, None);
            let right_effects = nav.navigate(Side::Right, right, None);
            let [_, right_change] = right_effects.panels;
            effects.panels[1].merge(right_change);
            effects
        };
        self.rebuild_icons();
        self.layout();
        self.apply(effects);
        // SAFETY: `self.hwnd` is the live main window.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWDEFAULT);
            let _ = UpdateWindow(self.hwnd);
            let _ = SetFocus(Some(self.views[0].list));
        }
    }

    fn view(&self, side: Side) -> &PanelView {
        &self.views[side.index()]
    }

    fn scale(&self, value: i32) -> i32 {
        value * self.dpi.get() as i32 / 96
    }

    fn layout(&self) {
        let mut client = RECT::default();
        // SAFETY: `self.hwnd` is live; `client` is a valid out-parameter.
        if unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() {
            return;
        }
        let bar = self.theme.borrow().bar_height;
        let gap = self.scale(SPLITTER);
        let width = client.right - client.left;
        let height = client.bottom - client.top;
        let left = (((width - gap).max(0)) as f32 * self.split.get()).round() as i32;
        self.views[0].layout(0, left, height, bar);
        self.views[1].layout(left + gap, (width - left - gap).max(0), height, bar);
    }

    /// Runs a command against the model and updates the controls.
    fn execute(&self, command: Command) {
        let started = Instant::now();
        let Ok(mut nav) = self.nav.try_borrow_mut() else {
            return;
        };
        let effects = nav.execute(command);
        drop(nav);
        self.apply(effects);
        if metrics::enabled() {
            metrics::log(format_args!(
                "command {command:?}: {:.3} ms in handler",
                started.elapsed().as_secs_f64() * 1000.0
            ));
        }
    }

    fn apply(&self, effects: Effects) {
        let focus_target = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            if let Ok(mut icons) = self.icons.try_borrow_mut() {
                for side in [Side::Left, Side::Right] {
                    if effects.panels[side.index()].location {
                        icons.reset(side);
                    }
                }
            }
            for side in [Side::Left, Side::Right] {
                self.view(side).apply(
                    &effects.panels[side.index()],
                    nav.panel(side),
                    &self.separator,
                );
            }
            if effects.active_changed {
                for side in [Side::Left, Side::Right] {
                    self.view(side).redraw_cursor(nav.panel(side));
                    // SAFETY: repaints a live static control.
                    let _ = unsafe { InvalidateRect(Some(self.view(side).path), None, true) };
                }
            }
            effects.active_changed.then(|| self.view(nav.active()).list)
        };
        // Focus changes call back into window_proc, so no borrow is held here.
        if let Some(list) = focus_target {
            // SAFETY: reads and moves keyboard focus between live windows of
            // this thread.
            unsafe {
                if GetFocus() != list {
                    let _ = SetFocus(Some(list));
                }
            }
        }
        if let Some(path) = effects.launch {
            let target = self.hwnd.0 as usize;
            shell::open(path, move |message| post_error(target, message));
        }
    }

    fn drain_results(&self) {
        let Ok(mut nav) = self.nav.try_borrow_mut() else {
            // Re-post so results are not stranded.
            // SAFETY: posting to our own live window.
            let _ = unsafe { PostMessageW(Some(self.hwnd), WM_APP_RESULTS, WPARAM(0), LPARAM(0)) };
            return;
        };
        let effects = nav.drain_results();
        drop(nav);
        self.apply(effects);
    }

    /// Maps a key in a panel list to a command. Returns false when unhandled.
    fn on_key(&self, side: Side, key: VIRTUAL_KEY) -> bool {
        // SAFETY: reads the keyboard state of the current message.
        let held = |vk: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(vk.0)) } < 0;
        let (ctrl, shift, alt) = (held(VK_CONTROL), held(VK_SHIFT), held(VK_MENU));
        if alt || shift {
            return false;
        }
        let page = self.view(side).page_rows();
        let command = match (key, ctrl) {
            (VK_UP, false) => Command::CursorUp,
            (VK_DOWN, false) => Command::CursorDown,
            (VK_PRIOR, false) => Command::PageUp(page),
            (VK_NEXT, false) => Command::PageDown(page),
            (VK_HOME, false) => Command::Home,
            (VK_END, false) => Command::End,
            (VK_TAB, false) => Command::SwitchPanel,
            (VK_RETURN, false) => Command::Open,
            (VK_BACK, false) => Command::GoParent,
            (VK_INSERT, false) => Command::ToggleMarkAndAdvance,
            (VK_R, true) => Command::Refresh,
            (VK_F3, true) => Command::SortBy(SortKey::Name),
            (VK_F4, true) => Command::SortBy(SortKey::Extension),
            (VK_F5, true) => Command::SortBy(SortKey::Modified),
            (VK_F6, true) => Command::SortBy(SortKey::Size),
            _ => return false,
        };
        self.execute(Command::Activate(side));
        self.execute(command);
        true
    }

    fn on_mouse_down(&self, side: Side, lparam: LPARAM, open: bool) {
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

    fn on_notify(&self, header: &NMHDR, lparam: LPARAM) -> Option<LRESULT> {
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
                            // The cursor bar gets the high-contrast variant.
                            let highlight = nav.active() == side
                                && index == panel.cursor()
                                && self.theme.try_borrow().is_ok_and(|t| t.high_contrast);
                            let mut icons = self.icons.try_borrow_mut().ok()?;
                            icons.icon(side, panel.location(), row, highlight)
                        })
                        .flatten();
                    // SAFETY: `info` is the structure the list just sent.
                    unsafe { PanelView::fill_display_info(info, panel, &self.separator, icon) };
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

    fn on_ctl_color_static(&self, hdc: HDC, control: HWND) -> Option<LRESULT> {
        let active = self.nav.try_borrow().ok()?.active();
        let side = [Side::Left, Side::Right]
            .into_iter()
            .find(|&s| self.view(s).path == control)?;
        let (text, back) = if side == active {
            (COLOR_HIGHLIGHTTEXT, COLOR_HIGHLIGHT)
        } else {
            (COLOR_BTNTEXT, COLOR_BTNFACE)
        };
        // SAFETY: `hdc` is the control's DC for this message; system brushes
        // are shared and never deleted.
        unsafe {
            SetTextColor(hdc, windows::Win32::Foundation::COLORREF(GetSysColor(text)));
            SetBkColor(hdc, windows::Win32::Foundation::COLORREF(GetSysColor(back)));
            Some(LRESULT(GetSysColorBrush(back).0 as isize))
        }
    }

    fn refresh_theme(&self) {
        let theme = create_theme(self.dpi.get());
        for view in &self.views {
            view.set_font(theme.font);
        }
        // Replacing drops the old theme, deleting fonts no control uses now.
        *self.theme.borrow_mut() = theme;
        self.rebuild_icons();
        self.layout();
        // SAFETY: repaints the live main window and its children.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, true) };
    }

    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_SIZE => {
                self.layout();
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
            WM_APP_ERROR => {
                // SAFETY: WM_APP_ERROR is only posted by `post_error`, which
                // leaks a Box<String> into lParam; ownership returns here.
                let message = unsafe { Box::from_raw(lparam.0 as *mut String) };
                let caption = HSTRING::from(ferrum_core::APP_NAME);
                // SAFETY: owner and strings are valid for the call.
                unsafe {
                    MessageBoxW(
                        Some(self.hwnd),
                        &HSTRING::from(*message),
                        &caption,
                        MB_OK | MB_ICONWARNING,
                    );
                }
                Some(LRESULT(0))
            }
            WM_CTLCOLORSTATIC => {
                self.on_ctl_color_static(HDC(wparam.0 as *mut _), HWND(lparam.0 as *mut _))
            }
            WM_COMMAND if (wparam.0 >> 16) as u32 == STN_CLICKED => {
                let control = HWND(lparam.0 as *mut _);
                if let Some(view) = self.views.iter().find(|v| v.path == control) {
                    // SAFETY: moves focus to a live list.
                    let _ = unsafe { SetFocus(Some(view.list)) };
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
                // SAFETY: loads and sets a shared system cursor.
                unsafe { SetCursor(LoadCursorW(None, IDC_SIZEWE).ok()) };
                Some(LRESULT(1))
            }
            WM_LBUTTONDOWN => {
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
            WM_DESTROY => {
                // SAFETY: posts WM_QUIT to this thread's queue.
                unsafe { PostQuitMessage(0) };
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

fn point(lparam: LPARAM) -> (i32, i32) {
    let x = i32::from((lparam.0 & 0xFFFF) as u16 as i16);
    let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
    (x, y)
}

fn post_error(target: usize, message: String) {
    let boxed = Box::into_raw(Box::new(message));
    // SAFETY: on success the UI thread takes ownership of the box in
    // WM_APP_ERROR; on failure it is reclaimed here.
    unsafe {
        if PostMessageW(
            Some(HWND(target as *mut _)),
            WM_APP_ERROR,
            WPARAM(0),
            LPARAM(boxed as isize),
        )
        .is_err()
        {
            drop(Box::from_raw(boxed));
        }
    }
}

fn create_theme(dpi: u32) -> Theme {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: `metrics` is a correctly sized out-parameter.
    let _ = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some((&raw mut metrics).cast()),
            0,
            dpi,
        )
    };
    let mut logfont = metrics.lfMessageFont;
    // SAFETY: `logfont` is a valid LOGFONTW; the fonts are deleted in Drop.
    let font = unsafe { CreateFontIndirectW(&logfont) };
    logfont.lfWeight = 700;
    // SAFETY: as above.
    let bold = unsafe { CreateFontIndirectW(&logfont) };

    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `contrast` is a correctly sized out-parameter.
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&raw mut contrast).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    let text_height = metrics.lfMessageFont.lfHeight.abs();
    Theme {
        font,
        bold,
        bar_height: text_height + text_height / 2 + 8 * dpi as i32 / 96,
        high_contrast: contrast.dwFlags.0 & HCF_HIGHCONTRASTON.0 != 0,
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        for font in [self.font, self.bold] {
            if !font.is_invalid() {
                // SAFETY: the fonts were created by `create_theme` and no
                // control uses them any more.
                let _ = unsafe { DeleteObject(font.into()) };
            }
        }
    }
}

fn subclass_list(view: &PanelView, main: HWND) {
    // SAFETY: installs a subclass on a live list; it is removed in the
    // list's WM_NCDESTROY.
    let _ = unsafe {
        SetWindowSubclass(
            view.list,
            Some(list_proc),
            view.side.index(),
            main.0 as usize,
        )
    };
}

/// Owns the list's input so native selection and focus only change through
/// the model: keys and clicks become commands; typing is ignored until quick
/// search exists.
unsafe extern "system" fn list_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    main: usize,
) -> LRESULT {
    let side = if id == 0 { Side::Left } else { Side::Right };
    // SAFETY: GWLP_USERDATA of the main window holds the App pointer, or zero
    // before creation and after WM_NCDESTROY.
    let app = unsafe { GetWindowLongPtrW(HWND(main as *mut _), GWLP_USERDATA) } as *const App;
    // SAFETY: when non-null, the App outlives every child window.
    let app = unsafe { app.as_ref() };
    let default = || {
        // SAFETY: forwards the unmodified message along the subclass chain.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    };
    match (msg, app) {
        (WM_NCDESTROY, _) => {
            // SAFETY: removes the subclass installed by `subclass_list`.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(list_proc), id) };
            default()
        }
        (WM_KEYDOWN, Some(app)) => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            let started = Instant::now();
            let handled = app.on_key(side, key);
            if handled && metrics::enabled() {
                // SAFETY: plain reads of the message clock.
                let queued = unsafe { GetTickCount().wrapping_sub(GetMessageTime() as u32) };
                metrics::log(format_args!(
                    "key {:#04x}: handler {:.3} ms, queued {queued} ms",
                    key.0,
                    started.elapsed().as_secs_f64() * 1000.0
                ));
            }
            // Left/Right scroll columns; every other key would let the list
            // change selection behind the model's back.
            if handled || !matches!(key, VK_LEFT | VK_RIGHT) {
                LRESULT(0)
            } else {
                default()
            }
        }
        (WM_CHAR, _) => LRESULT(0),
        (WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN, Some(app)) => {
            app.on_mouse_down(side, lparam, false);
            LRESULT(0)
        }
        (WM_LBUTTONDBLCLK, Some(app)) => {
            app.on_mouse_down(side, lparam, true);
            LRESULT(0)
        }
        (WM_SETFOCUS, Some(app)) => {
            let result = default();
            app.execute(Command::Activate(side));
            result
        }
        _ => default(),
    }
}

/// The embedded manifest already declares per-monitor v2 awareness. This call
/// covers builds without a manifest; with one it fails harmlessly.
fn ensure_dpi_awareness() {
    // SAFETY: called once, before any window is created.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

fn init_common_controls() {
    let icc = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_STANDARD_CLASSES | ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES,
    };
    // SAFETY: `icc` is fully initialised and lives across the call.
    let _ = unsafe { InitCommonControlsEx(&icc) };
}

fn register_class(instance: HINSTANCE) -> Result<()> {
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        // SAFETY: loads a predefined system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        // System colour index + 1 selects that system brush.
        hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut _),
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: `class` and the static class name outlive the call.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

fn create_main_window(instance: HINSTANCE) -> Result<HWND> {
    let title = HSTRING::from(ferrum_core::main_window_title());
    // SAFETY: the class is registered for `instance`; strings outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS_NAME,
            &title,
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance),
            None,
        )?
    };
    // SAFETY: `hwnd` is a live window owned by this thread.
    unsafe {
        let dpi = GetDpiForWindow(hwnd) as i32;
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            INITIAL_WIDTH * dpi / 96,
            INITIAL_HEIGHT * dpi / 96,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    Ok(hwnd)
}

fn message_loop() -> Result<u8> {
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid out-parameter.
        let status = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        match status.0 {
            -1 => return Err(windows::core::Error::from_thread()),
            0 => return Ok(u8::try_from(msg.wParam.0).unwrap_or(u8::MAX)),
            _ => {
                // SAFETY: `msg` was filled in by GetMessageW.
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: detaches the App; `run` frees it after the loop ends.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
    }
    // SAFETY: zero, or the App pointer stored by `run`, valid until cleared.
    let app = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const App).as_ref() };
    let handled = match app {
        Some(app) => app.handle(msg, wparam, lparam),
        None if msg == WM_DESTROY => {
            // SAFETY: posts WM_QUIT to this thread's queue.
            unsafe { PostQuitMessage(0) };
            Some(LRESULT(0))
        }
        None => None,
    };
    // SAFETY: forwards unhandled messages to the default procedure.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}
