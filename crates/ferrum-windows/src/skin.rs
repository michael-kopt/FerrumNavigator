//! The colors of the main window for the other windows: those that ask,
//! show progress, find, rename and synchronize.
//!
//! They consist of controls that Windows draws. Most of them have a dark
//! version or take the colors they are told. The rest is drawn here: the
//! texts of check boxes and frames, lines, and status bars. With a contrast
//! theme everything stays as Windows does it.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS,
    DT_HIDEPREFIX, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawFocusRect,
    DrawTextW, EndPaint, FillRect, FrameRect, GetWindowDC, HBRUSH, HDC, HFONT, HGDIOBJ,
    PAINTSTRUCT, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow, ReleaseDC,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    BP_CHECKBOX, BP_RADIOBUTTON, CDDS_PREPAINT, CDIS_DISABLED, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED,
    CDRF_SKIPDEFAULT, COMBOBOXINFO, CloseThemeData, DrawThemeBackground, GetComboBoxInfo,
    GetThemePartSize, LVM_GETHEADER, LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR,
    NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR, OpenThemeData, SetWindowTheme, TS_DRAW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GWL_STYLE, GetClassNameW, GetClientRect, GetParent, GetWindowLongPtrW,
    GetWindowRect, SendMessageW, WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_GETFONT, WM_NCDESTROY, WM_NCPAINT,
    WM_NOTIFY, WM_PAINT, WM_QUERYUISTATE,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::dark;
use crate::panel_view::{Palette, window_text};

const BM_GETCHECK: u32 = 0x00F0;
const SB_GETPARTS: u32 = 0x0406;
const SB_GETRECT: u32 = 0x040A;
const SB_GETTEXTLENGTHW: u32 = 0x040C;
const SB_GETTEXTW: u32 = 0x040D;
/// Told apart from the subclasses of the windows themselves.
const SUBCLASS: usize = 0xFE;
const UISF_HIDEFOCUS: isize = 1;
const UISF_HIDEACCEL: isize = 2;

struct Skin {
    palette: Palette,
    ground: HBRUSH,
    field: HBRUSH,
}

thread_local! {
    static NOW: RefCell<Option<Skin>> = const { RefCell::new(None) };
    /// The windows that follow, and whether each has its ground from here.
    static WINDOWS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static HIGH_CONTRAST: Cell<bool> = const { Cell::new(true) };
}

/// Takes over the colors of the main window, also for windows that are open.
pub fn set(palette: Palette) {
    HIGH_CONTRAST.set(palette.shade.is_none());
    // SAFETY: the brushes are kept until the next ones replace them.
    let new = unsafe {
        Skin {
            palette,
            ground: CreateSolidBrush(palette.bar),
            field: CreateSolidBrush(palette.window),
        }
    };
    if let Some(old) = NOW.replace(Some(new)) {
        // SAFETY: no message is being painted with them now.
        unsafe {
            let _ = DeleteObject(old.ground.into());
            let _ = DeleteObject(old.field.into());
        }
    }
    for hwnd in WINDOWS.with_borrow(Clone::clone) {
        color(hwnd);
        let all = RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN;
        // SAFETY: repaints a live window of this thread.
        let _ = unsafe { RedrawWindow(Some(hwnd), None, None, all) };
    }
}

pub fn palette() -> Palette {
    NOW.with_borrow(|now| now.as_ref().map(|skin| skin.palette))
        .unwrap_or_else(Palette::high_contrast)
}

fn is_dark() -> bool {
    palette().is_dark()
}

/// A color for text on the ground of lists, in a lighter version for Dark.
pub fn shaded(light: COLORREF, dark: COLORREF) -> COLORREF {
    if is_dark() { dark } else { light }
}

fn brushes() -> Option<(Palette, HBRUSH, HBRUSH)> {
    if HIGH_CONTRAST.get() {
        return None;
    }
    NOW.with_borrow(|now| now.as_ref().map(|s| (s.palette, s.ground, s.field)))
}

/// Gives a window that has all its controls the colors, now and whenever
/// they change.
pub fn dress(hwnd: HWND) {
    // SAFETY: a subclass on a live window of this thread, removed in its
    // WM_NCDESTROY.
    let _ = unsafe { SetWindowSubclass(hwnd, Some(window_proc), SUBCLASS, 0) };
    WINDOWS.with_borrow_mut(|windows| windows.push(hwnd));
    for child in children(hwnd) {
        if kind(child) != Kind::Other {
            // SAFETY: as above, for a control.
            let _ = unsafe { SetWindowSubclass(child, Some(child_proc), SUBCLASS, 0) };
        }
    }
    color(hwnd);
}

fn children(hwnd: HWND) -> Vec<HWND> {
    extern "system" fn each(child: HWND, found: LPARAM) -> BOOL {
        // SAFETY: the vector below, which outlives the enumeration.
        unsafe { (*(found.0 as *mut Vec<HWND>)).push(child) };
        true.into()
    }
    let mut found: Vec<HWND> = Vec::new();
    // SAFETY: the callback gets the vector only during this call.
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(each), LPARAM(&raw mut found as isize));
        // Not the parts of the controls.
        found.retain(|child| GetParent(*child).is_ok_and(|parent| parent == hwnd));
    }
    found
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A check box or radio button.
    Check,
    Frame,
    Line,
    Status,
    List,
    Other,
}

fn class_of(hwnd: HWND) -> String {
    let mut name = [0; 64];
    // SAFETY: the buffer is passed with its length.
    let len = unsafe { GetClassNameW(hwnd, &mut name) };
    String::from_utf16_lossy(&name[..len.max(0) as usize]).to_lowercase()
}

fn kind(hwnd: HWND) -> Kind {
    // SAFETY: reads the style of a control.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    match class_of(hwnd).as_str() {
        // Those that look like push buttons are drawn by Windows.
        "button" if style & 0x1000 != 0 => Kind::Other,
        "button" => match style & 0xF {
            2..=6 | 9 => Kind::Check,
            7 => Kind::Frame,
            _ => Kind::Other,
        },
        "static" if style & 0x1F == 0x10 => Kind::Line,
        "msctls_statusbar32" => Kind::Status,
        "syslistview32" => Kind::List,
        _ => Kind::Other,
    }
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: the messages used here carry plain values, or pointers that
    // are valid for the call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
}

fn color(hwnd: HWND) {
    let palette = palette();
    let dark = palette.is_dark();
    dark::frame(hwnd, dark);
    dark::control(hwnd, dark);
    for child in children(hwnd) {
        match class_of(child).as_str() {
            "syslistview32" => {
                dark::control(child, dark);
                let header = HWND(send(child, LVM_GETHEADER, 0, 0) as *mut _);
                dark::header(header, dark);
                for (msg, color) in [
                    (LVM_SETBKCOLOR, palette.window),
                    (LVM_SETTEXTBKCOLOR, palette.window),
                    (LVM_SETTEXTCOLOR, palette.text),
                ] {
                    send(child, msg, 0, color.0 as isize);
                }
            }
            "combobox" => {
                field(child, dark);
                let mut info = COMBOBOXINFO {
                    cbSize: size_of::<COMBOBOXINFO>() as u32,
                    ..Default::default()
                };
                // SAFETY: a correctly sized out-parameter.
                if unsafe { GetComboBoxInfo(child, &mut info) }.is_ok() {
                    dark::control(info.hwndList, dark);
                }
            }
            "edit" => {
                const ES_MULTILINE: isize = 4;
                // SAFETY: reads the style of a control.
                let style = unsafe { GetWindowLongPtrW(child, GWL_STYLE) };
                if style & ES_MULTILINE != 0 {
                    // For its scroll bars.
                    dark::control(child, dark);
                } else {
                    field(child, dark);
                }
            }
            "static" => {}
            _ => dark::control(child, dark),
        }
    }
}

/// The look of a field to type in.
fn field(hwnd: HWND, dark: bool) {
    let name = if dark {
        w!("DarkMode_CFD")
    } else {
        PCWSTR::null()
    };
    // SAFETY: a static name, or null for the usual look, on a live control.
    let _ = unsafe { SetWindowTheme(hwnd, name, PCWSTR::null()) };
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: forwards the unmodified message along the subclass chain.
    let default = || unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    if msg == WM_NCDESTROY {
        WINDOWS.with_borrow_mut(|windows| windows.retain(|w| *w != hwnd));
        // SAFETY: removes the subclass installed by `dress`.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(window_proc), id) };
        return default();
    }
    let Some((palette, ground, fields)) = brushes() else {
        return default();
    };
    let hdc = HDC(wparam.0 as *mut _);
    let colors = |text: COLORREF, back: COLORREF, brush: HBRUSH| {
        // SAFETY: the control's DC for this message; the brush is kept.
        unsafe {
            SetTextColor(hdc, text);
            SetBkColor(hdc, back);
        }
        LRESULT(brush.0 as isize)
    };
    match msg {
        WM_ERASEBKGND => {
            let mut area = RECT::default();
            // SAFETY: fills the live window through the DC of this message.
            unsafe {
                let _ = GetClientRect(hwnd, &mut area);
                FillRect(hdc, &area, ground);
            }
            LRESULT(1)
        }
        // An edit that cannot be changed asks as if it were a label.
        WM_CTLCOLORSTATIC if palette.is_dark() && class_of(HWND(lparam.0 as *mut _)) == "edit" => {
            colors(palette.text, palette.window, fields)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLORDLG => {
            colors(palette.bar_text, palette.bar, ground)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX if palette.is_dark() => {
            colors(palette.text, palette.window, fields)
        }
        WM_NOTIFY if palette.is_dark() => {
            // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.code == NM_CUSTOMDRAW && kind(header.hwndFrom) == Kind::Check {
                // SAFETY: this notification carries an NMCUSTOMDRAW.
                let draw = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
                if draw.dwDrawStage == CDDS_PREPAINT {
                    draw_check(draw, &palette, ground);
                    return LRESULT(CDRF_SKIPDEFAULT as isize);
                }
            }
            default()
        }
        _ => default(),
    }
}

/// A check box or radio button: its dark theme leaves the text black.
fn draw_check(draw: &NMCUSTOMDRAW, palette: &Palette, ground: HBRUSH) {
    let button = draw.hdr.hwndFrom;
    // SAFETY: reads a style and the DPI of a live control.
    let (style, dpi) = unsafe {
        let style = GetWindowLongPtrW(button, GWL_STYLE);
        (style, GetDpiForWindow(button).max(96) as i32)
    };
    let part = match style & 0xF {
        4 | 9 => BP_RADIOBUTTON,
        _ => BP_CHECKBOX,
    };
    let has = |state| draw.uItemState.0 & state != 0;
    let disabled = has(CDIS_DISABLED.0);
    let mut state = match () {
        _ if disabled => 4,
        _ if has(CDIS_SELECTED.0) => 3,
        _ if has(CDIS_HOT.0) => 2,
        _ => 1,
    };
    if send(button, BM_GETCHECK, 0, 0) == 1 {
        state += 4;
    }
    let hidden = send(button, WM_QUERYUISTATE, 0, 0);
    let mut text: Vec<u16> = window_text(button).encode_utf16().collect();
    // SAFETY: draws into the DC of this notification; the theme is closed
    // and what was selected is put back.
    unsafe {
        FillRect(draw.hdc, &draw.rc, ground);
        let mut size = SIZE {
            cx: 13 * dpi / 96,
            cy: 13 * dpi / 96,
        };
        let theme = OpenThemeData(Some(button), w!("Button"));
        if !theme.is_invalid() {
            if let Ok(real) = GetThemePartSize(theme, Some(draw.hdc), part.0, state, None, TS_DRAW)
            {
                size = real;
            }
            let top = (draw.rc.top + draw.rc.bottom - size.cy) / 2;
            let place = RECT {
                left: draw.rc.left,
                top,
                right: draw.rc.left + size.cx,
                bottom: top + size.cy,
            };
            let _ = DrawThemeBackground(theme, draw.hdc, part.0, state, &place, None);
            let _ = CloseThemeData(theme);
        }
        let font = HGDIOBJ(send(button, WM_GETFONT, 0, 0) as *mut _);
        let old = SelectObject(draw.hdc, font);
        SetBkMode(draw.hdc, TRANSPARENT);
        SetTextColor(
            draw.hdc,
            if disabled {
                palette.dim
            } else {
                palette.bar_text
            },
        );
        let mut flags: DRAW_TEXT_FORMAT = DT_LEFT | DT_SINGLELINE | DT_VCENTER;
        if hidden & UISF_HIDEACCEL != 0 {
            flags |= DT_HIDEPREFIX;
        }
        let mut place = RECT {
            left: draw.rc.left + size.cx + 4 * dpi / 96,
            ..draw.rc
        };
        DrawTextW(draw.hdc, &mut text, &mut place, flags);
        if has(CDIS_FOCUS.0) && hidden & UISF_HIDEFOCUS == 0 {
            let mut around = place;
            DrawTextW(draw.hdc, &mut text, &mut around, flags | DT_CALCRECT);
            let height = around.bottom - around.top;
            around.top = (place.top + place.bottom - height) / 2;
            around.bottom = around.top + height;
            around.left -= 1;
            around.right += 1;
            let _ = DrawFocusRect(draw.hdc, &around);
        }
        SelectObject(draw.hdc, old);
    }
}

unsafe extern "system" fn child_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: forwards the unmodified message along the subclass chain.
    let default = || unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    if msg == WM_NCDESTROY {
        // SAFETY: removes the subclass installed by `dress`.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(child_proc), id) };
        return default();
    }
    if !matches!(msg, WM_PAINT | WM_NCPAINT | WM_ERASEBKGND | WM_NOTIFY) {
        return default();
    }
    let Some((palette, ground, _)) = brushes() else {
        return default();
    };
    match (msg, kind(hwnd)) {
        (WM_NCPAINT, Kind::Line) => {
            // Its edge is all there is of it.
            // SAFETY: draws on a live control through its own DC, which is
            // given back; the brush is deleted.
            unsafe {
                let mut area = RECT::default();
                let _ = GetWindowRect(hwnd, &mut area);
                let hdc = GetWindowDC(Some(hwnd));
                let edge = CreateSolidBrush(edge(&palette));
                let line = RECT {
                    right: area.right - area.left,
                    bottom: area.bottom - area.top,
                    ..Default::default()
                };
                FillRect(hdc, &line, edge);
                let _ = DeleteObject(edge.into());
                ReleaseDC(Some(hwnd), hdc);
            }
            LRESULT(0)
        }
        (WM_PAINT, Kind::Frame | Kind::Line) => {
            paint(hwnd, |hdc, area| {
                draw_frame(hwnd, hdc, area, &palette, ground)
            });
            LRESULT(0)
        }
        (WM_PAINT, Kind::Status) => {
            paint(hwnd, |hdc, area| {
                draw_status(hwnd, hdc, area, &palette, ground)
            });
            LRESULT(0)
        }
        (WM_ERASEBKGND, Kind::Status) => LRESULT(1),
        // From the column header, which asks its parent.
        (WM_NOTIFY, Kind::List) if palette.is_dark() => {
            // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.code != NM_CUSTOMDRAW {
                return default();
            }
            // SAFETY: this notification carries an NMCUSTOMDRAW.
            let draw = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
            LRESULT(dark::draw_header(draw, Some(palette.bar_text), false) as isize)
        }
        _ => default(),
    }
}

fn paint(hwnd: HWND, draw: impl FnOnce(HDC, RECT)) {
    let mut paint = PAINTSTRUCT::default();
    let mut area = RECT::default();
    // SAFETY: paints a live control of this thread in its own font, which
    // stays selected only until the DC is given back.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut paint);
        let _ = GetClientRect(hwnd, &mut area);
        let font = HFONT(send(hwnd, WM_GETFONT, 0, 0) as *mut _);
        let old = SelectObject(hdc, font.into());
        draw(hdc, area);
        SelectObject(hdc, old);
        let _ = EndPaint(hwnd, &paint);
    }
}

/// Between the ground and the texts.
fn edge(palette: &Palette) -> COLORREF {
    if palette.is_dark() {
        COLORREF(0x0058_5250)
    } else {
        COLORREF(0x00B0_B0B0)
    }
}

/// The frame around a group with its title, or a line.
fn draw_frame(hwnd: HWND, hdc: HDC, area: RECT, palette: &Palette, ground: HBRUSH) {
    // SAFETY: draws into the DC of the paint message; the brush is deleted.
    unsafe {
        let edge = CreateSolidBrush(edge(palette));
        if kind(hwnd) == Kind::Line {
            FillRect(hdc, &area, edge);
        } else {
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let mut text: Vec<u16> = window_text(hwnd).encode_utf16().collect();
            let mut title = RECT::default();
            let flags = DT_LEFT | DT_SINGLELINE;
            DrawTextW(hdc, &mut text, &mut title, flags | DT_CALCRECT);
            let (width, height) = (title.right, title.bottom);
            let frame = RECT {
                top: area.top + height / 2,
                ..area
            };
            FrameRect(hdc, &frame, edge);
            if !text.is_empty() {
                let left = area.left + 8 * dpi / 96;
                let gap = 2 * dpi / 96;
                let mut title = RECT {
                    left: left - gap,
                    top: area.top,
                    right: left + width + gap,
                    bottom: area.top + height,
                };
                FillRect(hdc, &title, ground);
                title.left = left;
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, palette.bar_text);
                DrawTextW(hdc, &mut text, &mut title, flags);
            }
        }
        let _ = DeleteObject(edge.into());
    }
}

fn draw_status(hwnd: HWND, hdc: HDC, area: RECT, palette: &Palette, ground: HBRUSH) {
    // SAFETY: draws into the DC of the paint message; the control fills in
    // a rectangle and a text of the length it gave.
    unsafe {
        FillRect(hdc, &area, ground);
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, palette.bar_text);
        for part in 0..send(hwnd, SB_GETPARTS, 0, 0).max(1) as usize {
            let mut place = RECT::default();
            send(hwnd, SB_GETRECT, part, &raw mut place as isize);
            let length = (send(hwnd, SB_GETTEXTLENGTHW, part, 0) & 0xFFFF) as usize;
            let mut text = vec![0u16; length + 1];
            send(hwnd, SB_GETTEXTW, part, text.as_mut_ptr() as isize);
            text.truncate(length);
            // As Windows does: a tab in front centers, two put it at the right.
            let tabs = text.iter().take_while(|c| **c == 9).count().min(2);
            let across = match tabs {
                0 => DT_LEFT,
                1 => DT_CENTER,
                _ => windows::Win32::Graphics::Gdi::DT_RIGHT,
            };
            place.left += 4;
            place.right -= 4;
            let flags = across | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
            if text.len() > tabs {
                DrawTextW(hdc, &mut text[tabs..], &mut place, flags);
            }
        }
    }
}
