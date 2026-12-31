//! The window with the settings: a list of pages, and the page.
//!
//! It works on a copy of the settings and hands them back with OK or Apply.
//! Shortcuts and everything that few will change are only in the file.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use ferrum_core::archive::rar;
use ferrum_core::settings::{ExtensionColor, Icons, Settings, ThemeChoice, parse_font};
use ferrum_core::tuning::{self, words};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DEFAULT_CHARSET, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, DrawTextW, EnumFontFamiliesExW, FIXED_PITCH, FillRect, FrameRect,
    GetDC, InflateRect, InvalidateRect, LOGFONTW, ReleaseDC, SetBkMode, SetTextColor, TEXTMETRICW,
    TRANSPARENT,
};
use windows::Win32::UI::Controls::Dialogs::{CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_SETLIMITTEXT, ODS_FLAGS, ODS_FOCUS, ODS_SELECTED, WC_BUTTONW, WC_COMBOBOXW,
    WC_EDITW, WC_LISTBOXW, WC_STATICW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_OWNERDRAW, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBS_AUTOHSCROLL, CBS_DROPDOWN,
    CBS_DROPDOWNLIST, ES_AUTOHSCROLL, ES_NUMBER, GetParent, LB_ADDSTRING, LB_GETCURSEL,
    LB_RESETCONTENT, LB_SETCURSEL, LB_SETITEMHEIGHT, LBS_HASSTRINGS, LBS_NOINTEGRALHEIGHT,
    LBS_NOTIFY, LBS_OWNERDRAWFIXED, MapDialogRect, SW_HIDE, SW_SHOW, SendMessageW, SetWindowTextW,
    ShowWindow, WS_BORDER, WS_GROUP, WS_TABSTOP, WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::app::panel_view::Palette;
use crate::ui::dialogs::{Dialog, Event, child, item, run};
use crate::window::find::{checked, get_text};

const BM_SETCHECK: u32 = 0x00F1;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_GROUPBOX: u32 = 0x0007;
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const SS_PATHELLIPSIS: u32 = 0x8000;
const SS_NOPREFIX: u32 = 0x0080;

const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_APPLY: u16 = 3;
const ID_PAGES: u16 = 100;

// Each page has the ids of its hundred.
const DISPLAY: u16 = 200;
/// Three of them, in the order of `THEMES`.
const ID_THEME: u16 = 201;
const ID_FONT: u16 = 205;
const ID_FONT_SIZE: u16 = 207;
const ID_PROGRAMS_FIRST: u16 = 210;
const ID_FULL_NAMES: u16 = 211;
const ID_FIT_COLUMNS: u16 = 212;
const ID_BRACKETS: u16 = 213;
const ID_FUNCTION_KEYS: u16 = 214;
const ID_LOCK_SPLIT: u16 = 215;

/// Three of them, in the order of `ICONS`.
const ID_ICONS: u16 = 221;

const PROGRAMS: u16 = 300;
const ID_EDITOR: u16 = 302;
const ID_EDITOR_BROWSE: u16 = 303;
/// A folder's field; its button and the line below come next.
const ID_UNRAR: u16 = 305;
const ID_ASK_GB: u16 = 309;
const ID_ASK_FILES: u16 = 311;
const ID_RAR: u16 = 314;

const GENERAL: u16 = 400;
const ID_UPDATES: u16 = 401;
const ID_COMPARE: u16 = 403;
const ID_PROFILE: u16 = 406;
const ID_PORTABLE: u16 = 407;
const ID_FILE: u16 = 408;
const ID_FILES_AT_ONCE: u16 = 412;
const ID_TRANSFERS_AT_ONCE: u16 = 414;

const COLORS: u16 = 500;
const ID_RULES: u16 = 501;
const ID_EXTENSIONS: u16 = 503;
const ID_LIGHT: u16 = 504;
const ID_DARK: u16 = 505;
const ID_ADD: u16 = 506;
const ID_REMOVE: u16 = 507;
const ID_DEFAULT: u16 = 508;

const PAGES: [(&str, u16); 4] = [
    ("General", GENERAL),
    ("Display", DISPLAY),
    ("File colors", COLORS),
    ("Programs", PROGRAMS),
];
const THEMES: [ThemeChoice; 3] = [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark];
const ICONS: [Icons; 3] = [Icons::None, Icons::Generic, Icons::Original];
const STANDARD: &str = "(standard)";

/// Where the settings are kept.
#[derive(Debug, Clone)]
pub struct Place {
    pub file: PathBuf,
    /// Whether that is beside the program. `None`: it cannot be chosen.
    pub portable: Option<bool>,
}

thread_local! {
    /// The page shown last.
    static PAGE: Cell<usize> = const { Cell::new(0) };
}

/// Shows the window. `apply` gets the settings with what was changed, and
/// whether they shall be beside the program; it returns where they are then.
/// Runs a modal loop: hold no borrows.
pub fn open(
    owner: HWND,
    settings: &Settings,
    place: &Place,
    apply: &dyn Fn(Settings, Option<bool>) -> Place,
) {
    // What the fields showed last, so that only changes count.
    let now = RefCell::new((settings.clone(), place.clone()));
    let rules = RefCell::new(settings.extension_colors.clone());
    let build = |dialog: HWND| {
        let (settings, place) = &*now.borrow();
        build_frame(dialog);
        build_general(dialog, settings, place);
        build_display(dialog, settings);
        build_colors(dialog, &rules.borrow());
        build_programs(dialog, settings);
        build_buttons(dialog);
        show_page(dialog, PAGE.get());
        crate::ui::accessible::name(item(dialog, ID_PAGES), "Pages");
        // SAFETY: focuses a live child.
        let _ = unsafe { SetFocus(Some(item(dialog, ID_PAGES))) };
    };
    let on = |dialog: HWND, event: Event| match event {
        Event::Double(_) => {}
        Event::Tick => show_rar(dialog),
        Event::Command(ID_PAGES) => {
            let chosen = send(item(dialog, ID_PAGES), LB_GETCURSEL, 0, 0);
            if let Ok(page) = usize::try_from(chosen)
                && page < PAGES.len()
                && page != PAGE.get()
            {
                show_page(dialog, page);
            }
        }
        Event::Command(ID_EDITOR_BROWSE) => {
            if let Some(path) = crate::ui::file_dialog::ask_program(dialog, "External editor") {
                set_text(dialog, ID_EDITOR, &format!("\"{}\"", path.display()));
            }
        }
        Event::Command(id) if [ID_UNRAR + 1, ID_RAR + 1].contains(&id) => {
            let from = get_text(item(dialog, id - 1));
            if let Some(path) = crate::ui::file_dialog::ask_folder(dialog, Path::new(from.trim())) {
                set_text(dialog, id - 1, &path.display().to_string());
            }
        }
        Event::Command(ID_OK | ID_APPLY) => {
            let (before, place) = now.borrow().clone();
            let mut settings = read(dialog, &before);
            settings.extension_colors = rules.borrow().clone();
            settings
                .extension_colors
                .retain(|r| !r.extensions.is_empty());
            let wanted = place
                .portable
                .map(|_| checked(item(dialog, ID_PORTABLE)))
                .filter(|wanted| Some(*wanted) != place.portable);
            if settings == before && wanted.is_none() {
                return;
            }
            let place = apply(settings.clone(), wanted);
            show_place(dialog, &place);
            now.replace((settings, place));
        }
        Event::Command(id) => change_colors(dialog, id, &rules),
        Event::Draw(draw) => draw_color(draw, &rules.borrow()),
    };
    let dialog = Dialog {
        title: "Settings",
        build: &build,
        on: &on,
        ready: &|_| true,
        leave: &|_| true,
    };
    run(owner, (384, 238), &dialog);
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: plain values, or strings that outlive the call, to a live
    // control.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
}

fn add(control: HWND, msg: u32, text: &str) {
    let text = HSTRING::from(text);
    send(control, msg, 0, text.as_ptr() as isize);
}

fn set_text(dialog: HWND, id: u16, text: &str) {
    if get_text(item(dialog, id)) != text {
        // SAFETY: sets the text of a live child.
        let _ = unsafe { SetWindowTextW(item(dialog, id), &HSTRING::from(text)) };
    }
}

fn label(dialog: HWND, id: u16, text: &str, place: [i32; 4]) {
    child(dialog, WC_STATICW, text, 0, id, place);
}

fn group(dialog: HWND, id: u16, text: &str, place: [i32; 4]) {
    child(dialog, WC_BUTTONW, text, BS_GROUPBOX, id, place);
}

/// A check box or radio button.
fn choice(dialog: HWND, id: u16, text: &str, style: u32, on: bool, place: [i32; 4]) {
    child(dialog, WC_BUTTONW, text, style, id, place);
    send(item(dialog, id), BM_SETCHECK, usize::from(on), 0);
}

fn check_box(dialog: HWND, id: u16, text: &str, on: bool, y: i32) {
    let style = WS_TABSTOP.0 | BS_AUTOCHECKBOX;
    choice(dialog, id, text, style, on, [LEFT, y, WIDTH, 11]);
}

/// The first of a group of radio buttons has the tab stop.
fn radio(first: bool) -> u32 {
    let first = if first {
        WS_GROUP | WS_TABSTOP
    } else {
        Default::default()
    };
    BS_AUTORADIOBUTTON | first.0
}

fn number(dialog: HWND, id: u16, value: u64, place: [i32; 4]) {
    let style = (ES_AUTOHSCROLL | ES_NUMBER) as u32 | WS_TABSTOP.0;
    child(dialog, WC_EDITW, &value.to_string(), style, id, place);
    send(item(dialog, id), EM_SETLIMITTEXT, 9, 0);
}

fn button(dialog: HWND, id: u16, text: &str, place: [i32; 4]) {
    child(dialog, WC_BUTTONW, text, WS_TABSTOP.0, id, place);
}

/// Where the pages begin, and how wide they are.
const LEFT: i32 = 92;
const WIDTH: i32 = 285;

fn build_frame(dialog: HWND) {
    let style = WS_TABSTOP.0 | WS_BORDER.0 | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32;
    child(dialog, WC_LISTBOXW, "", style, ID_PAGES, [7, 7, 76, 204]);
    for (name, _) in PAGES {
        add(item(dialog, ID_PAGES), LB_ADDSTRING, name);
    }
}

/// After the pages, for the order of the Tab key.
fn build_buttons(dialog: HWND) {
    let style = WS_TABSTOP.0 | BS_DEFPUSHBUTTON;
    child(dialog, WC_BUTTONW, "OK", style, ID_OK, [215, 217, 50, 14]);
    button(dialog, ID_CANCEL, "Cancel", [271, 217, 50, 14]);
    button(dialog, ID_APPLY, "&Apply", [327, 217, 50, 14]);
}

fn build_display(dialog: HWND, settings: &Settings) {
    group(dialog, DISPLAY, "Colors", [LEFT, 5, WIDTH, 30]);
    let names = ["Like &Windows", "&Light", "&Dark"];
    for (index, (name, theme)) in names.into_iter().zip(THEMES).enumerate() {
        let place = [LEFT + 10 + 90 * index as i32, 17, 86, 11];
        let id = ID_THEME + index as u16;
        let style = radio(index == 0);
        choice(dialog, id, name, style, settings.theme == theme, place);
    }
    label(
        dialog,
        ID_FONT - 1,
        "Fon&t of the file lists:",
        [LEFT, 46, 80, 9],
    );
    let list = WS_TABSTOP.0 | WS_VSCROLL.0 | WS_GROUP.0;
    let style = list | CBS_DROPDOWNLIST as u32;
    child(
        dialog,
        WC_COMBOBOXW,
        "",
        style,
        ID_FONT,
        [LEFT + 84, 44, 126, 150],
    );
    label(dialog, ID_FONT_SIZE - 1, "Si&ze:", [LEFT + 220, 46, 18, 9]);
    let style = WS_TABSTOP.0 | WS_VSCROLL.0 | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32;
    child(
        dialog,
        WC_COMBOBOXW,
        "",
        style,
        ID_FONT_SIZE,
        [LEFT + 241, 44, 44, 150],
    );
    let (name, size) = parse_font(&settings.font);
    let mut fonts = fixed_fonts();
    if let Some(name) = name
        && !fonts
            .iter()
            .any(|font| font.to_lowercase() == name.to_lowercase())
    {
        fonts.insert(0, name.to_owned());
    }
    fonts.insert(0, STANDARD.to_owned());
    let chosen = name.and_then(|name| {
        let mut all = fonts.iter();
        all.position(|font| font.to_lowercase() == name.to_lowercase())
    });
    for font in &fonts {
        add(item(dialog, ID_FONT), CB_ADDSTRING, font);
    }
    send(item(dialog, ID_FONT), CB_SETCURSEL, chosen.unwrap_or(0), 0);
    for size in [8, 9, 10, 11, 12, 14, 16, 18, 20, 24] {
        add(item(dialog, ID_FONT_SIZE), CB_ADDSTRING, &size.to_string());
    }
    set_text(dialog, ID_FONT_SIZE, &size.unwrap_or(10.0).to_string());
    group(dialog, ID_ICONS - 1, "Icons", [LEFT, 64, WIDTH, 30]);
    let names = ["N&one", "By &type of file", "Ori&ginal"];
    for (index, (name, icons)) in names.into_iter().zip(ICONS).enumerate() {
        let place = [LEFT + 10 + 90 * index as i32, 76, 86, 11];
        let id = ID_ICONS + index as u16;
        let style = radio(index == 0);
        choice(dialog, id, name, style, settings.icons == icons, place);
    }
    for (index, (id, text, on)) in [
        (
            ID_PROGRAMS_FIRST,
            "E&xecutable files on top",
            settings.programs_first,
        ),
        (
            ID_FULL_NAMES,
            "Extension &next to the name",
            settings.full_names,
        ),
        (ID_FIT_COLUMNS, "Autosize &columns", settings.fit_columns),
        (
            ID_BRACKETS,
            "Square &brackets around folders",
            settings.folder_brackets,
        ),
        (
            ID_FUNCTION_KEYS,
            "&Function-key bar",
            settings.function_keys,
        ),
        (
            ID_LOCK_SPLIT,
            "Loc&k the separator between the panels",
            settings.lock_split,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        check_box(dialog, id, text, on, 101 + 15 * index as i32);
    }
}

fn build_colors(dialog: HWND, rules: &[ExtensionColor]) {
    let text = "Files with these e&xtensions, in the Light theme and in Dark:";
    label(dialog, ID_RULES - 1, text, [LEFT, 7, WIDTH, 9]);
    let look = LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS;
    let style = (WS_TABSTOP | WS_BORDER | WS_VSCROLL).0 | look as u32;
    child(
        dialog,
        WC_LISTBOXW,
        "",
        style,
        ID_RULES,
        [LEFT, 18, WIDTH, 110],
    );
    // Higher lines than the font alone would give.
    let mut line = RECT {
        bottom: 12,
        ..RECT::default()
    };
    // SAFETY: converts the units of a live dialog into pixels.
    if unsafe { MapDialogRect(dialog, &mut line) }.is_ok() {
        let list = item(dialog, ID_RULES);
        send(list, LB_SETITEMHEIGHT, 0, line.bottom as isize);
    }
    let text = "Extensions, with s&paces between them; * stands for all others:";
    label(dialog, ID_EXTENSIONS - 1, text, [LEFT, 134, WIDTH, 9]);
    let edit = ES_AUTOHSCROLL as u32 | WS_TABSTOP.0;
    let place = [LEFT, 145, WIDTH, 14];
    child(dialog, WC_EDITW, "", edit, ID_EXTENSIONS, place);
    send(item(dialog, ID_EXTENSIONS), EM_SETLIMITTEXT, 4000, 0);
    let drawn = WS_TABSTOP.0 | BS_OWNERDRAW as u32;
    for (id, text, x) in [(ID_LIGHT, "Light", 0), (ID_DARK, "Dark", 57)] {
        let place = [LEFT + x, 165, 54, 14];
        child(dialog, WC_BUTTONW, text, drawn, id, place);
        crate::ui::accessible::name(item(dialog, id), &format!("Color in the {text} theme"));
    }
    button(dialog, ID_ADD, "A&dd", [LEFT + 119, 165, 50, 14]);
    button(dialog, ID_REMOVE, "&Remove", [LEFT + 172, 165, 50, 14]);
    button(dialog, ID_DEFAULT, "De&fault", [LEFT + 225, 165, 60, 14]);
    let text = "Of an extension that is there twice the last one counts.";
    label(dialog, ID_DEFAULT + 1, text, [LEFT, 185, WIDTH, 9]);
    fill_rules(dialog, rules, 0);
}

fn chosen_rule(dialog: HWND) -> Option<usize> {
    usize::try_from(send(item(dialog, ID_RULES), LB_GETCURSEL, 0, 0)).ok()
}

fn fill_rules(dialog: HWND, rules: &[ExtensionColor], chosen: usize) {
    let list = item(dialog, ID_RULES);
    send(list, LB_RESETCONTENT, 0, 0);
    for rule in rules {
        add(list, LB_ADDSTRING, &rule.extensions.join(" "));
    }
    send(list, LB_SETCURSEL, chosen, 0);
    show_rule(dialog, rules);
}

/// Shows the chosen line in the fields below the list.
fn show_rule(dialog: HWND, rules: &[ExtensionColor]) {
    let rule = chosen_rule(dialog).and_then(|index| rules.get(index));
    set_text(
        dialog,
        ID_EXTENSIONS,
        &rule.map_or_else(String::new, |rule| rule.extensions.join(" ")),
    );
    for id in [ID_EXTENSIONS, ID_LIGHT, ID_DARK, ID_REMOVE] {
        // SAFETY: enables and repaints a live child.
        unsafe {
            let _ = EnableWindow(item(dialog, id), rule.is_some());
            let _ = InvalidateRect(Some(item(dialog, id)), None, false);
        }
    }
}

/// What the controls of the page with the colors do.
fn change_colors(dialog: HWND, id: u16, rules: &RefCell<Vec<ExtensionColor>>) {
    let chosen = chosen_rule(dialog);
    match (id, chosen) {
        (ID_RULES, _) => show_rule(dialog, &rules.borrow()),
        (ID_EXTENSIONS, Some(index)) => {
            let typed = words(&get_text(item(dialog, ID_EXTENSIONS)));
            // The list tells of its changes while they are being made.
            let Ok(mut rules) = rules.try_borrow_mut() else {
                return;
            };
            if let Some(rule) = rules.get_mut(index)
                && rule.extensions != typed
            {
                rule.extensions = typed;
                // SAFETY: repaints a live child.
                let _ = unsafe { InvalidateRect(Some(item(dialog, ID_RULES)), None, false) };
            }
        }
        (ID_LIGHT | ID_DARK, Some(index)) => {
            let Some(rule) = rules.borrow().get(index).cloned() else {
                return;
            };
            let dark = id == ID_DARK;
            let Some(color) = ask_color(dialog, if dark { rule.dark } else { rule.light }) else {
                return;
            };
            {
                let rule = &mut rules.borrow_mut()[index];
                *(if dark {
                    &mut rule.dark
                } else {
                    &mut rule.light
                }) = color;
            }
            for id in [ID_RULES, id] {
                // SAFETY: repaints a live child.
                let _ = unsafe { InvalidateRect(Some(item(dialog, id)), None, false) };
            }
        }
        (ID_ADD, _) => {
            let [light, dark] = &tuning::get().colors;
            let new = ExtensionColor {
                light: light.text,
                dark: dark.text,
                extensions: Vec::new(),
            };
            rules.borrow_mut().push(new);
            let rules = rules.borrow();
            fill_rules(dialog, &rules, rules.len() - 1);
            // SAFETY: focuses a live child.
            let _ = unsafe { SetFocus(Some(item(dialog, ID_EXTENSIONS))) };
        }
        (ID_REMOVE, Some(index)) => {
            rules.borrow_mut().remove(index);
            let rules = rules.borrow();
            fill_rules(dialog, &rules, index.min(rules.len().saturating_sub(1)));
            // The button is off when nothing is left.
            // SAFETY: focuses a live child.
            let _ = unsafe { SetFocus(Some(item(dialog, ID_RULES))) };
        }
        (ID_DEFAULT, _) => {
            *rules.borrow_mut() = ExtensionColor::standard();
            fill_rules(dialog, &rules.borrow(), 0);
        }
        _ => {}
    }
}

/// The color window of Windows.
fn ask_color(owner: HWND, color: u32) -> Option<u32> {
    thread_local! {
        /// The user's own colors in that window.
        static OWN: Cell<[COLORREF; 16]> = const { Cell::new([COLORREF(0x00FF_FFFF); 16]) };
    }
    let mut own = OWN.get();
    let mut ask = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: Palette::from_rgb(color),
        lpCustColors: own.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN,
        ..Default::default()
    };
    // SAFETY: a complete structure; it and the colors outlive the call.
    let chosen = unsafe { ChooseColorW(&mut ask) }.as_bool();
    OWN.set(own);
    let COLORREF(bgr) = ask.rgbResult;
    chosen.then_some((bgr & 0xFF) << 16 | bgr & 0xFF00 | (bgr >> 16) & 0xFF)
}

/// Draws a line of the list, half in each theme, or one of the two buttons.
fn draw_color(draw: &DRAWITEMSTRUCT, rules: &[ExtensionColor]) {
    let id = draw.CtlID as u16;
    let on = |state: ODS_FLAGS| draw.itemState.0 & state.0 != 0;
    // SAFETY: asks for the parent of a live control.
    let dialog = unsafe { GetParent(draw.hwndItem) }.unwrap_or_default();
    let index = match id {
        ID_RULES => usize::try_from(draw.itemID as i32).ok(),
        _ => chosen_rule(dialog),
    };
    let rule = index.and_then(|index| rules.get(index));
    let themes = &tuning::get().colors;
    let area = draw.rcItem;
    let middle = (area.left + area.right) / 2;
    let left = RECT {
        right: middle,
        ..area
    };
    let right = RECT {
        left: middle,
        ..area
    };
    let parts: &[(RECT, usize)] = match id {
        ID_RULES => &[(left, 0), (right, 1)],
        ID_LIGHT => &[(area, 0)],
        ID_DARK => &[(area, 1)],
        _ => return,
    };
    for &(place, theme) in parts {
        let colors = &themes[theme];
        let color = rule.map(|rule| [rule.light, rule.dark][theme]);
        let text = match rule {
            _ if id != ID_RULES => format!("{}...", ["Light", "Dark"][theme]),
            Some(rule) => rule.extensions.join(" "),
            None => String::new(),
        };
        let mut text: Vec<u16> = text.encode_utf16().collect();
        let mut inside = RECT {
            left: place.left + 6,
            right: place.right - 6,
            ..place
        };
        let how = DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
        let how = if id == ID_RULES { how } else { how | DT_CENTER };
        // SAFETY: draws into the DC of this message; the brush is deleted.
        unsafe {
            let ground = CreateSolidBrush(Palette::from_rgb(colors.ground));
            FillRect(draw.hDC, &place, ground);
            let _ = DeleteObject(ground.into());
            SetBkMode(draw.hDC, TRANSPARENT);
            let color = color.unwrap_or(colors.hidden);
            SetTextColor(draw.hDC, Palette::from_rgb(color));
            if !text.is_empty() {
                DrawTextW(draw.hDC, &mut text, &mut inside, how);
            }
        }
    }
    // SAFETY: as above.
    unsafe {
        let marked = on(ODS_SELECTED) && id == ID_RULES;
        let palette = crate::ui::skin::palette();
        if marked || id != ID_RULES {
            let line = if marked || on(ODS_FOCUS) {
                palette.cursor
            } else {
                palette.line
            };
            let line = CreateSolidBrush(line);
            let mut frame = area;
            for _ in 0..if marked || on(ODS_FOCUS) { 2 } else { 1 } {
                FrameRect(draw.hDC, &frame, line);
                let _ = InflateRect(&mut frame, -1, -1);
            }
            let _ = DeleteObject(line.into());
        }
    }
}

fn build_programs(dialog: HWND, settings: &Settings) {
    let edit = ES_AUTOHSCROLL as u32 | WS_TABSTOP.0;
    let text = "External &editor (Alt+F3). Empty: Notepad; %1 stands for the file:";
    label(dialog, ID_EDITOR - 1, text, [LEFT, 7, WIDTH, 9]);
    child(
        dialog,
        WC_EDITW,
        &settings.editor,
        edit,
        ID_EDITOR,
        [LEFT, 18, 225, 14],
    );
    button(
        dialog,
        ID_EDITOR_BROWSE,
        "&Browse...",
        [LEFT + 231, 18, 54, 14],
    );

    for (id, text, folder, browse, y) in [
        (
            ID_UNRAR,
            "Folder of Un&RAR, which unpacks RAR archives (free):",
            &settings.unrar,
            "Bro&wse...",
            42,
        ),
        (
            ID_RAR,
            "&Folder of Rar, which packs and changes them (trial version):",
            &settings.rar,
            "Brow&se...",
            88,
        ),
    ] {
        label(dialog, id - 1, text, [LEFT, y, WIDTH, 9]);
        let place = [LEFT, y + 11, 225, 14];
        child(dialog, WC_EDITW, folder, edit, id, place);
        button(dialog, id + 1, browse, [LEFT + 231, y + 11, 54, 14]);
        label(dialog, id + 2, "", [LEFT, y + 28, WIDTH, 9]);
    }
    show_rar(dialog);

    label(
        dialog,
        ID_ASK_GB - 1,
        "Ask before &unpacking more than",
        [LEFT, 138, 112, 9],
    );
    number(
        dialog,
        ID_ASK_GB,
        settings.unpack_ask_gb,
        [LEFT + 114, 136, 36, 14],
    );
    label(dialog, ID_ASK_FILES - 1, "GB &or", [LEFT + 155, 138, 22, 9]);
    number(
        dialog,
        ID_ASK_FILES,
        settings.unpack_ask_files,
        [LEFT + 179, 136, 48, 14],
    );
    label(dialog, ID_ASK_FILES + 1, "files", [LEFT + 232, 138, 40, 9]);
}

fn build_general(dialog: HWND, settings: &Settings, place: &Place) {
    let text = "&Look for a new version at the start, once a day";
    check_box(dialog, ID_UPDATES, text, settings.update_check, 7);

    let text = "&Dates count as the same up to a difference of";
    label(dialog, ID_COMPARE - 1, text, [LEFT, 28, 152, 9]);
    number(
        dialog,
        ID_COMPARE,
        settings.compare_seconds,
        [LEFT + 155, 26, 36, 14],
    );
    label(dialog, ID_COMPARE + 1, "seconds", [LEFT + 196, 28, 60, 9]);

    group(
        dialog,
        ID_COMPARE + 2,
        "Keep the settings",
        [LEFT, 48, WIDTH, 58],
    );
    for (id, text, y) in [
        (ID_PROFILE, "In my &Windows profile", 60),
        (ID_PORTABLE, "In the folder of the &program (portable)", 74),
    ] {
        let place = [LEFT + 10, y, WIDTH - 20, 11];
        choice(dialog, id, text, radio(id == ID_PROFILE), false, place);
    }
    let style = SS_PATHELLIPSIS | SS_NOPREFIX;
    child(
        dialog,
        WC_STATICW,
        "",
        style,
        ID_FILE,
        [LEFT + 10, 90, WIDTH - 20, 9],
    );
    show_place(dialog, place);
    let text = "Shortcuts, the colors of the themes and much more are set in that file: \
                Options > Edit fn.ini, then Reload fn.ini.";
    label(dialog, ID_FILE + 1, text, [LEFT, 114, WIDTH, 18]);

    let numbers = &settings.tuning.numbers;
    let place = [LEFT, 140, WIDTH, 48];
    group(dialog, ID_FILES_AT_ONCE - 2, "From and to servers", place);
    for (id, text, value, y) in [
        (
            ID_FILES_AT_ONCE,
            "&Files copied at the same time (1 to 8):",
            numbers.files_at_once,
            153,
        ),
        (
            ID_TRANSFERS_AT_ONCE,
            "&Queued transfers at the same time (1 to 8):",
            numbers.transfers_at_once,
            170,
        ),
    ] {
        label(dialog, id - 1, text, [LEFT + 10, y + 2, 160, 9]);
        number(dialog, id, value, [LEFT + 175, y, 24, 14]);
    }
}

fn show_place(dialog: HWND, place: &Place) {
    let portable = place.portable == Some(true);
    for (id, on) in [(ID_PROFILE, !portable), (ID_PORTABLE, portable)] {
        let on = on && place.portable.is_some();
        send(item(dialog, id), BM_SETCHECK, usize::from(on), 0);
        // SAFETY: enables or disables a live child.
        let _ = unsafe { EnableWindow(item(dialog, id), place.portable.is_some()) };
    }
    set_text(dialog, ID_FILE, &place.file.display().to_string());
}

/// Says what the folders for RAR are good for, also while they are typed.
fn show_rar(dialog: HWND) {
    thread_local! {
        static SEEN: RefCell<(isize, [String; 2])> = const {
            RefCell::new((0, [String::new(), String::new()]))
        };
    }
    // Looks at the disk only after a change.
    let typed = [ID_UNRAR, ID_RAR].map(|id| get_text(item(dialog, id)));
    let now = (dialog.0 as isize, typed);
    if SEEN.with_borrow(|seen| *seen == now) {
        return;
    }
    let [unrar, rar] = now.1.clone();
    let packs = found(&rar, rar::packer);
    let unpacks = found(&unrar, rar::program);
    let text = match unpacks {
        Some(Some(true)) => "Found. RAR archives can be viewed and unpacked.",
        None if packs == Some(Some(true)) => "Not needed: Rar unpacks as well.",
        None => "Without it RAR archives are only listed.",
        Some(Some(false)) => "There is no UnRAR.exe in this folder.",
        Some(None) => SILENT,
    };
    set_text(dialog, ID_UNRAR + 2, text);
    let text = match packs {
        Some(Some(true)) => "Found. RAR archives can be packed and changed.",
        None => "Without it RAR archives are only read.",
        Some(Some(false)) => "There is no Rar.exe in this folder.",
        Some(None) => SILENT,
    };
    set_text(dialog, ID_RAR + 2, text);
    SEEN.set(now);
}

const SILENT: &str = "This folder does not answer.";

/// Whether the program is in a typed folder: `None` when nothing is typed,
/// `Some(None)` when the drive does not answer.
fn found(typed: &str, look: fn(&str) -> Option<PathBuf>) -> Option<Option<bool>> {
    let folder = typed.trim().to_owned();
    (!folder.is_empty()).then(|| crate::files::probe::in_time(move || look(&folder).is_some()))
}

fn show_page(dialog: HWND, page: usize) {
    PAGE.set(page);
    send(item(dialog, ID_PAGES), LB_SETCURSEL, page, 0);
    for (index, (_, first)) in PAGES.iter().enumerate() {
        for id in *first..*first + 100 {
            let control = item(dialog, id);
            if !control.is_invalid() {
                let how = if index == page { SW_SHOW } else { SW_HIDE };
                // SAFETY: shows or hides a live child.
                let _ = unsafe { ShowWindow(control, how) };
            }
        }
    }
}

/// `before` with what the fields say.
fn read(dialog: HWND, before: &Settings) -> Settings {
    let is = |id| checked(item(dialog, id));
    let icons = (0u16..).zip(ICONS).find(|(index, _)| is(ID_ICONS + index));
    let text = |id| get_text(item(dialog, id)).trim().to_owned();
    // An empty field changes nothing.
    let number = |id, old: u64| text(id).parse().unwrap_or(old);
    let theme = (0u16..).zip(THEMES).find(|(index, _)| is(ID_THEME + index));
    let mut tuning = before.tuning.clone();
    let numbers = &mut tuning.numbers;
    for (id, value) in [
        (ID_FILES_AT_ONCE, &mut numbers.files_at_once),
        (ID_TRANSFERS_AT_ONCE, &mut numbers.transfers_at_once),
    ] {
        *value = number(id, *value).clamp(1, 8);
    }
    Settings {
        theme: theme.map_or(before.theme, |(_, theme)| theme),
        font: font(
            &before.font,
            send(item(dialog, ID_FONT), CB_GETCURSEL, 0, 0) > 0,
            &text(ID_FONT),
            &text(ID_FONT_SIZE),
        ),
        icons: icons.map_or(before.icons, |(_, icons)| icons),
        programs_first: is(ID_PROGRAMS_FIRST),
        full_names: is(ID_FULL_NAMES),
        fit_columns: is(ID_FIT_COLUMNS),
        folder_brackets: is(ID_BRACKETS),
        function_keys: is(ID_FUNCTION_KEYS),
        lock_split: is(ID_LOCK_SPLIT),
        editor: text(ID_EDITOR),
        unrar: text(ID_UNRAR),
        rar: text(ID_RAR),
        unpack_ask_gb: number(ID_ASK_GB, before.unpack_ask_gb),
        unpack_ask_files: number(ID_ASK_FILES, before.unpack_ask_files),
        update_check: is(ID_UPDATES),
        compare_seconds: number(ID_COMPARE, before.compare_seconds),
        tuning,
        ..before.clone()
    }
}

/// The font as the file has it; as it was when it means the same.
fn font(before: &str, named: bool, name: &str, size: &str) -> String {
    let (_, size) = parse_font(size);
    let size = size.unwrap_or(10.0);
    let name = if named { name } else { "" };
    let (old, old_size) = parse_font(before);
    if old.unwrap_or("") == name && old_size.unwrap_or(10.0) == size {
        return before.to_owned();
    }
    match (name, size) {
        ("", 10.0) => String::new(),
        _ => format!("{name} {size}").trim_start().to_owned(),
    }
}

/// The fonts whose letters are all equally wide, by name.
fn fixed_fonts() -> Vec<String> {
    unsafe extern "system" fn each(
        font: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        found: LPARAM,
    ) -> i32 {
        // SAFETY: Windows passes a valid font, and the vector from below.
        let (font, found) = unsafe { (&*font, &mut *(found.0 as *mut Vec<String>)) };
        let length = font.lfFaceName.iter().position(|unit| *unit == 0);
        let name = String::from_utf16_lossy(&font.lfFaceName[..length.unwrap_or(32)]);
        // Those with @ are for vertical text.
        if font.lfPitchAndFamily & 3 == FIXED_PITCH.0 && !name.starts_with('@') {
            found.push(name);
        }
        1
    }
    let all = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    let mut found: Vec<String> = Vec::new();
    // SAFETY: the callback gets the vector only during this call; the DC of
    // the screen is given back.
    unsafe {
        let hdc = GetDC(None);
        let to = LPARAM(&raw mut found as isize);
        EnumFontFamiliesExW(hdc, &all, Some(each), to, 0);
        ReleaseDC(None, hdc);
    }
    found.sort_by_key(|name| name.to_lowercase());
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_font_is_written_only_when_it_changed() {
        assert_eq!(font("", false, STANDARD, "10"), "");
        assert_eq!(font("", false, STANDARD, "12"), "12");
        assert_eq!(font("", true, "IBM Plex Mono", "11"), "IBM Plex Mono 11");
        assert_eq!(font("Consolas, 11", true, "Consolas", "11"), "Consolas, 11");
        assert_eq!(font("Consolas 11", false, STANDARD, "10"), "");
        // Nothing that could be a size.
        assert_eq!(font("Consolas", true, "Consolas", "big"), "Consolas");
    }

    #[test]
    fn fonts_for_the_lists_are_found() {
        let fonts = fixed_fonts();
        assert!(fonts.iter().any(|name| name == "Consolas"), "{fonts:?}");
        assert!(!fonts.iter().any(|name| name == "Segoe UI"));
    }
}
