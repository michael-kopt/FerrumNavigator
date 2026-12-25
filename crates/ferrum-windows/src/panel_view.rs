//! The native controls of one panel: path bar, virtual list and status line.
//!
//! The list is a `SysListView32` with `LVS_OWNERDATA`: it stores no items and
//! asks for the text of visible rows only. Sorting, cursor and marks live in
//! the core model. Marks are mirrored into the control's native selection
//! state so UI Automation and Narrator report them; the cursor is mirrored as
//! the focused item. The list's own keyboard and mouse handling is disabled
//! (see `app.rs`) so that nothing but the model changes those states.
//!
//! Drawing cues do not rely on color alone: the cursor is a filled bar in the
//! active panel and a frame in the inactive one. Folders and marked files are
//! bold; a marked folder is underlined too in high contrast.
//!
//! Thread contract: UI thread only.

use std::cell::Cell;
use std::collections::HashMap;

use ferrum_core::{Entry, FileGroup, Panel, Row, Side, SortKey, ViewChange, text};

use crate::glyphs::{self, Shade};
use crate::{accessible, dark};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, FillRect, FrameRect, GetSysColor, HBRUSH, HDC,
    HFONT, InflateRect, InvalidateRect, MapWindowPoints, SelectObject,
};
use windows::Win32::System::SystemServices::{
    SS_CENTERIMAGE, SS_LEFTNOWORDWRAP, SS_NOPREFIX, SS_NOTIFY, SS_PATHELLIPSIS,
};
use windows::Win32::UI::Controls::{
    CDDS_ITEMPOSTPAINT, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDIS_FOCUS, CDIS_SELECTED,
    CDRF_DODEFAULT, CDRF_NEWFONT, CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT, CLR_NONE, EM_SETSEL,
    HDF_SORTDOWN, HDF_SORTUP, HDI_FORMAT, HDITEMW, HDM_GETITEMW, HDM_SETITEMW,
    HEADER_CONTROL_FORMAT_FLAGS, HIMAGELIST, I_IMAGENONE, ILD_BLEND50, ILD_TRANSPARENT,
    ImageList_DrawEx, ImageList_GetIconSize, LIST_VIEW_ITEM_STATE_FLAGS, LVCF_FMT, LVCF_SUBITEM,
    LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVHITTESTINFO, LVIF_IMAGE,
    LVIF_STATE, LVIF_TEXT, LVIR_BOUNDS, LVIR_ICON, LVIR_LABEL, LVIS_CUT, LVIS_FOCUSED,
    LVIS_SELECTED, LVITEMW, LVM_DELETECOLUMN, LVM_ENSUREVISIBLE, LVM_GETCOLUMNWIDTH,
    LVM_GETCOUNTPERPAGE, LVM_GETHEADER, LVM_GETIMAGELIST, LVM_GETITEMRECT, LVM_GETITEMW,
    LVM_INSERTCOLUMNW, LVM_REDRAWITEMS, LVM_SETBKCOLOR, LVM_SETCALLBACKMASK,
    LVM_SETCOLUMNORDERARRAY, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST,
    LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR, LVM_SUBITEMHITTEST,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_OWNERDATA, LVS_REPORT, LVS_SHAREIMAGELISTS,
    LVS_SHOWSELALWAYS, LVSICF_NOSCROLL, LVSIL_SMALL, NMLVCUSTOMDRAW, NMLVDISPINFOW, TCIF_TEXT,
    TCITEMW, TCM_DELETEALLITEMS, TCM_GETCURSEL, TCM_INSERTITEMW, TCM_SETCURSEL, TCS_FOCUSNEVER,
    WC_EDITW, WC_LISTVIEWW, WC_STATICW, WC_TABCONTROLW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, ES_AUTOHSCROLL, GetClientRect, GetParent, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, HMENU, HWND_TOP, MoveWindow, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SendMessageW,
    SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_GETFONT,
    WM_SETFONT, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_CLIENTEDGE, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{HSTRING, PWSTR, Result};

/// Column titles, widths at 96 DPI, alignment and sort key.
/// The last one is there only in a branch view.
const COLUMNS: [(&str, i32, bool, SortKey); 5] = [
    ("Name", 280, false, SortKey::Name),
    ("Ext", 60, false, SortKey::Extension),
    ("Size", 110, true, SortKey::Size),
    ("Modified", 160, false, SortKey::Modified),
    ("Folder", 0, false, SortKey::Folder),
];
const FOLDER: usize = COLUMNS.len() - 1;

pub fn column_sort_key(column: i32) -> Option<SortKey> {
    usize::try_from(column)
        .ok()
        .and_then(|c| COLUMNS.get(c))
        .map(|c| c.3)
}

/// Control ids: path bar, list and status per side.
pub fn control_id(side: Side, part: u16) -> u16 {
    100 + part * 10 + side.index() as u16
}

/// Fonts and colors shared by both panels.
#[derive(Debug)]
pub struct Theme {
    /// Of everything but the lists: what Windows uses for messages.
    pub font: HFONT,
    /// Of the lists: monospaced, so that sizes, dates and names line up.
    pub list: HFONT,
    pub list_bold: HFONT,
    pub list_underlined: HFONT,
    /// Height of the path bar and status line in pixels.
    pub bar_height: i32,
    pub palette: Palette,
    /// Text colors by lower-case extension. Ignored in high contrast.
    pub extension_colors: HashMap<String, COLORREF>,
    /// Solid brushes for the path bars and status lines: active bar (also
    /// the cursor),
    /// inactive bar, status; and the ground of the lists, for text fields.
    /// Deleted with the theme.
    pub brushes: [HBRUSH; 4],
}

/// Colors for one look of the panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Which colors the file types have; none in high contrast.
    pub shade: Option<Shade>,
    pub window: COLORREF,
    pub text: COLORREF,
    pub dim: COLORREF,
    pub cursor: COLORREF,
    pub cursor_text: COLORREF,
    pub mark: COLORREF,
    pub bar_active: COLORREF,
    pub bar_active_text: COLORREF,
    pub bar: COLORREF,
    pub bar_text: COLORREF,
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

impl Palette {
    /// The colors of the contrast theme that is set in Windows.
    pub fn high_contrast() -> Self {
        Self {
            shade: None,
            window: sys_color(COLOR_WINDOW),
            text: sys_color(COLOR_WINDOWTEXT),
            dim: sys_color(COLOR_GRAYTEXT),
            cursor: sys_color(COLOR_HIGHLIGHT),
            cursor_text: sys_color(COLOR_HIGHLIGHTTEXT),
            mark: sys_color(COLOR_HOTLIGHT),
            bar_active: sys_color(COLOR_HIGHLIGHT),
            bar_active_text: sys_color(COLOR_HIGHLIGHTTEXT),
            bar: sys_color(COLOR_BTNFACE),
            bar_text: sys_color(COLOR_BTNTEXT),
        }
    }

    /// Black on a very light grey, with DOS Navigator's cursor: black on cyan.
    pub fn light() -> Self {
        Self {
            shade: Some(Shade::Light),
            window: rgb(0xEC, 0xEC, 0xEC),
            text: rgb(0, 0, 0),
            dim: rgb(0x5C, 0x5C, 0x5C),
            cursor: rgb(0, 0xAA, 0xAA),
            cursor_text: rgb(0, 0, 0),
            mark: rgb(0xB8, 0, 0),
            bar_active: rgb(0, 0xAA, 0xAA),
            bar_active_text: rgb(0, 0, 0),
            bar: rgb(0xDA, 0xDA, 0xDA),
            bar_text: rgb(0, 0, 0),
        }
    }

    /// White and grey on near black, with yellow marks and a teal cursor.
    pub fn dark() -> Self {
        Self {
            shade: Some(Shade::Dark),
            window: rgb(0x14, 0x17, 0x18),
            text: rgb(0xFF, 0xFF, 0xFF),
            dim: rgb(0x90, 0x90, 0x90),
            cursor: rgb(0, 0x80, 0x80),
            cursor_text: rgb(0xFF, 0xFF, 0xFF),
            mark: rgb(0xED, 0xD4, 0),
            bar_active: rgb(0, 0x80, 0x80),
            bar_active_text: rgb(0xFF, 0xFF, 0xFF),
            bar: rgb(0x2A, 0x2F, 0x31),
            bar_text: rgb(0xD8, 0xDC, 0xDE),
        }
    }

    pub fn is_dark(&self) -> bool {
        self.shade == Some(Shade::Dark)
    }

    pub fn from_rgb(value: u32) -> COLORREF {
        rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
    }
}

impl Theme {
    fn text_color(&self, entry: &Entry, marked: bool, dim: bool) -> COLORREF {
        if marked {
            return self.palette.mark;
        }
        if dim {
            return self.palette.dim;
        }
        match self.palette.shade {
            Some(shade) if !entry.is_dir() => self
                .extension_colors
                .get(entry.sort_ext())
                .copied()
                .unwrap_or_else(|| {
                    let group = FileGroup::for_extension(entry.sort_ext());
                    Palette::from_rgb(glyphs::name_color(group, shade))
                }),
            _ => self.palette.text,
        }
    }

    fn row_font(&self, folder: bool, marked: bool) -> HFONT {
        match (folder, marked) {
            // Where colors say little, bold alone would not tell them apart.
            (true, true) if self.palette.shade.is_none() => self.list_underlined,
            (false, false) => self.list,
            _ => self.list_bold,
        }
    }
}

fn sys_color(index: windows::Win32::Graphics::Gdi::SYS_COLOR_INDEX) -> COLORREF {
    // SAFETY: reads a system color; no preconditions.
    COLORREF(unsafe { GetSysColor(index) })
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> LRESULT {
    // SAFETY: `hwnd` is a live child window owned by this thread; callers pass
    // parameters valid for `msg`.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }
}

#[derive(Debug)]
pub struct PanelView {
    pub side: Side,
    pub path: HWND,
    pub list: HWND,
    pub status: HWND,
    /// The inline prompt (quick filter, mark by mask) that takes the status
    /// line's place while open. The label names the edit for screen
    /// readers.
    pub prompt_label: HWND,
    pub prompt: HWND,
    /// While the prompt is over a name in the list: where it belongs.
    prompt_home: Cell<Option<RECT>>,
    /// Edits the location in place of the path bar (Ctrl+L, or a click).
    pub path_edit: HWND,
    /// The tab strip above the path bar, shown while the panel has more
    /// than one tab. It never takes focus: tabs are switched by keyboard
    /// through the model.
    pub tabs: HWND,
    tabs_shown: Cell<bool>,
    /// The folder column is there.
    branch: Cell<bool>,
}

impl PanelView {
    pub fn create(parent: HWND, instance: HINSTANCE, side: Side, dpi: u32) -> Result<Self> {
        let child = |class, ex: WINDOW_EX_STYLE, style: u32, part: u16| -> Result<HWND> {
            // SAFETY: `parent` is a live window; class names are static; the
            // control id is passed in the menu slot as required for children.
            unsafe {
                CreateWindowExW(
                    ex,
                    class,
                    None,
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                    0,
                    0,
                    0,
                    0,
                    Some(parent),
                    Some(HMENU(usize::from(control_id(side, part)) as *mut _)),
                    Some(instance),
                    None,
                )
            }
        };
        let path = child(
            WC_STATICW,
            WINDOW_EX_STYLE::default(),
            SS_NOPREFIX.0 | SS_PATHELLIPSIS.0 | SS_CENTERIMAGE.0 | SS_NOTIFY.0,
            0,
        )?;
        let list = child(
            WC_LISTVIEWW,
            WS_EX_CLIENTEDGE,
            WS_TABSTOP.0
                | WS_CLIPSIBLINGS.0
                | LVS_REPORT
                | LVS_OWNERDATA
                | LVS_SHOWSELALWAYS
                | LVS_SHAREIMAGELISTS,
            1,
        )?;
        let status = child(
            WC_STATICW,
            WINDOW_EX_STYLE::default(),
            SS_NOPREFIX.0 | SS_LEFTNOWORDWRAP.0 | SS_CENTERIMAGE.0,
            2,
        )?;
        let prompt_label = child(
            WC_STATICW,
            WINDOW_EX_STYLE::default(),
            SS_NOPREFIX.0 | SS_LEFTNOWORDWRAP.0 | SS_CENTERIMAGE.0,
            3,
        )?;
        let prompt = child(
            WC_EDITW,
            WS_EX_CLIENTEDGE,
            WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
            4,
        )?;
        let path_edit = child(
            WC_EDITW,
            WINDOW_EX_STYLE::default(),
            WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
            5,
        )?;
        let tabs = child(
            WC_TABCONTROLW,
            WINDOW_EX_STYLE::default(),
            TCS_FOCUSNEVER,
            6,
        )?;
        accessible::name(path_edit, "Path");
        for hidden in [prompt_label, prompt, path_edit, tabs] {
            // SAFETY: hides a live child window until the prompt opens.
            let _ = unsafe { ShowWindow(hidden, SW_HIDE) };
        }

        let extended = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        send(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            extended as usize,
            extended as isize,
        );
        for (index, column) in COLUMNS.iter().enumerate().take(FOLDER) {
            insert_column(list, index, column.1 * dpi as i32 / 96);
        }
        Ok(Self {
            side,
            path,
            list,
            status,
            prompt_label,
            prompt,
            prompt_home: Cell::new(None),
            path_edit,
            tabs,
            tabs_shown: Cell::new(false),
            branch: Cell::new(false),
        })
    }

    /// `list` for the rows of the list, `font` for everything else.
    pub fn set_fonts(&self, font: HFONT, list: HFONT) {
        // The list hands its font on to the column header.
        send(self.list, WM_SETFONT, list.0 as usize, 1);
        for hwnd in [
            self.path,
            self.header(),
            self.status,
            self.prompt_label,
            self.prompt,
            self.path_edit,
            self.tabs,
        ] {
            send(hwnd, WM_SETFONT, font.0 as usize, 1);
        }
    }

    pub fn layout(&self, x: i32, width: i32, height: i32, bar: i32) {
        let top = if self.tabs_shown.get() { bar } else { 0 };
        let list_height = (height - top - 2 * bar).max(0);
        let list_top = top + bar;
        let status_top = list_top + list_height;
        // SAFETY: moves live child windows of this thread.
        unsafe {
            let _ = MoveWindow(self.tabs, x, 0, width, top, true);
            let _ = MoveWindow(self.path, x, top, width, bar, true);
            let _ = MoveWindow(self.path_edit, x, top, width, bar, true);
            let _ = MoveWindow(self.list, x, list_top, width, list_height, true);
            let _ = MoveWindow(self.status, x, status_top, width, bar, true);
            // The prompt shares the status row: a label, then the edit.
            let label = (width / 4).min(bar * 4);
            let _ = MoveWindow(self.prompt_label, x, status_top, label, bar, true);
            let home = RECT {
                left: x + label,
                top: status_top,
                right: x + width.max(label),
                bottom: status_top + bar,
            };
            if self.prompt_home.get().is_some() {
                self.prompt_home.set(Some(home));
            } else {
                move_to(self.prompt, &home);
            }
        }
        self.fit_name_column();
    }

    fn columns(&self) -> usize {
        if self.branch.get() {
            COLUMNS.len()
        } else {
            FOLDER
        }
    }

    /// Adds or removes the folder column.
    fn set_branch(&self, on: bool) {
        if self.branch.replace(on) == on {
            return;
        }
        if on {
            // Half of what the name had, shown right after it.
            let width = send(self.list, LVM_GETCOLUMNWIDTH, 0, 0).0 as i32 / 2;
            insert_column(self.list, FOLDER, width);
            let order = [0, FOLDER as i32, 1, 2, 3];
            send(
                self.list,
                LVM_SETCOLUMNORDERARRAY,
                order.len(),
                order.as_ptr() as isize,
            );
        } else {
            send(self.list, LVM_DELETECOLUMN, FOLDER, 0);
        }
        self.fit_name_column();
    }

    /// Gives the name column whatever width the other columns leave, so the
    /// list never needs a horizontal scroll bar at its default widths.
    fn fit_name_column(&self) {
        let mut client = RECT::default();
        // SAFETY: `self.list` is live; `client` is a valid out-parameter.
        if unsafe { GetClientRect(self.list, &mut client) }.is_err() {
            return;
        }
        let others: i32 = (1..self.columns())
            .map(|column| send(self.list, LVM_GETCOLUMNWIDTH, column, 0).0 as i32)
            .sum();
        // SAFETY: reads the DPI of a live window.
        let minimum = 80 * unsafe { GetDpiForWindow(self.list) } as i32 / 96;
        let width = (client.right - others).max(minimum);
        if send(self.list, LVM_GETCOLUMNWIDTH, 0, 0).0 as i32 != width {
            send(self.list, LVM_SETCOLUMNWIDTH, 0, width as isize);
        }
    }

    fn header(&self) -> HWND {
        HWND(send(self.list, LVM_GETHEADER, 0, 0).0 as *mut _)
    }

    /// Colors the list itself: the ground under and beyond the rows.
    pub fn apply_palette(&self, palette: &Palette) {
        dark::control(self.list, palette.is_dark());
        dark::header(self.header(), palette.is_dark());
        send(self.list, LVM_SETBKCOLOR, 0, palette.window.0 as isize);
        send(self.list, LVM_SETTEXTBKCOLOR, 0, palette.window.0 as isize);
        send(self.list, LVM_SETTEXTCOLOR, 0, palette.text.0 as isize);
        // SAFETY: repaints a live control.
        let _ = unsafe { InvalidateRect(Some(self.list), None, true) };
    }

    /// Shows the tab labels with `active` selected; the strip is hidden for
    /// a single tab. Returns true when it was shown or hidden, so the
    /// panel needs a new layout.
    pub fn set_tabs(&self, labels: &[String], active: usize) -> bool {
        send(self.tabs, TCM_DELETEALLITEMS, 0, 0);
        for (index, label) in labels.iter().enumerate() {
            // Ampersands would turn into mnemonics.
            let mut text: Vec<u16> = label.replace('&', "&&").encode_utf16().chain([0]).collect();
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            send(
                self.tabs,
                TCM_INSERTITEMW,
                index,
                (&raw const item) as isize,
            );
        }
        send(self.tabs, TCM_SETCURSEL, active, 0);
        let show = labels.len() > 1;
        if show == self.tabs_shown.replace(show) {
            return false;
        }
        // SAFETY: shows or hides a live child window.
        let _ = unsafe { ShowWindow(self.tabs, if show { SW_SHOW } else { SW_HIDE }) };
        true
    }

    /// The tab a click selected.
    pub fn selected_tab(&self) -> Option<usize> {
        usize::try_from(send(self.tabs, TCM_GETCURSEL, 0, 0).0).ok()
    }

    /// Widths of the fixed columns (all but the name), at 96 DPI.
    pub fn column_widths(&self, dpi: u32) -> Vec<i32> {
        (1..FOLDER)
            .map(|column| {
                let width = send(self.list, LVM_GETCOLUMNWIDTH, column, 0).0 as i32;
                width * 96 / dpi.max(1) as i32
            })
            .collect()
    }

    /// Restores saved fixed-column widths (at 96 DPI); a list of the wrong
    /// length is ignored.
    pub fn set_column_widths(&self, widths: &[i32], dpi: u32) {
        if widths.len() != FOLDER - 1 {
            return;
        }
        for (column, width) in (1..).zip(widths) {
            let scaled = width * dpi as i32 / 96;
            send(self.list, LVM_SETCOLUMNWIDTH, column, scaled as isize);
        }
        self.fit_name_column();
    }

    /// Scales the fixed columns when the window moves to a monitor with
    /// another DPI; the name column is refitted on the next layout.
    pub fn rescale_columns(&self, old_dpi: u32, new_dpi: u32) {
        for column in 1..self.columns() {
            let width = send(self.list, LVM_GETCOLUMNWIDTH, column, 0).0 as i32;
            let scaled = width * new_dpi as i32 / old_dpi.max(1) as i32;
            send(self.list, LVM_SETCOLUMNWIDTH, column, scaled as isize);
        }
    }

    /// Rows a Page Up/Down moves: one less than a full page, so one row of
    /// context stays visible.
    pub fn page_rows(&self) -> usize {
        let per_page = send(self.list, LVM_GETCOUNTPERPAGE, 0, 0).0;
        usize::try_from(per_page - 1).unwrap_or(1).max(1)
    }

    /// Row under a point in list client coordinates.
    /// Where a keyboard-opened menu for `row` appears, in screen
    /// coordinates: under the row's name, or the list's corner when the row
    /// is scrolled out of view.
    pub fn menu_point(&self, row: usize) -> POINT {
        // LVIR_LABEL: the name cell.
        let mut rect = RECT {
            left: 2,
            ..Default::default()
        };
        send(self.list, LVM_GETITEMRECT, row, (&raw mut rect) as isize);
        let mut client = RECT::default();
        // SAFETY: `client` is a valid out-parameter for a live list.
        let _ = unsafe { GetClientRect(self.list, &mut client) };
        let mut point = if rect.bottom > client.top && rect.top < client.bottom {
            POINT {
                x: rect.left + (rect.bottom - rect.top),
                y: rect.bottom,
            }
        } else {
            POINT::default()
        };
        // SAFETY: converts a point of a live list to screen coordinates.
        let _ = unsafe { ClientToScreen(self.list, &mut point) };
        point
    }

    pub fn hit_row(&self, x: i32, y: i32) -> Option<usize> {
        let mut info = LVHITTESTINFO {
            pt: POINT { x, y },
            ..Default::default()
        };
        send(self.list, LVM_SUBITEMHITTEST, 0, (&raw mut info) as isize);
        usize::try_from(info.iItem).ok()
    }

    /// The row whose name is at a point.
    pub fn hit_name(&self, x: i32, y: i32) -> Option<usize> {
        let row = self.hit_row(x, y)?;
        let name = self.row_rect(row, LVIR_LABEL);
        (x >= name.left && x < name.right).then_some(row)
    }

    fn set_state(&self, row: Option<usize>, state: u32, mask: u32) {
        let item = LVITEMW {
            state: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(state),
            stateMask: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(mask),
            ..Default::default()
        };
        // Index -1 applies the state to every item.
        let index = row.unwrap_or(usize::MAX);
        send(
            self.list,
            LVM_SETITEMSTATE,
            index,
            (&raw const item) as isize,
        );
    }

    fn redraw(&self, row: usize) {
        send(self.list, LVM_REDRAWITEMS, row, row as isize);
    }

    /// Brings the controls in line with the model after `change`.
    pub fn apply(&self, change: &ViewChange, panel: &Panel, separator: &str) {
        if change.is_empty() {
            return;
        }
        if change.location {
            self.set_branch(panel.branch().is_some());
            // A leading space keeps the text off the control's edge.
            let path = panel.location().map(|p| match panel.branch() {
                Some(listing) => format!(" {} \u{2014} {}", p.display(), listing.title()),
                None => format!(" {}", p.display()),
            });
            // SAFETY: `self.path` is a live static control.
            let _ = unsafe { SetWindowTextW(self.path, &HSTRING::from(path.unwrap_or_default())) };
        }
        let rows = panel.row_count();
        if change.layout {
            send(self.list, LVM_SETITEMCOUNT, rows, LVSICF_NOSCROLL as isize);
            self.set_state(None, 0, LVIS_SELECTED.0);
            for row in panel.marked_rows() {
                self.set_state(Some(row), LVIS_SELECTED.0, LVIS_SELECTED.0);
            }
            self.update_sort_arrows(panel);
        }
        for &row in &change.marks {
            let marked = matches!(panel.row(row), Some(Row::Entry { marked: true, .. }));
            self.set_state(
                Some(row),
                if marked { LVIS_SELECTED.0 } else { 0 },
                LVIS_SELECTED.0,
            );
            self.redraw(row);
        }
        if change.layout {
            // The vertical scroll bar may have just appeared or gone.
            self.fit_name_column();
        }
        if rows > 0 && (change.layout || change.cursor_from.is_some()) {
            let cursor = panel.cursor();
            self.set_state(Some(cursor), LVIS_FOCUSED.0, LVIS_FOCUSED.0);
            if change.cursor_from.is_some() || change.location {
                send(self.list, LVM_ENSUREVISIBLE, cursor, 0);
            }
            if let Some(previous) = change.cursor_from.filter(|&r| r < rows) {
                self.redraw(previous);
            }
            self.redraw(cursor);
        }
        if change.status || change.layout {
            let (totals, state) = (panel.totals(), panel.state());
            let status = match panel.branch() {
                Some(listing) => {
                    text::branch_status(&totals, state, listing, panel.scan(), separator)
                }
                None => text::status_line(&totals, state, separator),
            };
            let status = match panel.archive_note() {
                Some(note) => format!("{note} \u{2014} {status}"),
                None => status,
            };
            let status = match panel.archive_reading() {
                Some(percent) => format!("Reading the archive: {percent}% (Esc stops)"),
                None => status,
            };
            let line = match panel.filter() {
                Some(filter) => format!(" Filter \u{201C}{filter}\u{201D} \u{2014} {status}"),
                None => format!(" {status}"),
            };
            // SAFETY: `self.status` is a live static control.
            let _ = unsafe { SetWindowTextW(self.status, &HSTRING::from(line)) };
        }
    }

    /// Shows a message in the status line until the next change.
    pub fn show_message(&self, text: &str) {
        // SAFETY: `self.status` is a live static control.
        let _ = unsafe { SetWindowTextW(self.status, &HSTRING::from(format!(" {text}"))) };
    }

    /// Repaints the cursor row after the active panel changed.
    pub fn redraw_cursor(&self, panel: &Panel) {
        if panel.row_count() > 0 {
            self.redraw(panel.cursor());
        }
    }

    fn update_sort_arrows(&self, panel: &Panel) {
        let header = HWND(send(self.list, LVM_GETHEADER, 0, 0).0 as *mut _);
        let sort = panel.sort();
        for (index, column) in COLUMNS.iter().enumerate().take(self.columns()) {
            let mut item = HDITEMW {
                mask: HDI_FORMAT,
                ..Default::default()
            };
            send(header, HDM_GETITEMW, index, (&raw mut item) as isize);
            let mut format = item.fmt.0 & !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
            if column.3 == sort.key {
                format |= if sort.descending {
                    HDF_SORTDOWN.0
                } else {
                    HDF_SORTUP.0
                };
            }
            item.fmt = HEADER_CONTROL_FORMAT_FLAGS(format);
            send(header, HDM_SETITEMW, index, (&raw const item) as isize);
        }
    }

    /// Shows icons from `image_list`. The app owns the list and shares it
    /// between both panels, hence `LVS_SHAREIMAGELISTS` at creation.
    pub fn set_image_list(&self, image_list: HIMAGELIST) {
        send(
            self.list,
            LVM_SETIMAGELIST,
            LVSIL_SMALL as usize,
            image_list.0,
        );
        // Hidden entries get dimmed icons; the state comes from the model
        // through LVN_GETDISPINFO.
        send(self.list, LVM_SETCALLBACKMASK, LVIS_CUT.0 as usize, 0);
        // SAFETY: repaints a live list.
        let _ = unsafe { InvalidateRect(Some(self.list), None, false) };
    }

    /// Opens the inline prompt with `label` and `text` (selected), in place
    /// of the status line, and moves focus into it.
    pub fn show_prompt(&self, label: &str, text: &str) {
        // SAFETY: updates, shows and focuses live child windows.
        unsafe {
            let _ = SetWindowTextW(self.prompt_label, &HSTRING::from(format!(" {label}")));
            let _ = SetWindowTextW(self.prompt, &HSTRING::from(text));
            let _ = ShowWindow(self.status, SW_HIDE);
            let _ = ShowWindow(self.prompt_label, SW_SHOW);
            let _ = ShowWindow(self.prompt, SW_SHOW);
            let _ = SetFocus(Some(self.prompt));
        }
        send(self.prompt, EM_SETSEL, 0, -1);
    }

    /// Selects the first `length` UTF-16 units of the prompt's text.
    pub fn select_prompt(&self, length: usize) {
        send(self.prompt, EM_SETSEL, 0, length as isize);
    }

    /// Moves the open prompt over the name in `row`, in the list's font, and
    /// shows the status line again.
    pub fn prompt_over_name(&self, row: usize) {
        let name = self.row_rect(row, LVIR_LABEL);
        // The name with its extension: as wide as both columns.
        let columns = [0, 1].map(|c| send(self.list, LVM_GETCOLUMNWIDTH, c, 0).0 as i32);
        let mut client = RECT::default();
        let mut corners = [
            POINT {
                x: name.left - 2,
                y: name.top - 3,
            },
            POINT {
                x: columns[0] + columns[1],
                y: name.bottom + 3,
            },
        ];
        let mut home = RECT::default();
        // SAFETY: reads, moves and shows live windows of this thread; the
        // points and rectangles are valid for the calls.
        unsafe {
            let _ = GetClientRect(self.list, &mut client);
            corners[1].x = corners[1].x.min(client.right);
            let parent = GetParent(self.list).unwrap_or_default();
            MapWindowPoints(Some(self.list), Some(parent), &mut corners);
            let _ = GetWindowRect(self.prompt, &mut home);
            let mut ends = [
                POINT {
                    x: home.left,
                    y: home.top,
                },
                POINT {
                    x: home.right,
                    y: home.bottom,
                },
            ];
            MapWindowPoints(None, Some(parent), &mut ends);
            self.prompt_home.set(Some(RECT {
                left: ends[0].x,
                top: ends[0].y,
                right: ends[1].x,
                bottom: ends[1].y,
            }));
            let _ = ShowWindow(self.prompt_label, SW_HIDE);
            let _ = ShowWindow(self.status, SW_SHOW);
            let _ = SetWindowPos(
                self.prompt,
                Some(HWND_TOP),
                corners[0].x,
                corners[0].y,
                corners[1].x - corners[0].x,
                corners[1].y - corners[0].y,
                SWP_NOACTIVATE,
            );
        }
        let font = send(self.list, WM_GETFONT, 0, 0).0 as usize;
        send(self.prompt, WM_SETFONT, font, 1);
    }

    pub fn prompt_is_over_name(&self) -> bool {
        self.prompt_home.get().is_some()
    }

    /// Closes the prompt and shows the status line again. Focus is the
    /// caller's to move.
    pub fn hide_prompt(&self) {
        // SAFETY: hides and shows live child windows.
        unsafe {
            let _ = ShowWindow(self.prompt, SW_HIDE);
            let _ = ShowWindow(self.prompt_label, SW_HIDE);
            let _ = ShowWindow(self.status, SW_SHOW);
        }
        if let Some(home) = self.prompt_home.take() {
            move_to(self.prompt, &home);
            let font = send(self.status, WM_GETFONT, 0, 0).0 as usize;
            send(self.prompt, WM_SETFONT, font, 1);
        }
    }

    /// The text typed into the prompt.
    pub fn prompt_text(&self) -> String {
        window_text(self.prompt)
    }

    /// Replaces the path bar with an edit holding `text`, selected.
    pub fn show_path_edit(&self, text: &str) {
        // SAFETY: updates, shows and focuses live child windows.
        unsafe {
            let _ = SetWindowTextW(self.path_edit, &HSTRING::from(text));
            let _ = ShowWindow(self.path, SW_HIDE);
            let _ = ShowWindow(self.path_edit, SW_SHOW);
            let _ = SetFocus(Some(self.path_edit));
        }
        send(self.path_edit, EM_SETSEL, 0, -1);
    }

    pub fn hide_path_edit(&self) {
        // SAFETY: hides and shows live child windows.
        unsafe {
            let _ = ShowWindow(self.path_edit, SW_HIDE);
            let _ = ShowWindow(self.path, SW_SHOW);
        }
    }

    pub fn path_text(&self) -> String {
        window_text(self.path_edit)
    }

    /// Repaints the rows after new icons arrived.
    pub fn repaint_rows(&self) {
        // SAFETY: repaints a live list; double buffering avoids flicker.
        let _ = unsafe { InvalidateRect(Some(self.list), None, false) };
    }

    /// Answers `LVN_GETDISPINFOW` from the in-memory snapshot. `icon` is the
    /// row's image list index when the list asks for one and icons are on.
    ///
    /// # Safety
    /// `info` must be the notification structure the list just sent.
    pub unsafe fn fill_display_info(
        info: &mut NMLVDISPINFOW,
        panel: &Panel,
        separator: &str,
        icon: Option<i32>,
    ) {
        let item = &mut info.item;
        if (item.mask & LVIF_IMAGE).0 != 0 {
            item.iImage = icon.unwrap_or(I_IMAGENONE);
        }
        if (item.mask & LVIF_STATE).0 != 0 {
            let hidden = usize::try_from(item.iItem).ok().is_some_and(|row| {
                matches!(panel.row(row), Some(Row::Entry { entry, .. }) if entry.attributes().hidden)
            });
            if hidden {
                item.state = LIST_VIEW_ITEM_STATE_FLAGS(item.state.0 | LVIS_CUT.0);
            }
            item.stateMask = LIST_VIEW_ITEM_STATE_FLAGS(item.stateMask.0 | LVIS_CUT.0);
        }
        if (item.mask & LVIF_TEXT).0 == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
            return;
        }
        let Ok(row) = usize::try_from(item.iItem) else {
            return;
        };
        let text = cell_text(panel, row, item.iSubItem, separator);
        let capacity = item.cchTextMax as usize - 1;
        let mut written = 0;
        for (i, unit) in text.encode_utf16().take(capacity).enumerate() {
            // SAFETY: the list provides a buffer of `cchTextMax` units.
            unsafe { *item.pszText.0.add(i) = unit };
            written = i + 1;
        }
        // SAFETY: `written <= capacity < cchTextMax`.
        unsafe { *item.pszText.0.add(written) = 0 };
    }

    fn row_rect(&self, row: usize, part: u32) -> RECT {
        let mut rect = RECT {
            left: part as i32,
            ..Default::default()
        };
        send(self.list, LVM_GETITEMRECT, row, (&raw mut rect) as isize);
        rect
    }

    /// The list fills the cursor bar only behind the text: this puts it under
    /// the icon too, which keeps its color.
    fn draw_cursor_icon(&self, hdc: HDC, row: usize, bar: HBRUSH) {
        let list = HIMAGELIST(send(self.list, LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0).0);
        let mut item = LVITEMW {
            mask: LVIF_IMAGE | LVIF_STATE,
            stateMask: LVIS_CUT,
            iItem: row as i32,
            ..Default::default()
        };
        let known = send(self.list, LVM_GETITEMW, 0, (&raw mut item) as isize).0 != 0;
        if list.is_invalid() || !known || item.iImage < 0 {
            return;
        }
        let icon = self.row_rect(row, LVIR_ICON);
        let ground = RECT {
            right: self.row_rect(row, LVIR_LABEL).left,
            ..self.row_rect(row, LVIR_BOUNDS)
        };
        // Hidden files stay dimmed.
        let style = if item.state.0 & LVIS_CUT.0 != 0 {
            ILD_TRANSPARENT | ILD_BLEND50
        } else {
            ILD_TRANSPARENT
        };
        let (mut width, mut height) = (0, 0);
        // SAFETY: `hdc` belongs to the list during this notification; the
        // image list and the brush outlive the paint.
        unsafe {
            let _ = ImageList_GetIconSize(list, Some(&raw mut width), Some(&raw mut height));
            FillRect(hdc, &ground, bar);
            let y = icon.top + (icon.bottom - icon.top - height) / 2;
            let none = COLORREF(CLR_NONE as u32);
            let _ = ImageList_DrawEx(
                list,
                item.iImage,
                hdc,
                icon.left,
                y,
                0,
                0,
                none,
                none,
                style,
            );
        }
    }

    /// Handles `NM_CUSTOMDRAW` for the list.
    pub fn custom_draw(
        &self,
        draw: &mut NMLVCUSTOMDRAW,
        panel: &Panel,
        active: bool,
        theme: &Theme,
    ) -> LRESULT {
        let stage = draw.nmcd.dwDrawStage;
        if stage == CDDS_PREPAINT {
            return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
        }
        let row = draw.nmcd.dwItemSpec;
        let is_cursor = row == panel.cursor();
        if stage == CDDS_ITEMPREPAINT {
            let (folder, marked, dim) = match panel.row(row) {
                Some(Row::Entry { entry, marked }) => {
                    let attributes = entry.attributes();
                    let dim = attributes.hidden || attributes.system;
                    (entry.is_dir(), marked, dim)
                }
                _ => (true, false, false),
            };
            // The model, not the native selection, decides how rows look.
            draw.nmcd.uItemState &= !(CDIS_SELECTED | CDIS_FOCUS);
            if is_cursor && active {
                draw.clrText = theme.palette.cursor_text;
                draw.clrTextBk = theme.palette.cursor;
            } else {
                draw.clrText = match panel.row(row) {
                    Some(Row::Entry { entry, .. }) => theme.text_color(entry, marked, dim),
                    _ => theme.palette.text,
                };
                draw.clrTextBk = theme.palette.window;
            }
            let font = theme.row_font(folder, marked);
            // SAFETY: the list owns `hdc` for the duration of this notification.
            unsafe { SelectObject(draw.nmcd.hdc, font.into()) };
            let mut result = CDRF_NEWFONT;
            if is_cursor {
                result |= CDRF_NOTIFYPOSTPAINT;
            }
            return LRESULT(result as isize);
        }
        if stage == CDDS_ITEMPOSTPAINT && is_cursor && active {
            self.draw_cursor_icon(draw.nmcd.hdc, row, theme.brushes[0]);
        }
        if stage == CDDS_ITEMPOSTPAINT && is_cursor && !active {
            let mut bounds = self.row_rect(row, LVIR_BOUNDS);
            // SAFETY: `hdc` belongs to the list during this notification;
            // the brush is owned by the theme, which outlives the paint.
            unsafe {
                let brush = theme.brushes[0];
                FrameRect(draw.nmcd.hdc, &bounds, brush);
                let _ = InflateRect(&mut bounds, -1, -1);
                FrameRect(draw.nmcd.hdc, &bounds, brush);
            }
        }
        LRESULT(CDRF_DODEFAULT as isize)
    }
}

fn move_to(hwnd: HWND, to: &RECT) {
    // SAFETY: moves a live child window of this thread.
    let _ = unsafe {
        MoveWindow(
            hwnd,
            to.left,
            to.top,
            to.right - to.left,
            to.bottom - to.top,
            true,
        )
    };
}

fn insert_column(list: HWND, index: usize, width: i32) {
    let (title, _, right, _) = COLUMNS[index];
    let mut title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let column = LVCOLUMNW {
        mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
        fmt: if right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
        cx: width,
        pszText: PWSTR(title.as_mut_ptr()),
        iSubItem: index as i32,
        ..Default::default()
    };
    send(list, LVM_INSERTCOLUMNW, index, (&raw const column) as isize);
}

fn cell_text(panel: &Panel, row: usize, column: i32, separator: &str) -> String {
    match panel.row(row) {
        None => String::new(),
        Some(Row::Parent) => match column {
            0 => "..".to_owned(),
            2 => "<DIR>".to_owned(),
            _ => String::new(),
        },
        Some(Row::Entry { entry, .. }) => match column {
            0 => entry.display_parts().0,
            1 => entry.display_parts().1,
            2 if entry.is_dir() && entry.attributes().reparse_point => "<LINK>".to_owned(),
            2 if entry.is_dir() => "<DIR>".to_owned(),
            2 => text::group_digits(entry.size(), separator),
            3 => entry
                .modified()
                .map(crate::format::date_time)
                .unwrap_or_default(),
            4 => entry.folder().into_owned(),
            _ => String::new(),
        },
    }
}

pub fn window_text(hwnd: HWND) -> String {
    // SAFETY: reads the text of a live window into a sized buffer.
    unsafe {
        let length = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buffer = vec![0u16; length + 1];
        let copied = GetWindowTextW(hwnd, &mut buffer).max(0) as usize;
        String::from_utf16_lossy(&buffer[..copied])
    }
}
