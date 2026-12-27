//! The window with the settings: a list of pages, and the page.
//!
//! It works on a copy of the settings and hands them back with OK or Apply.
//! Shortcuts and colors by file type are only in the file.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use ferrum_core::rar;
use ferrum_core::settings::{Settings, ThemeChoice, parse_font};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DEFAULT_CHARSET, EnumFontFamiliesExW, FIXED_PITCH, GetDC, LOGFONTW, ReleaseDC, TEXTMETRICW,
};
use windows::Win32::UI::Controls::{
    EM_SETLIMITTEXT, WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_LISTBOXW, WC_STATICW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBS_AUTOHSCROLL, CBS_DROPDOWN, CBS_DROPDOWNLIST,
    ES_AUTOHSCROLL, ES_NUMBER, LB_ADDSTRING, LB_GETCURSEL, LB_SETCURSEL, LBS_NOINTEGRALHEIGHT,
    LBS_NOTIFY, SW_HIDE, SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow, WS_BORDER, WS_GROUP,
    WS_TABSTOP, WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::dialogs::{Dialog, Event, child, item, run};
use crate::find::{checked, get_text};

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

const PROGRAMS: u16 = 300;
const ID_EDITOR: u16 = 302;
const ID_EDITOR_BROWSE: u16 = 303;
const ID_WINRAR: u16 = 305;
const ID_WINRAR_BROWSE: u16 = 306;
const ID_WINRAR_STATE: u16 = 307;
const ID_ASK_GB: u16 = 309;
const ID_ASK_FILES: u16 = 311;

const GENERAL: u16 = 400;
const ID_UPDATES: u16 = 401;
const ID_COMPARE: u16 = 403;
const ID_PROFILE: u16 = 406;
const ID_PORTABLE: u16 = 407;
const ID_FILE: u16 = 408;

const PAGES: [(&str, u16); 3] = [
    ("General", GENERAL),
    ("Display", DISPLAY),
    ("Programs", PROGRAMS),
];
const THEMES: [ThemeChoice; 3] = [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark];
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
    let build = |dialog: HWND| {
        let (settings, place) = &*now.borrow();
        build_frame(dialog);
        build_general(dialog, settings, place);
        build_display(dialog, settings);
        build_programs(dialog, settings);
        build_buttons(dialog);
        show_page(dialog, PAGE.get());
        crate::accessible::name(item(dialog, ID_PAGES), "Pages");
        // SAFETY: focuses a live child.
        let _ = unsafe { SetFocus(Some(item(dialog, ID_PAGES))) };
    };
    let on = |dialog: HWND, event: Event| match event {
        Event::Tick => show_winrar(dialog),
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
            if let Some(path) = crate::file_dialog::ask_program(dialog, "Editor for F4") {
                set_text(dialog, ID_EDITOR, &format!("\"{}\"", path.display()));
            }
        }
        Event::Command(ID_WINRAR_BROWSE) => {
            let from = get_text(item(dialog, ID_WINRAR));
            if let Some(path) = crate::file_dialog::ask_folder(dialog, Path::new(from.trim())) {
                set_text(dialog, ID_WINRAR, &path.display().to_string());
            }
        }
        Event::Command(ID_OK | ID_APPLY) => {
            let (before, place) = now.borrow().clone();
            let settings = read(dialog, &before);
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
        Event::Command(_) => {}
    };
    let dialog = Dialog {
        title: "Settings",
        build: &build,
        on: &on,
        ready: &|_| true,
    };
    run(owner, (384, 222), &dialog);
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
    child(dialog, WC_LISTBOXW, "", style, ID_PAGES, [7, 7, 76, 188]);
    for (name, _) in PAGES {
        add(item(dialog, ID_PAGES), LB_ADDSTRING, name);
    }
}

/// After the pages, for the order of the Tab key.
fn build_buttons(dialog: HWND) {
    let style = WS_TABSTOP.0 | BS_DEFPUSHBUTTON;
    child(dialog, WC_BUTTONW, "OK", style, ID_OK, [215, 201, 50, 14]);
    button(dialog, ID_CANCEL, "Cancel", [271, 201, 50, 14]);
    button(dialog, ID_APPLY, "&Apply", [327, 201, 50, 14]);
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
        "F&ont of the file lists:",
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
        check_box(dialog, id, text, on, 70 + 15 * index as i32);
    }
}

fn build_programs(dialog: HWND, settings: &Settings) {
    let edit = ES_AUTOHSCROLL as u32 | WS_TABSTOP.0;
    let text = "&Editor for F4 (empty: Notepad; %1 stands for the file):";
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

    label(
        dialog,
        ID_WINRAR - 1,
        "Folder of Win&RAR:",
        [LEFT, 44, WIDTH, 9],
    );
    child(
        dialog,
        WC_EDITW,
        &settings.winrar,
        edit,
        ID_WINRAR,
        [LEFT, 55, 225, 14],
    );
    button(
        dialog,
        ID_WINRAR_BROWSE,
        "Bro&wse...",
        [LEFT + 231, 55, 54, 14],
    );
    label(dialog, ID_WINRAR_STATE, "", [LEFT, 73, WIDTH, 18]);
    show_winrar(dialog);

    label(
        dialog,
        ID_ASK_GB - 1,
        "Ask before &unpacking more than",
        [LEFT, 103, 112, 9],
    );
    number(
        dialog,
        ID_ASK_GB,
        settings.unpack_ask_gb,
        [LEFT + 114, 101, 36, 14],
    );
    label(dialog, ID_ASK_FILES - 1, "GB &or", [LEFT + 155, 103, 22, 9]);
    number(
        dialog,
        ID_ASK_FILES,
        settings.unpack_ask_files,
        [LEFT + 179, 101, 48, 14],
    );
    label(dialog, ID_ASK_FILES + 1, "files", [LEFT + 232, 103, 40, 9]);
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
    let text = "Shortcuts and colors for file types are set in that file: \
                Options > Edit fn.ini, then Reload fn.ini.";
    label(dialog, ID_FILE + 1, text, [LEFT, 114, WIDTH, 18]);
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

/// Says what the folder of WinRAR is good for, also while it is typed.
fn show_winrar(dialog: HWND) {
    let typed = get_text(item(dialog, ID_WINRAR));
    thread_local! {
        static SEEN: RefCell<(isize, String)> = const { RefCell::new((0, String::new())) };
    }
    // Looks at the disk only after a change.
    let now = (dialog.0 as isize, typed);
    if SEEN.with_borrow(|seen| *seen == now) {
        return;
    }
    let text = winrar_state(&now.1);
    SEEN.set(now);
    set_text(dialog, ID_WINRAR_STATE, text);
}

fn winrar_state(typed: &str) -> &'static str {
    if typed.trim().is_empty() {
        return "Needed only for RAR archives. The other formats need no program.";
    }
    let folder = typed.to_owned();
    // It may be on a drive that does not answer.
    match crate::probe::in_time(move || (rar::program(&folder), rar::packer(&folder))) {
        Some((_, Some(_))) => "Found. RAR archives can be packed and unpacked.",
        Some((Some(_), None)) => "Found, but without Rar.exe: RAR archives can only be unpacked.",
        Some((None, None)) => "There is no Rar.exe or UnRAR.exe in this folder.",
        None => "This folder does not answer.",
    }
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
    let text = |id| get_text(item(dialog, id)).trim().to_owned();
    // An empty field changes nothing.
    let number = |id, old: u64| text(id).parse().unwrap_or(old);
    let theme = (0u16..).zip(THEMES).find(|(index, _)| is(ID_THEME + index));
    Settings {
        theme: theme.map_or(before.theme, |(_, theme)| theme),
        font: font(
            &before.font,
            send(item(dialog, ID_FONT), CB_GETCURSEL, 0, 0) > 0,
            &text(ID_FONT),
            &text(ID_FONT_SIZE),
        ),
        programs_first: is(ID_PROGRAMS_FIRST),
        full_names: is(ID_FULL_NAMES),
        fit_columns: is(ID_FIT_COLUMNS),
        folder_brackets: is(ID_BRACKETS),
        function_keys: is(ID_FUNCTION_KEYS),
        lock_split: is(ID_LOCK_SPLIT),
        editor: text(ID_EDITOR),
        winrar: text(ID_WINRAR),
        unpack_ask_gb: number(ID_ASK_GB, before.unpack_ask_gb),
        unpack_ask_files: number(ID_ASK_FILES, before.unpack_ask_files),
        update_check: is(ID_UPDATES),
        compare_seconds: number(ID_COMPARE, before.compare_seconds),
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
