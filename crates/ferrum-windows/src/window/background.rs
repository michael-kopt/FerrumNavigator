//! The background transfers: what runs without a window of its own, and what
//! waits in the queue. A bar in the main window tells how far they are, and
//! opens the list of them. Both only show and control them; the transfers
//! live in `transfer`.
//!
//! Threading contract: everything here runs on the UI thread. No `RefCell`
//! borrow is held while messages are sent to controls.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, DrawTextW, FillRect, FrameRect, HBRUSH, HFONT, IntersectClipRect, InvalidateRect,
    RestoreDC, SaveDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, LIST_VIEW_ITEM_STATE_FLAGS, LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH,
    LVCFMT_LEFT, LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVN_GETDISPINFOW, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_OWNERDATA, LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL, NM_DBLCLK,
    NMHDR, NMLVDISPINFOW, WC_BUTTONW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_OWNERDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetDlgItem, GetWindowLongPtrW, GetWindowRect, HMENU, IDC_ARROW, IsChild, IsDialogMessageW,
    LoadCursorW, MSG, MoveWindow, NONCLIENTMETRICSW, PostMessageW, RegisterClassExW,
    SPI_GETNONCLIENTMETRICS, SW_HIDE, SW_SHOW, SW_SHOWNA, SendMessageW, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow, WA_INACTIVE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DPICHANGED, WM_NCDESTROY,
    WM_NOTIFY, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME,
    WS_VISIBLE,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, Result, w};

use crate::app::panel_view::Theme;
use crate::window::transfer::{self, Control, Line};

/// Posted to the main window when a transfer went to the background.
pub const WM_APP_BACKGROUND: u32 = WM_APP + 46;

const CLASS: PCWSTR = w!("FerrumBackground");
const TIMER: usize = 1;

/// Esc.
const ID_CLOSE: u16 = 2;
const ID_LIST: u16 = 100;
const ID_PAUSE: u16 = 101;
const ID_START: u16 = 102;
const ID_SHOW: u16 = 103;
const ID_CANCEL: u16 = 104;

const COLUMNS: [(&str, i32); 4] = [("What", 70), ("From", 200), ("To", 200), ("Progress", 150)];

thread_local! {
    static OPEN: Cell<Option<HWND>> = const { Cell::new(None) };
}

struct Window {
    lines: RefCell<Vec<Line>>,
    font: Cell<HFONT>,
    last_focus: Cell<HWND>,
}

pub fn register_class() -> Result<()> {
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None)? };
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        // SAFETY: loads a predefined system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        hIcon: crate::app::chrome::app_icon(),
        hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as usize as *mut _),
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `class` and the static class name outlive the call.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

/// Tells the main window that a transfer went to the background.
pub fn changed(main: HWND) {
    // SAFETY: posting to a destroyed window fails harmlessly.
    let _ = unsafe { PostMessageW(Some(main), WM_APP_BACKGROUND, WPARAM(0), LPARAM(0)) };
}

/// The bar above the function keys, there as long as something runs in the
/// background. A click opens the list, by the id of that command.
#[derive(Debug)]
pub struct Bar {
    pub hwnd: HWND,
    shown: Cell<bool>,
    percent: Cell<u32>,
}

impl Bar {
    pub fn create(parent: HWND, instance: HINSTANCE, id: u16) -> Result<Self> {
        // SAFETY: `parent` is a live window; the id goes in the menu slot as
        // required for children.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                WC_BUTTONW,
                None,
                WS_CHILD | WINDOW_STYLE(BS_OWNERDRAW as u32),
                0,
                0,
                0,
                0,
                Some(parent),
                Some(HMENU(usize::from(id) as *mut _)),
                Some(instance),
                None,
            )?
        };
        Ok(Self {
            hwnd,
            shown: Cell::new(false),
            percent: Cell::new(0),
        })
    }

    pub fn shown(&self) -> bool {
        self.shown.get()
    }

    /// Reads the transfers again. Returns whether the bar came or went.
    pub fn refresh(&self) -> bool {
        let told = summary(&transfer::lines());
        let shown = told.is_some();
        if let Some((text, percent)) = told
            && (crate::app::panel_view::window_text(self.hwnd) != text
                || self.percent.get() != percent)
        {
            self.percent.set(percent);
            // SAFETY: sets the text of a live control and repaints it.
            unsafe {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from(text));
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
        if self.shown.replace(shown) == shown {
            return false;
        }
        // SAFETY: shows or hides a live control.
        let _ = unsafe { ShowWindow(self.hwnd, if shown { SW_SHOWNA } else { SW_HIDE }) };
        true
    }

    pub fn layout(&self, top: i32, width: i32, height: i32) {
        // SAFETY: moves a live control.
        let _ = unsafe { MoveWindow(self.hwnd, 0, top, width, height, true) };
    }

    /// Paints it for WM_DRAWITEM: filled as far as the work is, with the
    /// text over both parts.
    pub fn draw(&self, item: &DRAWITEMSTRUCT, theme: &Theme) {
        let (hdc, area) = (item.hDC, item.rcItem);
        let text = crate::app::panel_view::window_text(self.hwnd);
        let mut text: Vec<u16> = text.encode_utf16().collect();
        let done = area.left + (area.right - area.left) * self.percent.get().min(100) as i32 / 100;
        let palette = &theme.palette;
        let pad = (area.bottom - area.top) / 3;
        // SAFETY: `hdc` belongs to this control during the message, and is
        // left as it was; font and brushes are owned by the theme.
        unsafe {
            let before = SaveDC(hdc);
            SelectObject(hdc, theme.font.into());
            SetBkMode(hdc, TRANSPARENT);
            for (left, right, brush, color) in [
                (area.left, done, theme.brushes[0], palette.cursor_text),
                (done, area.right, theme.brushes[3], palette.text),
            ] {
                let part = RECT {
                    left,
                    right,
                    ..area
                };
                FillRect(hdc, &part, brush);
                let inside = SaveDC(hdc);
                IntersectClipRect(hdc, left, area.top, right, area.bottom);
                SetTextColor(hdc, color);
                let mut line = RECT {
                    left: area.left + pad,
                    right: area.right - pad,
                    ..area
                };
                DrawTextW(
                    hdc,
                    &mut text,
                    &mut line,
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
                let _ = RestoreDC(hdc, inside);
            }
            FrameRect(hdc, &area, theme.brushes[0]);
            let _ = RestoreDC(hdc, before);
        }
    }
}

/// What the bar says, and how far it is filled: the first transfer that
/// runs, and how many there are besides.
fn summary(lines: &[Line]) -> Option<(String, u32)> {
    let mut all = lines.iter().filter(|line| line.background);
    let first = all.clone().find(|line| !line.waiting).or(all.next())?;
    let more = lines.iter().filter(|line| line.background).count() - 1;
    let mut text = format!(
        "{}: {}  -  {} to {}",
        first.verb, first.state, first.from, first.to
    );
    if more > 0 {
        // First, where a narrow window does not cut it off.
        text = format!("(+{more}) {text}");
    }
    Some((text, first.percent))
}

/// Opens the list. It goes by itself after the last transfer.
pub fn open(main: HWND) {
    if let Some(hwnd) = made(main) {
        // SAFETY: shows and raises a live window of this thread.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(control(hwnd, ID_LIST)));
        }
    }
}

/// Gives the window its dialog keys; `true` means the message was handled.
pub fn translate(msg: &MSG) -> bool {
    // SAFETY: `msg` came from GetMessageW; only messages for the live window
    // of this thread, or its children, are taken.
    OPEN.get().is_some_and(|hwnd| unsafe {
        (hwnd == msg.hwnd || IsChild(hwnd, msg.hwnd).as_bool())
            && IsDialogMessageW(hwnd, msg).as_bool()
    })
}

/// The window, new or as it is.
fn made(main: HWND) -> Option<HWND> {
    if let Some(hwnd) = OPEN.get() {
        let window = window_of(hwnd)?;
        window.refresh(hwnd);
        return Some(hwnd);
    }
    create(main).ok()
}

fn create(main: HWND) -> Result<HWND> {
    // SAFETY: the class is registered and all strings outlive the calls. The
    // window's data is stored right after it was made and freed in
    // WM_NCDESTROY.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None)?;
        let mut near = RECT::default();
        let _ = GetWindowRect(main, &mut near);
        let dpi = GetDpiForWindow(main).max(96) as i32;
        let (width, height) = (680 * dpi / 96, 230 * dpi / 96);
        let edge = 24 * dpi / 96;
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            w!("Background transfers"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
            (near.right - width - edge).max(near.left),
            (near.bottom - height - edge).max(near.top),
            width,
            height,
            Some(main),
            None,
            Some(instance.into()),
            None,
        )?;
        let raw = Box::into_raw(Box::new(Window {
            lines: RefCell::default(),
            font: Cell::new(HFONT::default()),
            last_focus: Cell::new(HWND::default()),
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let tab = WS_TABSTOP.0;
        let list = tab | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SINGLESEL;
        for (id, class, text, style) in [
            (ID_LIST, WC_LISTVIEWW, w!(""), list),
            (ID_PAUSE, WC_BUTTONW, w!("&Pause"), tab),
            (ID_START, WC_BUTTONW, w!("&Start now"), tab),
            (ID_SHOW, WC_BUTTONW, w!("Show &window"), tab),
            (ID_CANCEL, WC_BUTTONW, w!("&Cancel transfer"), tab),
            (ID_CLOSE, WC_BUTTONW, w!("Close"), tab),
        ] {
            let edge = if id == ID_LIST {
                WS_EX_CLIENTEDGE
            } else {
                WINDOW_EX_STYLE::default()
            };
            let made = CreateWindowExW(
                edge,
                class,
                text,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                0,
                0,
                0,
                0,
                Some(hwnd),
                Some(HMENU(usize::from(id) as *mut _)),
                Some(instance.into()),
                None,
            );
            if let Err(error) = made {
                let _ = DestroyWindow(hwnd);
                return Err(error);
            }
        }
        SetTimer(
            Some(hwnd),
            TIMER,
            ferrum_core::tuning::numbers().background_update_ms as u32,
            None,
        );
        hwnd
    };
    OPEN.set(Some(hwnd));
    crate::ui::skin::dress(hwnd);
    crate::ui::accessible::name(control(hwnd, ID_LIST), "Transfers");
    let extended = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as usize;
    let wanted = extended as isize;
    send(hwnd, LVM_SETEXTENDEDLISTVIEWSTYLE, extended, wanted);
    for (index, (title, width)) in COLUMNS.iter().enumerate() {
        let mut title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let column = LVCOLUMNW {
            mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
            fmt: LVCFMT_LEFT,
            cx: *width,
            pszText: PWSTR(title.as_mut_ptr()),
            iSubItem: index as i32,
            ..Default::default()
        };
        let column = (&raw const column) as isize;
        send(hwnd, LVM_INSERTCOLUMNW, index, column);
    }
    if let Some(window) = window_of(hwnd) {
        window.update_font(hwnd);
        window.refresh(hwnd);
        layout(hwnd);
    }
    Ok(hwnd)
}

fn window_of<'a>(hwnd: HWND) -> Option<&'a Window> {
    // SAFETY: zero, or the pointer stored by `create`, valid until
    // WM_NCDESTROY clears it.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Window).as_ref() }
}

fn control(hwnd: HWND, id: u16) -> HWND {
    // SAFETY: looks up a child of a live window.
    unsafe { GetDlgItem(Some(hwnd), i32::from(id)) }.unwrap_or_default()
}

/// Sends to the list.
fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    let list = control(hwnd, ID_LIST);
    // SAFETY: sends to a live child; whatever `lparam` points to outlives
    // the call.
    unsafe { SendMessageW(list, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
}

fn scale(hwnd: HWND, value: i32) -> i32 {
    // SAFETY: reads the DPI of a live window.
    value * unsafe { GetDpiForWindow(hwnd) }.max(96) as i32 / 96
}

fn layout(hwnd: HWND) {
    let s = |v| scale(hwnd, v);
    let mut area = RECT::default();
    // SAFETY: measures a live window and moves its children.
    unsafe {
        let _ = GetClientRect(hwnd, &mut area);
        let (margin, gap, row) = (s(10), s(8), s(25));
        let width = area.right - 2 * margin;
        let list = (area.bottom - 2 * margin - gap - row).max(0);
        let _ = MoveWindow(control(hwnd, ID_LIST), margin, margin, width, list, true);
        let mut x = margin;
        for id in [ID_PAUSE, ID_START, ID_SHOW, ID_CANCEL, ID_CLOSE] {
            let y = margin + list + gap;
            let _ = MoveWindow(control(hwnd, id), x, y, s(115), row, true);
            x += s(115) + gap;
        }
        // The two paths share what the others leave.
        let rest = width - s(COLUMNS[0].1 + COLUMNS[3].1) - s(24);
        for (index, (_, fixed)) in COLUMNS.iter().enumerate() {
            let wide = match index {
                1 | 2 => (rest / 2).max(s(60)),
                _ => s(*fixed),
            };
            send(hwnd, LVM_SETCOLUMNWIDTH, index, wide as isize);
        }
    }
}

impl Window {
    /// Reads the transfers again; `false` when the last one has ended.
    fn refresh(&self, hwnd: HWND) -> bool {
        let lines = transfer::lines();
        let empty = lines.is_empty();
        let before = self.lines.replace(lines);
        if *self.lines.borrow() != before {
            let count = self.lines.borrow().len();
            if count != before.len() {
                let chosen = self.selected(hwnd);
                send(hwnd, LVM_SETITEMCOUNT, count, 0);
                if count > 0 {
                    // The same transfer stays selected, wherever it is now.
                    let id = chosen.and_then(|row| before.get(row)).map(|line| line.id);
                    let lines = self.lines.borrow();
                    let row = lines.iter().position(|line| Some(line.id) == id);
                    drop(lines);
                    select(hwnd, row.unwrap_or(0));
                }
            }
            // SAFETY: repaints a live control.
            let _ = unsafe { InvalidateRect(Some(control(hwnd, ID_LIST)), None, false) };
        }
        self.enable_buttons(hwnd);
        before.is_empty() || !empty
    }

    fn selected(&self, hwnd: HWND) -> Option<usize> {
        let next = LVNI_SELECTED as isize;
        usize::try_from(send(hwnd, LVM_GETNEXTITEM, usize::MAX, next)).ok()
    }

    fn enable_buttons(&self, hwnd: HWND) {
        let row = self.selected(hwnd);
        let line = row.and_then(|row| self.lines.borrow().get(row).cloned());
        let waiting = line.as_ref().map(|line| line.waiting);
        for (id, on) in [
            (ID_PAUSE, waiting == Some(false)),
            (ID_START, waiting == Some(true)),
            (ID_SHOW, waiting == Some(false)),
            (ID_CANCEL, line.is_some()),
        ] {
            // SAFETY: enables or disables a live child.
            let _ = unsafe { EnableWindow(control(hwnd, id), on) };
        }
        let paused = line.is_some_and(|line| line.paused);
        let text = if paused { "&Resume" } else { "&Pause" };
        let pause = control(hwnd, ID_PAUSE);
        if crate::app::panel_view::window_text(pause) != text {
            // SAFETY: sets the text of a live child.
            let _ = unsafe { SetWindowTextW(pause, &HSTRING::from(text)) };
        }
    }

    fn command(&self, hwnd: HWND, id: u16) {
        let what = match id {
            ID_PAUSE => Control::Pause,
            ID_START => Control::Start,
            ID_SHOW => Control::Show,
            ID_CANCEL => Control::Cancel,
            ID_CLOSE => {
                // SAFETY: destroys this thread's window; WM_NCDESTROY frees
                // its data, which is not used after this.
                let _ = unsafe { DestroyWindow(hwnd) };
                return;
            }
            _ => return,
        };
        let row = self.selected(hwnd);
        let id = row.and_then(|row| self.lines.borrow().get(row).map(|line| line.id));
        if let Some(id) = id {
            transfer::control(id, what);
            self.refresh(hwnd);
        }
    }

    fn fill(&self, info: &mut NMLVDISPINFOW) {
        if (info.item.mask & LVIF_TEXT).0 == 0 || info.item.cchTextMax <= 0 {
            return;
        }
        let lines = self.lines.borrow();
        let row = usize::try_from(info.item.iItem).ok();
        let Some(line) = row.and_then(|row| lines.get(row)) else {
            return;
        };
        let text = match info.item.iSubItem {
            0 => line.verb,
            1 => &line.from,
            2 => &line.to,
            _ => &line.state,
        };
        let room = info.item.cchTextMax as usize - 1;
        let wide: Vec<u16> = text.encode_utf16().take(room).chain([0]).collect();
        // SAFETY: the list supplies a buffer of `cchTextMax` characters and
        // at most that many are written.
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), info.item.pszText.0, wide.len());
        }
    }

    fn update_font(&self, hwnd: HWND) {
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        // SAFETY: `metrics` is a correctly sized out-parameter; the font is
        // owned here and deleted when replaced or when the window goes.
        unsafe {
            let _ = SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some((&raw mut metrics).cast()),
                0,
                GetDpiForWindow(hwnd).max(96),
            );
            let font = CreateFontIndirectW(&metrics.lfMessageFont);
            for id in [ID_LIST, ID_PAUSE, ID_START, ID_SHOW, ID_CANCEL, ID_CLOSE] {
                let (font, redraw) = (WPARAM(font.0 as usize), LPARAM(1));
                SendMessageW(control(hwnd, id), WM_SETFONT, Some(font), Some(redraw));
            }
            let old = self.font.replace(font);
            if !old.is_invalid() {
                let _ = DeleteObject(old.into());
            }
        }
    }
}

fn select(hwnd: HWND, row: usize) {
    let state = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
    let item = LVITEMW {
        mask: LVIF_STATE,
        state,
        stateMask: state,
        ..Default::default()
    };
    send(hwnd, LVM_SETITEMSTATE, row, (&raw const item) as isize);
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        OPEN.set(None);
        // SAFETY: takes back the box stored by `create`; nothing refers to
        // it once the userdata is cleared.
        unsafe {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Window;
            if !ptr.is_null() {
                let window = Box::from_raw(ptr);
                let _ = DeleteObject(window.font.get().into());
            }
        }
    }
    if let Some(window) = window_of(hwnd)
        && window.handle(hwnd, msg, wparam, lparam)
    {
        return LRESULT(0);
    }
    // SAFETY: forwards unhandled messages to the default procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

impl Window {
    /// Returns whether the message was handled. After a command `self` may
    /// be gone.
    fn handle(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
        match msg {
            WM_COMMAND if wparam.0 >> 16 == 0 => self.command(hwnd, (wparam.0 & 0xFFFF) as u16),
            WM_CLOSE => self.command(hwnd, ID_CLOSE),
            WM_TIMER if wparam.0 == TIMER => {
                if !self.refresh(hwnd) {
                    self.command(hwnd, ID_CLOSE);
                }
            }
            WM_SIZE => layout(hwnd),
            WM_DPICHANGED => {
                self.update_font(hwnd);
                layout(hwnd);
            }
            // Like a dialog: the focus comes back to the control that had it.
            WM_ACTIVATE => {
                // SAFETY: focus calls on this thread's windows.
                unsafe {
                    if wparam.0 as u32 & 0xFFFF == WA_INACTIVE {
                        let focused = GetFocus();
                        if IsChild(hwnd, focused).as_bool() {
                            self.last_focus.set(focused);
                        }
                    } else {
                        let last = self.last_focus.get();
                        let list = control(hwnd, ID_LIST);
                        let _ = SetFocus(Some(if last.is_invalid() { list } else { last }));
                    }
                }
            }
            WM_NOTIFY => {
                // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
                let header = unsafe { &*(lparam.0 as *const NMHDR) };
                match header.code {
                    // SAFETY: for this notification lParam is an
                    // NMLVDISPINFOW that the list owns for this call.
                    LVN_GETDISPINFOW => self.fill(unsafe { &mut *(lparam.0 as *mut _) }),
                    NM_DBLCLK => self.command(hwnd, ID_SHOW),
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_tells_of_the_first_that_runs() {
        let line = |id, percent, background, waiting| Line {
            id,
            verb: "Copy",
            from: format!("a{id}"),
            to: "b".to_owned(),
            state: if waiting {
                "waiting".to_owned()
            } else {
                format!("{percent} %")
            },
            percent,
            background,
            waiting,
            paused: false,
        };
        assert_eq!(summary(&[]), None);
        // One with a window of its own needs no bar.
        assert_eq!(summary(&[line(1, 30, false, false)]), None);
        let told = |text: &str, percent| Some((text.to_owned(), percent));
        let (waits, runs) = (line(2, 0, true, true), line(3, 40, true, false));
        assert_eq!(
            summary(std::slice::from_ref(&waits)),
            told("Copy: waiting  -  a2 to b", 0)
        );
        assert_eq!(
            summary(&[line(1, 30, false, false), waits, runs]),
            told("(+1) Copy: 40 %  -  a3 to b", 40)
        );
    }
}
