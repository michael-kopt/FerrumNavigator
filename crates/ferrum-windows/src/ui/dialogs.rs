//! Small helpers of the tool windows: a menu under a button, a window with a
//! text to read, and the choice of a range of characters.

use std::cell::{Cell, RefCell};

use ferrum_core::jobs::rename::range_text;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontIndirectW, CreateSolidBrush, DT_CALCRECT, DT_EDITCONTROL, DT_NOPREFIX,
    DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, FillRect, GetCurrentObject, GetDC,
    GetMonitorInfoW, GetObjectW, HDC, HGDIOBJ, LOGFONTW, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow, OBJ_FONT, PAINTSTRUCT, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_GETSEL, EM_SETSEL, LVM_GETCOLUMNWIDTH, LVM_SETCOLUMNWIDTH, WC_BUTTONW,
    WC_EDITW, WC_STATICW,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, SetFocus, VK_CONTROL,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DLGTEMPLATE, DM_SETDEFID, DS_CENTER, DS_SETFONT,
    DestroyMenu, DialogBoxIndirectParamW, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_NOHIDESEL, ES_READONLY, EndDialog, GWL_EXSTYLE, GWL_STYLE, GWLP_USERDATA, GetClientRect,
    GetDlgItem, GetParent, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, HMENU, LBN_DBLCLK,
    MB_ICONWARNING, MF_GRAYED, MF_SEPARATOR, MF_STRING, MapDialogRect, MoveWindow, SM_CXVSCROLL,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenuEx, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_COMMAND, WM_DRAWITEM, WM_ERASEBKGND, WM_GETFONT, WM_INITDIALOG, WM_KEYDOWN,
    WM_NCDESTROY, WM_PAINT, WM_SETFONT, WM_SETICON, WM_TIMER, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_HSCROLL, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::window::find::{checked, get_text};

const BM_SETCHECK: u32 = 0x00F1;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_YES: u16 = 6;
const ID_NO: u16 = 7;
/// The text of a message, as in the message boxes of Windows.
const ID_MESSAGE: u16 = 0xFFFF;
const ID_TEXT: u16 = 101;
const ID_RESULT: u16 = 102;

const SS_NOPREFIX: u32 = 0x0080;
/// Three of them.
const ID_CHOICE: u16 = 110;

pub enum MenuItem<'a> {
    Item(&'a str),
    /// Cannot be chosen now.
    Off(&'a str),
    Line,
}

/// Shows a menu at a point of the screen and returns the index of what was
/// chosen. Runs a modal loop: hold no borrows.
pub fn menu_at(owner: HWND, (x, y): (i32, i32), items: &[MenuItem]) -> Option<usize> {
    // SAFETY: shows a menu made here, then destroys it; its strings outlive
    // the calls that copy them.
    let chosen = unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (index, item) in items.iter().enumerate() {
            let _ = match item {
                MenuItem::Item(text) => {
                    AppendMenuW(menu, MF_STRING, index + 1, &HSTRING::from(*text))
                }
                MenuItem::Off(text) => {
                    AppendMenuW(menu, MF_GRAYED, index + 1, &HSTRING::from(*text))
                }
                MenuItem::Line => AppendMenuW(menu, MF_SEPARATOR, 0, None),
            };
        }
        let flags = (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0;
        let chosen = TrackPopupMenuEx(menu, flags, x, y, owner, None).0;
        let _ = DestroyMenu(menu);
        chosen
    };
    usize::try_from(chosen).ok()?.checked_sub(1)
}

/// The same under a button.
pub fn menu_below(owner: HWND, button: HWND, items: &[MenuItem]) -> Option<usize> {
    let mut at = RECT::default();
    // SAFETY: an out-parameter for a live control.
    let _ = unsafe { GetWindowRect(button, &mut at) };
    menu_at(owner, (at.left, at.bottom), items)
}

pub enum Event<'a> {
    Command(u16),
    /// A double click on an item of a list.
    Double(u16),
    Tick,
    /// A control that is drawn by the program.
    Draw(&'a DRAWITEMSTRUCT),
}

pub struct Dialog<'a> {
    pub title: &'a str,
    pub build: &'a dyn Fn(HWND),
    pub on: &'a dyn Fn(HWND, Event),
    /// Asked when OK is pressed; `false` leaves the window open.
    pub ready: &'a dyn Fn(HWND) -> bool,
    /// The same for Cancel and Esc.
    pub leave: &'a dyn Fn(HWND) -> bool,
}

/// Runs a modal dialog of a size in dialog units. Returns whether it was
/// left with OK; `on` hears of that first.
pub fn run(owner: HWND, size: (i16, i16), dialog: &Dialog) -> bool {
    run_to_end(owner, size, dialog) == ID_OK as isize
}

/// The same, with the id of the button that ended it.
fn run_to_end(owner: HWND, size: (i16, i16), dialog: &Dialog) -> isize {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WINDOW_STYLE((DS_SETFONT | DS_CENTER) as u32);
    // The template: no menu, the usual class, no title yet, and the font.
    // The controls are made in WM_INITDIALOG.
    let mut words: Vec<u16> = Vec::new();
    for value in [style.0, 0] {
        words.extend([value as u16, (value >> 16) as u16]);
    }
    words.extend([0, 0, 0, size.0 as u16, size.1 as u16, 0, 0, 0, 9]);
    words.extend("Segoe UI\0".encode_utf16());
    let template: Vec<u32> = words
        .chunks(2)
        .map(|pair| u32::from(pair[0]) | u32::from(*pair.get(1).unwrap_or(&0)) << 16)
        .collect();
    // SAFETY: the template is complete and aligned; it and `dialog` outlive
    // the modal loop, after which nothing refers to them.
    unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(None).ok().map(Into::into),
            template.as_ptr().cast::<DLGTEMPLATE>(),
            Some(owner),
            Some(dialog_proc),
            LPARAM((&raw const *dialog) as isize),
        )
    }
}

extern "system" fn dialog_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        // SAFETY: stores the pointer that `run` passed, valid until it
        // returns.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam.0) };
    }
    // SAFETY: null before WM_INITDIALOG, then the pointer stored there.
    let Some(dialog) =
        (unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Dialog).as_ref() })
    else {
        return 0;
    };
    match msg {
        WM_INITDIALOG => {
            (dialog.build)(hwnd);
            crate::ui::skin::dress(hwnd);
            let icon = LPARAM(crate::app::chrome::app_icon().0 as isize);
            // SAFETY: a title, the shared icon and a timer for this live
            // window.
            unsafe {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(0)), Some(icon));
                let _ = SetWindowTextW(hwnd, &HSTRING::from(dialog.title));
                SetTimer(Some(hwnd), 1, 100, None);
            }
            // The focus was set by `build`.
            0
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as u16;
            if id == ID_OK && !(dialog.ready)(hwnd) {
                return 1;
            }
            if id == ID_CANCEL && !(dialog.leave)(hwnd) {
                return 1;
            }
            match (wparam.0 >> 16) as u32 {
                LBN_DBLCLK => (dialog.on)(hwnd, Event::Double(id)),
                _ => (dialog.on)(hwnd, Event::Command(id)),
            }
            if matches!(id, ID_OK | ID_CANCEL | ID_YES | ID_NO) {
                // SAFETY: ends this modal dialog.
                let _ = unsafe { EndDialog(hwnd, id as isize) };
            }
            1
        }
        WM_TIMER => {
            (dialog.on)(hwnd, Event::Tick);
            1
        }
        WM_DRAWITEM => {
            // SAFETY: a control's WM_DRAWITEM carries a DRAWITEMSTRUCT.
            let draw = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            (dialog.on)(hwnd, Event::Draw(draw));
            1
        }
        _ => 0,
    }
}

/// Makes a control; the place is left, top, width and height in dialog
/// units.
pub fn child(
    dialog: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    id: u16,
    [x, y, width, height]: [i32; 4],
) {
    let mut at = RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    };
    // SAFETY: makes a child of the live dialog with its font.
    unsafe {
        let _ = MapDialogRect(dialog, &mut at);
        let edge = if class == WC_EDITW {
            WS_EX_CLIENTEDGE
        } else {
            Default::default()
        };
        let made = CreateWindowExW(
            edge,
            class,
            &HSTRING::from(text),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
            at.left,
            at.top,
            at.right - at.left,
            at.bottom - at.top,
            Some(dialog),
            Some(HMENU(usize::from(id) as *mut _)),
            None,
            None,
        );
        if let Ok(made) = made {
            let font = SendMessageW(dialog, WM_GETFONT, None, None);
            SendMessageW(made, WM_SETFONT, Some(WPARAM(font.0 as usize)), None);
        }
    }
}

pub fn item(dialog: HWND, id: u16) -> HWND {
    // SAFETY: looks up a child of a live dialog.
    unsafe { GetDlgItem(Some(dialog), i32::from(id)) }.unwrap_or_default()
}

/// Puts a window into the middle of the screen that `owner` is on.
pub fn center(hwnd: HWND, owner: HWND, width: i32, height: i32) {
    let area = work_area(owner);
    let x = area.left + (area.right - area.left - width) / 2;
    let y = area.top + (area.bottom - area.top - height) / 2;
    let (x, y) = (x.max(area.left), y.max(area.top));
    // SAFETY: moves a live window of this thread.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

/// The screen that a window is on, without the taskbar.
pub fn work_area(hwnd: HWND) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: a correctly sized out-parameter.
    let _ =
        unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) };
    info.rcWork
}

/// How a message is colored: what it asks or says, not the items it is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Plain,
    Warning,
    Danger,
}

/// How much a question weighs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    /// Nothing can go wrong.
    Plain,
    /// A warning; Yes is the usual answer.
    Think,
    /// A warning; No is the default.
    Careful,
    /// Cannot be undone; No is the default.
    Final,
}

/// Tells the user something. Runs a modal loop: hold no borrows.
pub fn tell(owner: HWND, title: &str, text: &str) {
    // The number of the button is that of a message box with only this one.
    message(owner, title, text, Tone::Plain, &[("OK", ID_CANCEL)], 0);
}

/// The same about something that went wrong.
pub fn warn(owner: HWND, title: &str, text: &str) {
    beep();
    message(owner, title, text, Tone::Warning, &[("OK", ID_CANCEL)], 0);
}

/// Asks a question. Esc is No.
pub fn ask(owner: HWND, title: &str, text: &str, weight: Weight) -> bool {
    let (tone, default) = match weight {
        Weight::Plain => (Tone::Plain, 0),
        Weight::Think => (Tone::Warning, 0),
        Weight::Careful => (Tone::Warning, 1),
        Weight::Final => (Tone::Danger, 1),
    };
    if default == 1 {
        beep();
    }
    let buttons = [("&Yes", ID_YES), ("&No", ID_NO)];
    message(owner, title, text, tone, &buttons, default) == ID_YES as isize
}

/// Asks whether to save. `None` is to cancel, also with Esc.
pub fn ask_save(owner: HWND, title: &str, text: &str) -> Option<bool> {
    let buttons = [
        ("&Save", ID_YES),
        ("Do&n't save", ID_NO),
        ("Cancel", ID_CANCEL),
    ];
    match message(owner, title, text, Tone::Warning, &buttons, 0) {
        id if id == ID_YES as isize => Some(true),
        id if id == ID_NO as isize => Some(false),
        _ => None,
    }
}

/// Offers up to three answers and gives the number of the chosen one; `None`
/// after Esc.
pub fn choose(owner: HWND, text: &str, answers: &[&str], weight: Weight) -> Option<usize> {
    let ids = [ID_YES, ID_NO, ID_CANCEL];
    let buttons: Vec<_> = answers.iter().copied().zip(ids).collect();
    let tone = match weight {
        Weight::Plain => Tone::Plain,
        _ => Tone::Warning,
    };
    let chosen = message(owner, ferrum_core::APP_NAME, text, tone, &buttons, 0);
    let at = ids.iter().position(|&id| chosen == id as isize)?;
    // Esc is the last one, too, where it has a button.
    (at < answers.len()).then_some(at)
}

/// Waits for the user to have done something.
pub fn proceed(owner: HWND, title: &str, text: &str) -> bool {
    let buttons = [("OK", ID_OK), ("Cancel", ID_CANCEL)];
    message(owner, title, text, Tone::Plain, &buttons, 0) == ID_OK as isize
}

fn beep() {
    // SAFETY: plays the sound for warnings.
    let _ = unsafe { MessageBeep(MB_ICONWARNING) };
}

/// A message box in the colors of the program, as large as its text needs.
/// Ctrl+C copies the text.
fn message(
    owner: HWND,
    title: &str,
    text: &str,
    tone: Tone,
    buttons: &[(&str, u16)],
    default: usize,
) -> isize {
    let dialog = Dialog {
        title,
        build: &|dialog| build_message(dialog, owner, text, tone, buttons, default),
        on: &|_, _| {},
        ready: &|_| true,
        leave: &|_| true,
    };
    run_to_end(owner, (200, 60), &dialog)
}

/// The lines of a message, and whether they have the color of its tone: the
/// first one, questions, and what else is said beside the items.
fn message_lines(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let more = ferrum_core::panel::requests::INCOMPLETE.trim();
    text.lines().enumerate().map(move |(index, line)| {
        let said = index == 0 || line.ends_with('?') || line == more;
        (line, said)
    })
}

/// Draws or only measures a message in `area`. Returns the size it takes.
fn draw_message(dc: HDC, text: &str, tone: Tone, area: RECT, measure: bool) -> (i32, i32) {
    let palette = crate::ui::skin::palette();
    let strong = match tone {
        Tone::Plain => palette.bar_text,
        Tone::Warning => palette.warning,
        Tone::Danger => palette.danger,
    };
    let (mut widest, mut y) = (0, area.top);
    // Bold as well: colored text is weaker than black or white.
    // SAFETY: makes a font like the one in the live DC of the caller.
    let (usual, bold) = unsafe {
        let usual = GetCurrentObject(dc, OBJ_FONT);
        let mut font = LOGFONTW::default();
        let to = Some((&raw mut font).cast());
        GetObjectW(usual, size_of::<LOGFONTW>() as i32, to);
        font.lfWeight = 700;
        (usual, CreateFontIndirectW(&font))
    };
    for (line, said) in message_lines(text) {
        // An empty line is as high as any other.
        let line = if line.is_empty() { " " } else { line };
        let mut wide: Vec<u16> = line.encode_utf16().collect();
        let mut place = RECT { top: y, ..area };
        let how = DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL;
        // SAFETY: measures and draws with a live DC of the caller.
        unsafe {
            let strong_font = said && tone != Tone::Plain;
            SelectObject(dc, if strong_font { bold.into() } else { usual });
            DrawTextW(dc, &mut wide, &mut place, how | DT_CALCRECT);
            if !measure {
                SetTextColor(dc, if said { strong } else { palette.bar_text });
                DrawTextW(dc, &mut wide, &mut place, how);
            }
        }
        widest = widest.max(place.right - area.left);
        y = place.bottom;
    }
    // SAFETY: puts back what the caller had selected.
    unsafe {
        SelectObject(dc, usual);
        let _ = DeleteObject(bold.into());
    }
    (widest, y - area.top)
}

/// Paints the text of a message, which has more than one color.
unsafe extern "system" fn text_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    tone: usize,
) -> LRESULT {
    let tone = [Tone::Plain, Tone::Warning, Tone::Danger][tone];
    // SAFETY: paints this live control between BeginPaint and EndPaint; what
    // was selected is put back and the brush is deleted.
    unsafe {
        match msg {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let mut area = RECT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                let _ = GetClientRect(hwnd, &mut area);
                let ground = CreateSolidBrush(crate::ui::skin::palette().bar);
                FillRect(dc, &area, ground);
                let _ = DeleteObject(ground.into());
                let font = SendMessageW(hwnd, WM_GETFONT, None, None);
                let old = SelectObject(dc, HGDIOBJ(font.0 as *mut _));
                SetBkMode(dc, TRANSPARENT);
                draw_message(dc, &get_text(hwnd), tone, area, false);
                SelectObject(dc, old);
                let _ = EndPaint(hwnd, &paint);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(text_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

fn build_message(
    dialog: HWND,
    owner: HWND,
    text: &str,
    tone: Tone,
    buttons: &[(&str, u16)],
    default: usize,
) {
    // SAFETY: reads the DPI of the live dialog.
    let dpi = unsafe { GetDpiForWindow(dialog) }.max(96) as i32;
    let s = |value: i32| value * dpi / 96;
    let (margin, gap) = (s(18), s(8));
    let (button, row) = (s(92), s(27));
    let area = work_area(owner);
    let widest = s(480).min(area.right - area.left - 2 * margin);

    let place = [0, 0, 10, 10];
    child(dialog, WC_STATICW, text, SS_NOPREFIX, ID_MESSAGE, place);
    for (index, (label, id)) in buttons.iter().enumerate() {
        let look = if index == default {
            BS_DEFPUSHBUTTON
        } else {
            0
        };
        child(dialog, WC_BUTTONW, label, WS_TABSTOP.0 | look, *id, place);
    }

    let room = RECT {
        right: widest,
        ..Default::default()
    };
    // SAFETY: measures with the DC of the live dialog, which is given back
    // with its old font.
    let (needed, high) = unsafe {
        let font = SendMessageW(dialog, WM_GETFONT, None, None);
        let dc = GetDC(Some(dialog));
        let old = SelectObject(dc, HGDIOBJ(font.0 as *mut _));
        let size = draw_message(dc, text, tone, room, true);
        SelectObject(dc, old);
        ReleaseDC(Some(dialog), dc);
        size
    };
    let row_width = buttons.len() as i32 * (button + gap) - gap;
    let width = (needed + 2 * margin)
        .max(s(300))
        .max(row_width + 2 * margin);
    let tall = high.min(area.bottom - area.top - row - 5 * margin);
    let bottom = margin + tall + margin;
    let height = bottom + row + s(14);

    let mut frame = RECT {
        right: width,
        bottom: height,
        ..Default::default()
    };
    // SAFETY: places live children and the dialog around them, and gives them
    // subclasses that they lose when they are destroyed.
    unsafe {
        let text = item(dialog, ID_MESSAGE);
        let _ = SetWindowSubclass(text, Some(text_proc), 1, tone as usize);
        let _ = MoveWindow(text, margin, margin, width - 2 * margin, tall, false);
        let mut x = width - margin - row_width;
        for (_, id) in buttons {
            let _ = MoveWindow(item(dialog, *id), x, bottom, button, row, false);
            let _ = SetWindowSubclass(item(dialog, *id), Some(copy_proc), 1, 0);
            x += button + gap;
        }
        let style = GetWindowLongPtrW(dialog, GWL_STYLE) as u32;
        let extended = GetWindowLongPtrW(dialog, GWL_EXSTYLE) as u32;
        let _ = AdjustWindowRectExForDpi(
            &mut frame,
            WINDOW_STYLE(style),
            false,
            WINDOW_EX_STYLE(extended),
            dpi as u32,
        );
        let first = buttons[default].1;
        SendMessageW(dialog, DM_SETDEFID, Some(WPARAM(first.into())), None);
        let _ = SetFocus(Some(item(dialog, first)));
    }
    let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);
    center(dialog, owner, width, height);
}

/// Ctrl+C on a button of a message copies its text.
unsafe extern "system" fn copy_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: works on this live button and its parent.
    unsafe {
        if msg == WM_KEYDOWN
            && wparam.0 == usize::from(b'C')
            && GetKeyState(i32::from(VK_CONTROL.0)) < 0
            && let Ok(dialog) = GetParent(hwnd)
        {
            let _ = crate::ui::clipboard::set_text(dialog, &get_text(item(dialog, ID_MESSAGE)));
        }
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(copy_proc), 1);
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// A longer text to read, which can be selected and copied.
pub fn show_text(owner: HWND, title: &str, text: &str) {
    let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let build = |dialog: HWND| {
        let read = ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL;
        let style = read as u32 | (WS_VSCROLL | WS_HSCROLL | WS_TABSTOP).0;
        child(dialog, WC_EDITW, &text, style, ID_TEXT, [7, 7, 406, 226]);
        let style = WS_TABSTOP.0 | BS_DEFPUSHBUTTON;
        child(
            dialog,
            WC_BUTTONW,
            "Close",
            style,
            ID_OK,
            [363, 239, 50, 14],
        );
        // SAFETY: focuses a live child.
        let _ = unsafe { SetFocus(Some(item(dialog, ID_OK))) };
    };
    let dialog = Dialog {
        title,
        build: &build,
        on: &|_, _| {},
        ready: &|_| true,
        leave: &|_| true,
    };
    run(owner, (420, 260), &dialog);
}

thread_local! {
    /// The choices made the last time.
    static CHOICES: Cell<[bool; 3]> = const { Cell::new([false; 3]) };
}

/// Lets the user select characters in `text`. Returns the range as it is
/// written in a placeholder.
pub fn ask_range(owner: HWND, text: &str) -> Option<String> {
    let answer: RefCell<Option<String>> = RefCell::new(None);
    let choices = [
        "Measure &first character from the end",
        "Measure &last character from the end",
        "Use [first,l&ength] instead of [first-last]",
    ];
    let build = |dialog: HWND| {
        let label = "&Select the characters to insert:";
        child(dialog, WC_STATICW, label, 0, 0, [7, 7, 226, 9]);
        let style = (ES_READONLY | ES_AUTOHSCROLL | ES_NOHIDESEL) as u32 | WS_TABSTOP.0;
        child(dialog, WC_EDITW, text, style, ID_TEXT, [7, 18, 226, 14]);
        for (i, (label, on)) in choices.iter().zip(CHOICES.get()).enumerate() {
            let id = ID_CHOICE + i as u16;
            let style = WS_TABSTOP.0 | BS_AUTOCHECKBOX;
            let place = [7, 38 + 13 * i as i32, 226, 11];
            child(dialog, WC_BUTTONW, label, style, id, place);
            // SAFETY: ticks a live check box.
            unsafe {
                let on = Some(WPARAM(usize::from(on)));
                SendMessageW(item(dialog, id), BM_SETCHECK, on, None);
            }
        }
        let place = [7, 84, 110, 12];
        child(dialog, WC_STATICW, "", WS_BORDER.0, ID_RESULT, place);
        let style = WS_TABSTOP.0;
        let default = style | BS_DEFPUSHBUTTON;
        child(dialog, WC_BUTTONW, "OK", default, ID_OK, [129, 83, 50, 14]);
        child(
            dialog,
            WC_BUTTONW,
            "Cancel",
            style,
            ID_CANCEL,
            [183, 83, 50, 14],
        );
        let edit = item(dialog, ID_TEXT);
        // SAFETY: focuses a live child and selects all of its text.
        unsafe {
            let _ = SetFocus(Some(edit));
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    };
    let on = |dialog: HWND, event: Event| {
        if matches!(event, Event::Command(ID_CANCEL)) {
            return;
        }
        let choices = [0, 1, 2].map(|i| checked(item(dialog, ID_CHOICE + i)));
        let range = selected(item(dialog, ID_TEXT), text).and_then(|(from, to)| {
            let [first, last, length] = choices;
            range_text(from, to, text.chars().count(), first, last, length)
        });
        if matches!(event, Event::Command(ID_OK)) {
            CHOICES.set(choices);
            answer.replace(range);
            return;
        }
        let shown = range.as_deref().unwrap_or_default();
        let result = item(dialog, ID_RESULT);
        if get_text(result) != shown || range.is_none() {
            // SAFETY: changes live children.
            unsafe {
                let _ = SetWindowTextW(result, &HSTRING::from(shown));
                let _ = EnableWindow(item(dialog, ID_OK), range.is_some());
            }
        }
    };
    let dialog = Dialog {
        title: "Range",
        build: &build,
        on: &on,
        ready: &|_| true,
        leave: &|_| true,
    };
    let ok = run(owner, (240, 104), &dialog);
    answer.take().filter(|_| ok)
}

/// The selected characters, counted from 0; the control counts in UTF-16.
fn selected(edit: HWND, text: &str) -> Option<(usize, usize)> {
    let (mut from, mut to) = (0u32, 0u32);
    // SAFETY: asks a live control, with out-parameters that outlive the call.
    unsafe {
        SendMessageW(
            edit,
            EM_GETSEL,
            Some(WPARAM((&raw mut from) as usize)),
            Some(LPARAM((&raw mut to) as isize)),
        );
    }
    let chars = |units: u32| {
        let mut left = units as usize;
        text.chars()
            .take_while(|c| {
                let fits = left >= c.len_utf16();
                left = left.saturating_sub(c.len_utf16());
                fits
            })
            .count()
    };
    let (from, to) = (chars(from), chars(to));
    (from < to).then_some((from, to))
}

/// The edit field in a combo box that has one.
pub fn edit_of(combo: HWND) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::FindWindowExW;
    // SAFETY: looks for a child of a live control.
    unsafe { FindWindowExW(Some(combo), None, w!("Edit"), PCWSTR::null()) }.unwrap_or_default()
}

/// Shares the free width of a list with `count` columns among those in
/// `wide`, and leaves room for its scroll bar.
pub fn fill_width(list: HWND, count: usize, wide: &[usize]) {
    let send = |message, column: usize, value: i32| {
        // SAFETY: plain messages to a live list.
        let answer = unsafe {
            SendMessageW(
                list,
                message,
                Some(WPARAM(column)),
                Some(LPARAM(value as isize)),
            )
        };
        answer.0 as i32
    };
    let mut client = RECT::default();
    // SAFETY: an out-parameter for a live window.
    let _ = unsafe { GetClientRect(list, &mut client) };
    // SAFETY: only reads a metric.
    let bar = unsafe { GetSystemMetrics(SM_CXVSCROLL) };
    let used: i32 = (0..count).map(|i| send(LVM_GETCOLUMNWIDTH, i, 0)).sum();
    let free = (client.right - bar - used) / wide.len().max(1) as i32;
    if free > 0 {
        for &column in wide {
            let width = send(LVM_GETCOLUMNWIDTH, column, 0) + free;
            send(LVM_SETCOLUMNWIDTH, column, width);
        }
    }
}
