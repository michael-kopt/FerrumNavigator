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

pub mod chrome;
#[cfg(windows)]
pub mod drop_target;
#[cfg(windows)]
pub mod panel_view;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ferrum_core::Enumerator;
use ferrum_core::archive::pack::{LEVEL, Packing};
use ferrum_core::archive::rar::Locked;
use ferrum_core::archive::{Archives, Extracting, Format};
use ferrum_core::edit;
use ferrum_core::jobs::fileops::{self, NewFolder};
use ferrum_core::jobs::journal::Interrupted;
use ferrum_core::jobs::plan::{self, Destination, Operation};
use ferrum_core::jobs::rename::{self, Preset, Typed};
use ferrum_core::jobs::rename_job::{self, Renamed, Work};
use ferrum_core::keymap::{Action, Chord, Keymap};
use ferrum_core::panel::branch::{self, Contents};
use ferrum_core::panel::loader::online_only;
use ferrum_core::panel::location;
use ferrum_core::picture;
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::remote::servers::{self, Server};
use ferrum_core::settings::{
    CopySettings, ExtensionColor, Icons, Loaded, PanelSettings, SavedTab, Settings, SettingsFile,
    TabFile, ThemeChoice, WindowPlacement, editor_command, parse_font,
};
use ferrum_core::sync::compare::{self, Comparison, Listed};
use ferrum_core::tuning::{self, Tuning};
use ferrum_core::update::{self, Version};
use ferrum_core::{
    BranchOptions, Command, Effects, Entry, Filter, Found, Navigator, Panel, Row, Side, SortKey,
    TabLock, TabState, TabTag, ViewChange, Waker, metrics, text,
};
use windows::Win32::Foundation::{COLORREF, POINT};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, COLOR_WINDOW, CreateFontIndirectW, CreateSolidBrush, DEFAULT_CHARSET,
    DeleteObject, FF_MODERN, FIXED_PITCH, FillRect, HBRUSH, HDC, HFONT, InvalidateRect, LOGFONTW,
    MONITOR_DEFAULTTONULL, MonitorFromRect, SetBkColor, SetTextColor, UpdateWindow,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RedrawWindow, ScreenToClient,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize, RevokeDragDrop};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, ICC_TAB_CLASSES,
    INITCOMMONCONTROLSEX, InitCommonControlsEx, LVIF_IMAGE, LVIF_STATE, LVN_COLUMNCLICK,
    LVN_GETDISPINFOW, NM_CLICK, NM_CUSTOMDRAW, NM_RCLICK, NMCUSTOMDRAW, NMHDR, NMLISTVIEW,
    NMLVCUSTOMDRAW, NMLVDISPINFOW, TCN_SELCHANGE,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
    SystemParametersInfoForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::DragDetect;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetDoubleClickTime, GetFocus, GetKeyState, IsWindowEnabled, ReleaseCapture,
    SetCapture, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::Shell::IContextMenu;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_DBLCLKS, CW_USEDEFAULT, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyMenu, DestroyWindow, DispatchMessageW, EN_CHANGE, GWLP_USERDATA, GetClientRect,
    GetCursorPos, GetLastActivePopup, GetMenu, GetMessageTime, GetMessageW, GetWindowLongPtrW,
    GetWindowPlacement, GetWindowRect, HTCLIENT, IDC_ARROW, IDC_SIZEWE, IsChild, IsIconic,
    IsZoomed, KillTimer, LoadCursorW, MB_ICONERROR, MB_ICONWARNING, MB_OK, MF_CHECKED, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MSG, MessageBoxW, NONCLIENTMETRICSW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SPI_GETHIGHCONTRAST, SPI_GETNONCLIENTMETRICS, STN_CLICKED, SW_RESTORE,
    SW_SHOW, SW_SHOWDEFAULT, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetCursor, SetForegroundWindow, SetMenu,
    SetTimer, SetWindowLongPtrW, SetWindowPlacement, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenuEx,
    TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WINDOWPLACEMENT, WM_APP,
    WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_CTLCOLORBTN,
    WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ENDSESSION,
    WM_ERASEBKGND, WM_INITMENUPOPUP, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MEASUREITEM, WM_MENUCHAR, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS,
    WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_SYSKEYDOWN, WM_THEMECHANGED, WM_TIMER,
    WM_VSCROLL, WNDCLASSEXW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::app::chrome::{FunctionStrip, MenuCommand, PopupItem};
use crate::app::drop_target::Dropped;
use crate::app::panel_view::{NameLook, Palette, PanelView, Theme, WAIT_TIMER, column_sort_key};
use crate::files::copy_ops::WindowsOps;
use crate::files::drives::{self, Space, WM_APP_SPACE};
use crate::files::fs_enum::FindFileEnumerator;
use crate::files::probe;
use crate::files::shell;
use crate::files::shell_items;
use crate::files::shell_ops::{self, DeleteMode, Outcome, Watch};
use crate::files::watch::DirectoryWatcher;
use crate::remote::connected;
use crate::remote::containers;
use crate::remote::dav;
use crate::remote::edited;
use crate::remote::lent;
use crate::remote::ssh;
use crate::ui::clipboard;
use crate::ui::dark;
use crate::ui::dialogs::{self, Weight};
use crate::ui::file_dialog;
use crate::ui::format;
use crate::ui::icons::{IconCache, WM_APP_ICONS, destroy_list};
use crate::ui::menu_bar;
use crate::update_check::{self, Checked, WM_APP_UPDATE};
use crate::view::editor;
use crate::view::viewer::{self, Opened, Subject};
use crate::window::background;
use crate::window::command_window;
use crate::window::containers_window;
use crate::window::find;
use crate::window::multi_rename;
use crate::window::new_folder;
use crate::window::properties;
use crate::window::servers_window;
use crate::window::settings_window::{self, Place};
use crate::window::sync_window;
use crate::window::transfer::{self, Finished, IntoArchive, Sources, Unpacking as FromArchive};

const CLASS_NAME: PCWSTR = w!("FerrumNavigatorMain");

/// Posted by loader workers when results are waiting.
const WM_APP_RESULTS: u32 = WM_APP + 1;
/// Posted with a `Box<String>` in lParam to show an error.
const WM_APP_ERROR: u32 = WM_APP + 2;
/// lParam is a `Box<(PathBuf, Vec<OsString>)>`: a folder and what was to be
/// deleted from it.
const WM_APP_DELETED: u32 = WM_APP + 4;
/// wParam is how much is deleted, in percent.
const WM_APP_DELETING: u32 = WM_APP + 90;
/// lParam is a `Box<Unpacked>`.
const WM_APP_UNPACKED: u32 = WM_APP + 5;
/// lParam is a `Box<Compared>`.
const WM_APP_COMPARED: u32 = WM_APP + 6;
/// lParam is a `Box<FolderSize>`.
const WM_APP_SIZED: u32 = WM_APP + 10;
/// wParam is how much of the files was compared, in percent.
const WM_APP_COMPARING: u32 = WM_APP + 7;

/// lParam is a `Box<QuickLoaded>`.
const WM_APP_QUICK_LOADED: u32 = WM_APP + 11;

/// Typed characters further apart than this start a new type-ahead prefix.
const TYPE_AHEAD_RESET: std::time::Duration = std::time::Duration::from_millis(1000);
/// History menu ids: back places are HISTORY_BACK + steps, forward places
/// HISTORY_FORWARD + steps.
const HISTORY_BACK: usize = 1000;
const HISTORY_FORWARD: usize = 2000;

/// Creates the main window and runs the message loop until it closes.
pub fn run() -> Result<u8> {
    ensure_dpi_awareness();
    init_common_controls();
    if std::env::var_os("FERRUM_TIMINGS").is_some() {
        metrics::set_sink(|line| eprintln!("[timing] {line}"));
    }

    // SAFETY: a null module name returns the running executable's handle.
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();
    // The shell context menu and drag-and-drop need OLE on the UI thread.
    // SAFETY: called once on this thread before any window exists;
    // balanced by OleUninitialize below.
    let ole = unsafe { OleInitialize(None) };
    crate::remote::portable::register();
    ssh::register();
    dav::register();
    crate::remote::s3::register();
    containers::register();
    lent::sweep();
    if let Some(folder) = drives::linked_folder() {
        device::keep(folder);
    }
    register_class(instance)?;
    editor::register_class()?;
    find::register_class()?;
    multi_rename::register_class()?;
    sync_window::register_class()?;
    transfer::register_class()?;
    background::register_class()?;
    let file = settings_file();
    let loaded = file.load();
    tuning::set(&loaded.settings.tuning);
    let result = create_main_window(instance).and_then(|hwnd| {
        let app = App::create(hwnd, instance, file)?;
        let app = Box::into_raw(Box::new(app));
        // SAFETY: stores a pointer that stays valid until after the message
        // loop; WM_NCDESTROY clears it before the box is freed below.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize) };
        ssh::set_window(hwnd);
        // SAFETY: `app` was just created from a live Box.
        unsafe { (*app).start(loaded, command_line_locations()) };
        let outcome = message_loop();
        // SAFETY: the window is destroyed and its userdata cleared, so no
        // other reference to the App remains.
        drop(unsafe { Box::from_raw(app) });
        outcome
    });
    // SAFETY: the class's only window is gone once the loop returns.
    unsafe {
        let _ = UnregisterClassW(CLASS_NAME, Some(instance));
        if ole.is_ok() {
            OleUninitialize();
        }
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

/// `fn.exe [left] [right]`: locations that replace the restored active tabs.
fn command_line_locations() -> [Option<PathBuf>; 2] {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let absolute = |path: PathBuf| std::path::absolute(&path).unwrap_or(path);
    [args.next().map(absolute), args.next().map(absolute)]
}

/// Where a panel starts without saved tabs: the current directory on the
/// left, the profile on the right.
fn default_location(side: Side) -> PathBuf {
    let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from(r"C:\"));
    match side {
        Side::Left => current,
        Side::Right => std::env::var_os("USERPROFILE").map_or(current, PathBuf::from),
    }
}

/// `FERRUM_SETTINGS` names the file; else see [`SettingsFile::find`].
fn settings_file() -> SettingsFile {
    if let Some(path) = std::env::var_os("FERRUM_SETTINGS") {
        return SettingsFile::new(PathBuf::from(path));
    }
    SettingsFile::find(program_folder().as_deref(), profile_folder().as_deref())
}

/// Settings kept here make the program portable.
fn program_folder() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent().map(Path::to_path_buf)
}

fn profile_folder() -> Option<PathBuf> {
    let roaming = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(roaming).join(ferrum_core::APP_NAME))
}

/// Saved tabs as the model takes them.
fn restored_tabs(saved: &[SavedTab]) -> Vec<(TabState, TabTag)> {
    saved
        .iter()
        .filter_map(|tab| {
            let state = TabState {
                // Nobody is root without having asked for it.
                location: Some(existing_location(&device::as_root(&tab.location, false))?),
                sort: tab.sort,
                ..TabState::default()
            };
            Some((state, tab.tag.clone()))
        })
        .collect()
}

/// The key with the modifiers held in the current message.
fn pressed(key: VIRTUAL_KEY) -> Chord {
    // SAFETY: reads the keyboard state of the current message.
    let held = |vk: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(vk.0)) } < 0;
    Chord {
        key: key.0,
        ctrl: held(VK_CONTROL),
        shift: held(VK_SHIFT),
        alt: held(VK_MENU),
    }
}

/// The quick view or its field to search in.
fn quick_has_focus(quick: HWND) -> bool {
    // SAFETY: compares windows of this thread.
    unsafe {
        let focus = GetFocus();
        focus == quick || IsChild(quick, focus).as_bool()
    }
}

/// What a quick view beside `panel` shows.
fn to_show(panel: &Panel) -> Shown {
    match panel.row(panel.cursor()) {
        Some(Row::Entry { entry, .. }) if entry.is_dir() => Shown::Folder {
            path: panel.location().unwrap_or(Path::new("")).join(entry.path()),
            modified: entry.modified(),
            in_archive: panel.needs_reading(),
        },
        Some(Row::Entry { entry, .. }) => match panel.cursor_file() {
            Some(path) => Shown::File {
                path,
                size: entry.size(),
                modified: entry.modified(),
                in_archive: panel.needs_reading(),
            },
            None => Shown::Nothing,
        },
        _ => Shown::Nothing,
    }
}

/// Hands something to show to the main window, for the quick view.
fn post_quick(main: usize, cancel: Arc<AtomicBool>, loaded: Opened) {
    let raw = Box::into_raw(Box::new((cancel, loaded) as QuickLoaded));
    // SAFETY: on success the main window takes ownership of the box; on
    // failure it is reclaimed here.
    unsafe {
        let main = Some(HWND(main as *mut _));
        let lparam = LPARAM(raw as isize);
        if PostMessageW(main, WM_APP_QUICK_LOADED, WPARAM(0), lparam).is_err() {
            drop(Box::from_raw(raw));
        }
    }
}

/// The devices in the menu of drives, whose items are their letters.
const DEVICE_ITEMS: usize = 0x1000;

/// lParam is a `Box<Connected>`.
const WM_APP_CONNECTED: u32 = WM_APP + 13;

/// The panel, the server, and the folder to start in or what went wrong.
type Connected = (Side, String, std::io::Result<PathBuf>);

/// A file on a device, for the viewer.
pub fn read_from_device(path: &Path, cancel: &AtomicBool) -> std::io::Result<Subject> {
    let most = tuning::numbers().archive_view_mb * 1024 * 1024;
    let go_on = || !cancel.load(Ordering::Relaxed);
    let bytes = device::read_whole(path, most, &go_on)?;
    Ok(Subject::Read(path.to_path_buf(), bytes))
}

/// How a list of names gives an item: folders end in a backslash.
fn listed(entry: &Entry, path: &Path) -> String {
    let end = match entry.is_dir() {
        true if device::is_server(path) => "/",
        true => "\\",
        false => "",
    };
    format!("{}{end}", path.shown())
}

fn open_tab_at(path: PathBuf) -> (TabState, TabTag) {
    let state = TabState {
        location: Some(path),
        ..TabState::default()
    };
    (state, TabTag::default())
}

/// A panel's tabs, for a file. Column widths are not part of them.
fn tabs_to_save(nav: &Navigator, side: Side) -> PanelSettings {
    let (states, active) = nav.tab_states(side);
    let mut panel = PanelSettings::default();
    for (index, state) in states.into_iter().enumerate() {
        let Some(location) = state.location else {
            continue;
        };
        if index == active {
            panel.active_tab = panel.tabs.len();
        }
        panel.tabs.push(SavedTab {
            location,
            sort: state.sort,
            tag: nav.tab_tag(side, index),
        });
    }
    panel
}

/// A saved location that no longer exists falls back to its nearest
/// existing parent. Places on the network are left alone, so that a tab is
/// not lost because a server is off: the panel then says what is wrong.
fn existing_location(path: &Path) -> Option<PathBuf> {
    if drives::is_remote(path) {
        return Some(path.to_path_buf());
    }
    let saved = path.to_path_buf();
    let found = probe::in_time(move || {
        if ferrum_core::archive::locate(&saved).is_some() {
            return Some(saved);
        }
        saved
            .ancestors()
            .find(|p| p.is_dir())
            .map(Path::to_path_buf)
    });
    found.unwrap_or_else(|| Some(path.to_path_buf()))
}

/// The panel, the listing in it, the folder there and the size of its files.
type FolderSize = (Side, u64, String, u64);

/// What the quick view shows, or is about to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shown {
    Nothing,
    Folder {
        path: PathBuf,
        modified: Option<SystemTime>,
        in_archive: bool,
    },
    File {
        path: PathBuf,
        size: u64,
        modified: Option<SystemTime>,
        in_archive: bool,
    },
}

/// The file under the cursor in place of the other panel.
struct Quick {
    hwnd: HWND,
    /// The panel it covers.
    side: Side,
    shown: Shown,
    /// Of the file being read.
    cancel: Arc<AtomicBool>,
}

type QuickLoaded = (Arc<AtomicBool>, Opened);

struct App {
    hwnd: HWND,
    nav: RefCell<Navigator>,
    views: [PanelView; 2],
    archives: Arc<Archives>,
    /// A file in an archive being unpacked for the viewer.
    unpacking: RefCell<Option<Background>>,
    quick: RefCell<Option<Quick>>,
    /// A check for a newer version runs, and the user waits for it.
    updating: Cell<bool>,
    update_asked: Cell<bool>,
    /// The panels being compared.
    comparing: RefCell<Option<Background>>,
    /// Deletions the shell is at, which Esc stops.
    deleting: RefCell<Vec<(Arc<AtomicBool>, Side)>>,
    theme: RefCell<Theme>,
    dpi: Cell<u32>,
    split: Cell<f32>,
    dragging: Cell<bool>,
    /// The shell context menu while it is open, for owner-drawn submenus.
    shell_menu: RefCell<Option<IContextMenu>>,
    separator: String,
    icons: RefCell<IconCache>,
    /// The open inline prompt, if any.
    prompt: Cell<Option<(Side, PromptKind)>>,
    /// Set while a message about the prompt is up, so the prompt survives
    /// losing focus to it.
    prompt_held: Cell<bool>,
    /// The right button is down: where, and on which row.
    right_press: Cell<Option<(Side, Option<usize>, POINT)>>,
    /// The name clicked last, for renaming in place.
    clicked: RefCell<Option<Clicked>>,
    /// What the rename prompt renames, from when it opened.
    renaming: RefCell<Option<(PathBuf, OsString)>>,
    /// The tab that the prompt names.
    naming: Cell<usize>,
    /// The click under way chose another tab.
    tab_chosen: Cell<bool>,
    /// The tab that the left button is down on.
    tab_dragged: Cell<Option<usize>>,
    /// The space of each panel's drive.
    space: RefCell<[DriveSpace; 2]>,
    /// The last folder shown on each server, by its address.
    server_places: RefCell<HashMap<String, PathBuf>>,
    /// Servers to leave when what uses them has stopped, and since when.
    leaving: RefCell<Option<(Vec<PathBuf>, Instant)>>,
    /// Exit as soon as the stopped jobs have ended.
    closing: Cell<bool>,
    /// The last mask used for marking, offered again next time.
    last_mask: RefCell<String>,
    /// Folders whose sizes are being added up.
    sizing: RefCell<Vec<(Side, u64, Arc<AtomicBool>)>>,
    type_ahead: RefCell<TypeAhead>,
    /// Set when a key was handled, so the character it produces is not
    /// also taken as type-ahead.
    skip_char: Cell<bool>,
    settings: RefCell<SettingsFile>,
    keymap: RefCell<Keymap>,
    prefs: RefCell<Prefs>,
    /// The preferences as last read from or written to the file, to tell
    /// edits made in the file from choices made in the menus.
    on_disk: RefCell<Prefs>,
    strip: FunctionStrip,
    transfers: background::Bar,
}

/// Timers of the lists; their own have low numbers.
const HOLD_TIMER: usize = 0xF401;
const RENAME_TIMER: usize = 0xF402;
/// Of the main window.
const TRANSFER_TIMER: usize = 0xF403;
const QUICK_TIMER: usize = 0xF404;
const LEAVE_TIMER: usize = 0xF406;
/// So long a stopped copy may take to tidy up before its server is left.
const LEAVE_WAIT: Duration = Duration::from_secs(10);
/// Clicks further apart than this are not one gesture.
const SLOW_CLICK: std::time::Duration = std::time::Duration::from_secs(3);

/// A click on a name: the row and what was there, and when.
type Clicked = ((Side, usize, OsString), Instant);

/// What a panel shows about its drive.
#[derive(Debug, Default)]
struct DriveSpace {
    root: String,
    folder: PathBuf,
    text: String,
    /// An answer is on its way, and whether to ask again after it.
    asked: bool,
    again: bool,
}

/// Set `cancel` to stop.
struct Background {
    side: Side,
    cancel: Arc<AtomicBool>,
}

type Compared = (
    Arc<AtomicBool>,
    [Listed; 2],
    compare::Options,
    // Whether to hide what is the same.
    bool,
    std::io::Result<Comparison>,
);

/// The path of an unpacked file, and its content or what went wrong.
type Unpacked = (Arc<AtomicBool>, PathBuf, std::io::Result<Member>);

/// A file out of an archive or a device.
enum Member {
    View(Subject),
    /// With the state it has there.
    Edit(Vec<u8>, Option<edit::bytes::Stamp>),
    /// A copy for another program.
    Open(PathBuf),
    /// One that goes back when it was changed.
    Outside(edited::Fetched),
}

/// Preferences from the settings file that are not part of the session.
#[derive(Debug, Clone, Default)]
struct Prefs {
    theme: ThemeChoice,
    /// The lists' font, as in the settings file.
    font: String,
    function_keys: bool,
    programs_first: bool,
    full_names: bool,
    fit_columns: bool,
    folder_brackets: bool,
    lock_split: bool,
    keys: Vec<(String, String)>,
    icons: Icons,
    extension_colors: Vec<ExtensionColor>,
    tuning: Tuning,
    editor: String,
    unrar: String,
    rar: String,
    unpack_ask_gb: u64,
    unpack_ask_files: u64,
    compare_seconds: u64,
    update_check: bool,
    update_checked: u64,
    update_found: String,
    /// The branch view's options, as typed.
    branch: String,
    rename_presets: Vec<Preset>,
    rename_typed: Typed,
    sync_masks: Vec<String>,
    new_folders: Vec<String>,
    copy: CopySettings,
    servers: Vec<Server>,
    certificates: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptKind {
    Branch,
    Path,
    Filter,
    Mark,
    Unmark,
    Rename,
    /// The name of the tab in `naming`.
    TabName,
}

#[derive(Debug, Default)]
struct TypeAhead {
    text: String,
    at: Option<Instant>,
}

impl App {
    fn create(hwnd: HWND, instance: HINSTANCE, settings: SettingsFile) -> Result<Self> {
        // SAFETY: `hwnd` is the live main window.
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let views = [
            PanelView::create(hwnd, instance, Side::Left, dpi)?,
            PanelView::create(hwnd, instance, Side::Right, dpi)?,
        ];
        for view in &views {
            subclass_list(view, hwnd);
            subclass_prompt(view.prompt, hwnd);
            subclass_prompt(view.path_edit, hwnd);
            // SAFETY: installs a subclass on a live control; it is removed in
            // the control's WM_NCDESTROY.
            let _ = unsafe { SetWindowSubclass(view.tabs, Some(tabs_proc), 0, hwnd.0 as usize) };
        }
        let theme = create_theme(dpi, &Prefs::default());
        let strip = FunctionStrip::create(hwnd, instance)?;
        strip.set_font(theme.font);
        let transfers = background::Bar::create(hwnd, instance, chrome::background_id())?;
        for view in &views {
            view.set_fonts(theme.font, theme.list);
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
        let archives = Arc::new(Archives::new(
            Arc::new(FindFileEnumerator),
            crate::ui::format::from_clock,
        ));
        Ok(Self {
            hwnd,
            nav: RefCell::new(Navigator::new(
                archives.clone(),
                Some(Arc::new(DirectoryWatcher)),
                waker,
            )),
            views,
            archives,
            unpacking: RefCell::new(None),
            quick: RefCell::new(None),
            updating: Cell::default(),
            update_asked: Cell::default(),
            comparing: RefCell::new(None),
            deleting: RefCell::default(),
            theme: RefCell::new(theme),
            dpi: Cell::new(dpi),
            split: Cell::new(0.5),
            dragging: Cell::new(false),
            shell_menu: RefCell::new(None),
            separator: crate::ui::format::thousands_separator(),
            icons: RefCell::new(IconCache::new(hwnd)),
            prompt: Cell::new(None),
            prompt_held: Cell::new(false),
            naming: Cell::default(),
            tab_chosen: Cell::default(),
            tab_dragged: Cell::default(),
            space: RefCell::default(),
            server_places: RefCell::default(),
            leaving: RefCell::default(),
            right_press: Cell::new(None),
            clicked: RefCell::new(None),
            renaming: RefCell::new(None),
            closing: Cell::new(false),
            last_mask: RefCell::new("*.*".to_owned()),
            sizing: RefCell::default(),
            type_ahead: RefCell::default(),
            skip_char: Cell::new(false),
            settings: RefCell::new(settings),
            keymap: RefCell::new(Keymap::default()),
            prefs: RefCell::new(Prefs {
                function_keys: true,
                ..Prefs::default()
            }),
            on_disk: RefCell::default(),
            strip,
            transfers,
        })
    }

    /// Builds the icons for the current DPI and contrast and hands them to
    /// the panels.
    fn rebuild_icons(&self) {
        let size = self.scale(16);
        let palette = self.theme.borrow().palette;
        let Ok(mut icons) = self.icons.try_borrow_mut() else {
            return;
        };
        let (new, old) = icons.rebuild(self.prefs.borrow().icons, size, &palette);
        drop(icons);
        // Setting the image list makes the lists ask for display info, which
        // borrows the cache again, so no borrow is held here.
        for view in &self.views {
            view.set_image_list(new);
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

    /// Restores the saved session (tabs, columns, split, active panel and
    /// window placement), with command-line locations replacing the active
    /// tabs, and shows the window.
    fn start(&self, loaded: Loaded, args: [Option<PathBuf>; 2]) {
        ssh::set_own(&loaded.settings.servers);
        dav::set_trusted(&loaded.settings.certificates);
        edited::find_lost(self.hwnd);
        for side in [Side::Left, Side::Right] {
            let main = self.hwnd;
            let folder_at = move |at| {
                // SAFETY: zero, or the App pointer, which outlives the lists.
                let app = unsafe { GetWindowLongPtrW(main, GWLP_USERDATA) } as *const App;
                // SAFETY: as above.
                unsafe { app.as_ref() }?.drop_folder(side, at)
            };
            // Without it only dropping files here is missing.
            let _ = drop_target::register(self.view(side).list, main, Box::new(folder_at));
        }
        let settings = loaded.settings;
        *self.prefs.borrow_mut() = Prefs::from(&settings);
        self.archives.set_rar(&settings.unrar, &settings.rar);
        *self.on_disk.borrow_mut() = Prefs::from(&settings);
        self.apply_preferences();
        self.split.set(settings.split);
        let dpi = self.dpi.get();
        let mut effects = Effects::default();
        {
            let mut nav = self.nav.borrow_mut();
            for side in [Side::Left, Side::Right] {
                let saved = &settings.panels[side.index()];
                self.view(side).set_column_widths(&saved.columns, dpi);
                let mut states = restored_tabs(&saved.tabs);
                if states.is_empty() {
                    states.push(open_tab_at(default_location(side)));
                }
                let mut active = saved.active_tab.min(states.len() - 1);
                if let Some(path) = args[side.index()].clone() {
                    if states[active].1.lock == TabLock::Folder {
                        active += 1;
                        states.insert(active, open_tab_at(path));
                    } else {
                        states[active].0.location = Some(path);
                    }
                }
                merge_effects(&mut effects, nav.open_tabs(side, states, active));
            }
            merge_effects(
                &mut effects,
                nav.execute(Command::Activate(settings.active)),
            );
        }
        self.rebuild_icons();
        self.layout();
        self.apply(effects);
        let placement = settings.window.and_then(|w| {
            let rect = RECT {
                left: w.x,
                top: w.y,
                right: w.x + w.width,
                bottom: w.y + w.height,
            };
            // Only where a monitor still shows it.
            // SAFETY: `rect` is a valid RECT for the call.
            let monitor = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) };
            (!monitor.is_invalid()).then_some((rect, w.maximized))
        });
        // SAFETY: `self.hwnd` is the live main window; the placement struct
        // is fully initialised.
        unsafe {
            match placement {
                Some((rect, maximized)) => {
                    let placement = WINDOWPLACEMENT {
                        length: size_of::<WINDOWPLACEMENT>() as u32,
                        showCmd: if maximized {
                            SW_SHOWMAXIMIZED
                        } else {
                            SW_SHOWNORMAL
                        }
                        .0 as u32,
                        rcNormalPosition: rect,
                        ..Default::default()
                    };
                    let _ = SetWindowPlacement(self.hwnd, &placement);
                }
                None => {
                    let _ = ShowWindow(self.hwnd, SW_SHOWDEFAULT);
                }
            }
            let _ = UpdateWindow(self.hwnd);
            let _ = SetFocus(Some(self.view(settings.active).list));
        }
        if let Some(aside) = loaded.damaged {
            post_error(
                self.hwnd.0 as usize,
                format!(
                    "The settings file was damaged and has been set aside as\n{}\n\n\
                     The last good settings were restored where possible.",
                    aside.shown()
                ),
            );
        }
        let dir = self.settings.borrow().folder().join("jobs");
        transfer::find_interrupted(self.hwnd, dir);
        shell_ops::set_owner(self.hwnd);
        self.check_when_due();
    }

    /// The session as it stands, for the settings file.
    fn current_settings(&self) -> Settings {
        let mut prefs = self.prefs.borrow().clone();
        // Somebody may have edited the file since it was read.
        if let Some(settings) = self.settings.borrow().read() {
            prefs.take_changes(&self.on_disk.borrow(), &Prefs::from(&settings));
        }
        let mut settings = Settings {
            split: self.split.get(),
            theme: prefs.theme,
            font: prefs.font,
            function_keys: prefs.function_keys,
            programs_first: prefs.programs_first,
            full_names: prefs.full_names,
            fit_columns: prefs.fit_columns,
            folder_brackets: prefs.folder_brackets,
            lock_split: prefs.lock_split,
            keys: prefs.keys,
            icons: prefs.icons,
            extension_colors: prefs.extension_colors,
            tuning: prefs.tuning,
            editor: prefs.editor,
            unrar: prefs.unrar,
            rar: prefs.rar,
            unpack_ask_gb: prefs.unpack_ask_gb,
            unpack_ask_files: prefs.unpack_ask_files,
            compare_seconds: prefs.compare_seconds,
            update_check: prefs.update_check,
            update_checked: prefs.update_checked,
            update_found: prefs.update_found,
            branch: prefs.branch,
            rename_presets: prefs.rename_presets,
            rename_typed: prefs.rename_typed,
            sync_masks: prefs.sync_masks,
            new_folders: prefs.new_folders,
            servers: prefs.servers,
            certificates: prefs.certificates,
            copy: prefs.copy,
            ..Settings::default()
        };
        let dpi = self.dpi.get();
        if let Ok(nav) = self.nav.try_borrow() {
            settings.active = nav.active();
            for side in [Side::Left, Side::Right] {
                let panel = &mut settings.panels[side.index()];
                *panel = tabs_to_save(&nav, side);
                panel.columns = self.view(side).column_widths(dpi);
            }
        }
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: `self.hwnd` is live; `placement` has its length set.
        if unsafe { GetWindowPlacement(self.hwnd, &mut placement) }.is_ok() {
            let rect = placement.rcNormalPosition;
            settings.window = Some(WindowPlacement {
                x: rect.left,
                y: rect.top,
                width: rect.right - rect.left,
                height: rect.bottom - rect.top,
                // SAFETY: plain query of a live window.
                maximized: unsafe { IsZoomed(self.hwnd) }.as_bool(),
            });
        }
        settings
    }

    fn save_settings(&self) {
        let settings = self.current_settings();
        let saved = self.settings.borrow().save(&settings);
        if saved.is_ok() {
            *self.on_disk.borrow_mut() = Prefs::from(&settings);
        }
        if let Err(error) = saved {
            eprintln!(
                "{}: could not save settings to {}: {error}",
                ferrum_core::APP_NAME,
                self.settings.borrow().path().shown()
            );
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
        let gap = self.scale(tuning::numbers().splitter_width as i32);
        let width = client.right - client.left;
        let mut height = client.bottom - client.top;
        if self.prefs.try_borrow().is_ok_and(|p| p.function_keys) {
            // The function-key bar takes the bottom row.
            let strip = bar + self.scale(4);
            height = (height - strip).max(0);
            self.strip.layout(height, width, strip);
        }
        if self.transfers.shown() {
            let strip = bar + self.scale(4);
            height = (height - strip).max(0);
            self.transfers.layout(height, width, strip);
        }
        let left = (((width - gap).max(0)) as f32 * self.split.get()).round() as i32;
        self.views[0].layout(0, left, height, bar);
        self.views[1].layout(left + gap, (width - left - gap).max(0), height, bar);
    }

    /// Shows how far the background transfers are, as long as there are any.
    fn show_transfers(&self) {
        if self.transfers.refresh() {
            // SAFETY: starts or ends a timer of a live window.
            unsafe {
                if self.transfers.shown() {
                    SetTimer(
                        Some(self.hwnd),
                        TRANSFER_TIMER,
                        tuning::numbers().background_update_ms as u32,
                        None,
                    );
                } else {
                    let _ = KillTimer(Some(self.hwnd), TRANSFER_TIMER);
                }
            }
            self.layout();
        }
    }

    /// Shows a panel's drive, and asks it anew how much is free.
    fn show_space(&self, side: Side, location: Option<&Path>) {
        let root = location.and_then(drives::root_of).unwrap_or_default();
        let folder = location.unwrap_or(Path::new("")).to_path_buf();
        if device::is_server(&folder) {
            let mut places = self.server_places.borrow_mut();
            places.insert(root.to_lowercase(), folder.clone());
        }
        let Ok(mut space) = self.space.try_borrow_mut() else {
            return;
        };
        let space = &mut space[side.index()];
        if space.root != root {
            *space = DriveSpace {
                root: root.clone(),
                ..DriveSpace::default()
            };
            self.view(side).set_drive(&root, "");
        }
        space.folder.clone_from(&folder);
        if space.asked {
            space.again = true;
        } else if !root.is_empty() {
            space.asked = drives::ask_space(self.hwnd, side, root, folder);
        }
    }

    fn on_space(&self, told: Space) {
        let mut space = self.space.borrow_mut();
        let space = &mut space[told.side.index()];
        if space.root != told.root {
            // The panel has gone to another drive since.
            return;
        }
        space.asked = false;
        let current = space.folder == told.folder;
        if current && space.text != told.text {
            self.view(told.side).set_drive(&told.root, &told.text);
            space.text = told.text;
        }
        if std::mem::take(&mut space.again) || !current {
            space.asked = drives::ask_space(self.hwnd, told.side, told.root, space.folder.clone());
        }
    }

    /// Shows a popup menu at a point on the screen. Returns the id of the
    /// chosen item. Runs a modal loop: hold no borrows.
    fn popup(&self, items: &[PopupItem], at: POINT) -> Option<usize> {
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

    /// The right mouse button on a tab strip: the menu of the tab there, or
    /// of the shown one.
    fn show_tab_menu(&self, side: Side) {
        let at = pointer();
        self.execute(Command::Activate(side));
        let Ok(nav) = self.nav.try_borrow() else {
            return;
        };
        let index = self
            .view(side)
            .tab_at(at)
            .unwrap_or_else(|| nav.tabs(side).1);
        let items = chrome::tab_menu(&self.keymap.borrow(), &nav.tab_tag(side, index).lock);
        drop(nav);
        let chosen = self.popup(&items, at);
        if let Some(MenuCommand::Action(action)) =
            chosen.and_then(|id| chrome::command_for(id as u16))
        {
            self.tab_action(side, index, action);
        }
    }

    /// Runs one of the actions on tabs for a given tab.
    fn tab_action(&self, side: Side, index: usize, action: Action) {
        use Action as A;
        let (tag, location, count) = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            let location = nav.tab_location(side, index).map(Path::to_path_buf);
            (nav.tab_tag(side, index), location, nav.tabs(side).0.len())
        };
        let set_lock = |wanted: TabLock| {
            let same = matches!(
                (&tag.lock, &wanted),
                (TabLock::Folder, TabLock::Folder) | (TabLock::Home(_), TabLock::Home(_))
            );
            let tag = TabTag {
                lock: if same { TabLock::Open } else { wanted },
                ..tag.clone()
            };
            self.edit_model(|nav| nav.set_tab_tag(side, index, tag));
        };
        match action {
            A::DuplicateTab => self.edit_model(|nav| nav.duplicate_tab(side, index)),
            A::RenameTab => {
                self.naming.set(index);
                self.open_prompt(side, PromptKind::TabName);
            }
            A::LockTab => set_lock(TabLock::Folder),
            A::LockTabLoosely => {
                if let Some(home) = location {
                    set_lock(TabLock::Home(home));
                }
            }
            A::MoveTabLeft if index > 0 => {
                self.edit_model(|nav| nav.move_tab(side, index, index - 1));
            }
            A::MoveTabRight => self.edit_model(|nav| nav.move_tab(side, index, index + 1)),
            A::CopyTab => self.edit_model(|nav| nav.copy_tab(side, index)),
            A::SaveTabs | A::SaveTabsBoth => self.save_tabs(side, action == A::SaveTabsBoth),
            A::LoadTabs | A::ReplaceTabs => self.load_tabs(side, action == A::ReplaceTabs),
            A::CloseTab => {
                if count < 2 {
                    return;
                }
                let question = "This tab is locked. Close it anyway?";
                if tag.lock == TabLock::Open || self.confirm(question, Weight::Careful) {
                    self.edit_model(|nav| nav.close_tab(side, index));
                }
            }
            A::CloseAllTabs => self.edit_model(|nav| nav.close_all_tabs(side)),
            A::CloseDuplicateTabs => self.edit_model(|nav| nav.close_duplicate_tabs(side)),
            A::TabList => self.show_tab_list(side),
            A::BackgroundTransfers => background::open(self.hwnd),
            _ => {}
        }
    }

    /// Every tab of a panel with its folder, as a menu under its path bar.
    fn show_tab_list(&self, side: Side) {
        let Ok(nav) = self.nav.try_borrow() else {
            return;
        };
        let (labels, active) = nav.tabs(side);
        let items: Vec<PopupItem> = labels
            .iter()
            .enumerate()
            .map(|(index, label)| {
                let folder = nav.tab_location(side, index);
                let folder = folder.map(|p| p.shown()).unwrap_or_default();
                PopupItem {
                    // Ampersands would turn into mnemonics.
                    text: format!("{label}\t{folder}").replace('&', "&&"),
                    id: index + 1,
                    checked: index == active,
                }
            })
            .collect();
        drop(nav);
        let mut bar = RECT::default();
        // SAFETY: the path bar is a live window; the key preselects the
        // first item, as a menu opened by keyboard should.
        unsafe {
            let _ = GetWindowRect(self.view(side).path, &mut bar);
            let down = WPARAM(VK_DOWN.0.into());
            for _ in 0..=active {
                let _ = PostMessageW(Some(self.hwnd), WM_KEYDOWN, down, LPARAM(0));
            }
        }
        let under = POINT {
            x: bar.left,
            y: bar.bottom,
        };
        if let Some(id) = self.popup(&items, under) {
            self.execute(Command::Activate(side));
            self.execute(Command::SelectTab(id - 1));
        }
    }

    fn save_tabs(&self, side: Side, both: bool) {
        let file = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            if both {
                let panels = [Side::Left, Side::Right].map(|side| tabs_to_save(&nav, side));
                TabFile::Both(Box::new(panels))
            } else {
                TabFile::One(tabs_to_save(&nav, side))
            }
        };
        let Some(path) = file_dialog::ask_tab_file(self.hwnd, true) else {
            return;
        };
        if let Err(error) = std::fs::write(&path, file.to_text()) {
            self.warn(&format!("Cannot save the tabs:\n{error}"));
        }
    }

    fn load_tabs(&self, side: Side, replace: bool) {
        let Some(path) = file_dialog::ask_tab_file(self.hwnd, false) else {
            return;
        };
        let file = match std::fs::read(&path) {
            Ok(bytes) => TabFile::parse(&String::from_utf8_lossy(&bytes)),
            Err(error) => {
                self.warn(&format!("Cannot load the tabs:\n{error}"));
                return;
            }
        };
        let Some(file) = file else {
            self.warn("This file has no tabs saved by Ferrum Navigator.");
            return;
        };
        let panels = match file {
            TabFile::One(panel) => vec![(side, panel)],
            TabFile::Both(panels) => [Side::Left, Side::Right].into_iter().zip(*panels).collect(),
        };
        for (side, panel) in panels {
            let tabs = restored_tabs(&panel.tabs);
            self.edit_model(|nav| {
                if replace {
                    nav.open_tabs(side, tabs, panel.active_tab)
                } else {
                    nav.add_tabs(side, tabs)
                }
            });
        }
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
            let mut relayout = false;
            for side in [Side::Left, Side::Right] {
                let i = side.index();
                if effects.tabs[i] || effects.panels[i].location {
                    let (labels, active) = nav.tabs(side);
                    self.view(side).set_tabs(&labels, active);
                }
                if effects.panels[i].location || effects.panels[i].layout {
                    self.show_space(side, nav.panel(side).location());
                }
            }
            // Both strips or none, so that the lists stay side by side.
            let several = [Side::Left, Side::Right]
                .iter()
                .any(|&side| nav.tabs(side).0.len() > 1);
            for view in &self.views {
                relayout |= view.show_tabs(several);
            }
            if relayout {
                self.layout();
            }
            effects.active_changed.then(|| self.view(nav.active()).list)
        };
        // Before the focus moves: the list may be behind the quick view.
        self.follow_quick();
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
        if let Some(path) = effects.view {
            let side = self.nav.try_borrow().map_or(Side::Left, |nav| nav.active());
            self.unpack(side, path, false);
        }
        if let Some(path) = effects.launch {
            if device::is_on(&path) {
                let side = self.nav.try_borrow().map_or(Side::Left, |nav| nav.active());
                return self.lend(side, path);
            }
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
        let failed = effects.failed;
        self.apply(effects);
        for side in [Side::Left, Side::Right] {
            if failed[side.index()] {
                self.unlock_panel(side);
            }
        }
    }

    /// Asks for the password if the panel is in an archive that needs one to
    /// show its names. Without it the panel goes back to the archive.
    fn unlock_panel(&self, side: Side) {
        // SAFETY: asks about the live main window. It is disabled while
        // another window asks something.
        if !unsafe { IsWindowEnabled(self.hwnd) }.as_bool() {
            return;
        }
        let place = |nav: &Navigator| nav.panel(side).location().map(Path::to_path_buf);
        let Some(shown) = self.nav.try_borrow().ok().and_then(|nav| place(&nav)) else {
            return;
        };
        let Some(archive) = self.archives.archive_of(&shown) else {
            return;
        };
        let Some(locked) = self.archives.refused(&archive) else {
            return;
        };
        let opened = crate::window::password::unlock(self.hwnd, &self.archives, &archive, locked);
        // Both panels may have waited for the same password.
        for side in [side, side.other()] {
            let shown = self.nav.try_borrow().ok().and_then(|nav| {
                let panel = nav.panel(side);
                let failed = matches!(panel.state(), ferrum_core::panel::LoadState::Failed(_));
                panel.location().filter(|_| failed).map(Path::to_path_buf)
            });
            let Some(shown) = shown else { continue };
            if self.archives.archive_of(&shown).as_ref() != Some(&archive) {
                continue;
            }
            let (to, focus) = match (opened, archive.parent(), archive.file_name()) {
                (false, Some(folder), Some(name)) => (folder.to_path_buf(), Some(name.to_owned())),
                _ => (shown, None),
            };
            self.edit_model(|nav| nav.navigate(side, to, focus));
        }
    }

    fn branch_options(&self) -> BranchOptions {
        // A damaged setting: everything.
        BranchOptions::parse(&self.prefs.borrow().branch).unwrap_or_default()
    }

    /// Shows the Explorer context menu for the targets of `side`: at `at`
    /// (screen coordinates, from a right-click), or at the cursor row. A
    /// click on empty space, or no targets, gives the folder's own menu.
    fn show_context_menu(&self, side: Side, at: Option<(POINT, Option<usize>)>) {
        if self.refused_in_archive(side, Action::ContextMenu) {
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
        let items = match self.keymap.try_borrow() {
            Ok(keymap) => chrome::file_menu(
                &keymap,
                !names.is_empty(),
                device::is_server(folder),
                device::has_permissions(folder),
            ),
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

    /// Puts the paths as the server has them on the clipboard; without `names`
    /// that of the folder.
    fn copy_server_paths(&self, side: Side, folder: &Path, names: &[OsString]) {
        let there = |path: &Path| {
            let path = ferrum_core::remote::servers::remote_path(path);
            String::from_utf8_lossy(&path).into_owned()
        };
        let paths: Vec<String> = match names {
            [] => vec![there(folder)],
            names => names.iter().map(|name| there(&folder.join(name))).collect(),
        };
        let message = match clipboard::set_text(self.hwnd, &paths.join("\r\n")) {
            Ok(()) if paths.len() == 1 => format!("On the clipboard: {}", paths[0]),
            Ok(()) => {
                let digits = text::group_digits(paths.len() as u64, &self.separator);
                format!("{digits} paths are on the clipboard.")
            }
            Err(error) => {
                return self.warn(&format!("Cannot use the clipboard:\n{}", error.message()));
            }
        };
        self.view(side).show_message(&message);
    }

    /// The right button went down: a short click marks the item, holding the
    /// button opens the menu.
    fn on_right_down(&self, side: Side, lparam: LPARAM) {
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
    fn take_right_press(&self) -> Option<(Side, Option<usize>, POINT)> {
        let press = self.right_press.take()?;
        // SAFETY: ends what `on_right_down` began.
        unsafe {
            let _ = KillTimer(Some(self.view(press.0).list), HOLD_TIMER);
            let _ = ReleaseCapture();
        }
        Some(press)
    }

    fn on_right_up(&self) {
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

    fn on_right_held(&self) {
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
    fn on_slow_click(&self, side: Side, lparam: LPARAM) {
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
    fn forget_clicks(&self, side: Side) {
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
    fn on_rename_timer(&self, side: Side) {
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
    fn drag_from(&self, side: Side, lparam: LPARAM) -> bool {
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

    /// The file under the cursor in `side`, or a beep when it is a folder.
    fn cursor_file(&self, side: Side) -> Option<PathBuf> {
        let file = self
            .nav
            .try_borrow()
            .ok()
            .and_then(|nav| nav.panel(side).cursor_file());
        if file.is_none() {
            // SAFETY: plays the system warning sound.
            let _ = unsafe { MessageBeep(MB_ICONWARNING) };
        }
        file
    }

    /// F3: opens the cursor file in a viewer window.
    fn view_file(&self, side: Side) {
        let Some(path) = self.cursor_file(side) else {
            return;
        };
        if self.needs_reading(side) {
            self.unpack(side, path, false);
        } else {
            let others = match self.nav.try_borrow() {
                Ok(nav) if picture::is_named(&path) => nav.panel(side).pictures(),
                _ => Vec::new(),
            };
            self.show_viewer(Subject::File(path), others);
        }
    }

    fn show_viewer(&self, subject: Subject, others: Vec<PathBuf>) {
        if let Err(message) = viewer::open(subject, others, self.hwnd) {
            post_error(self.hwnd.0 as usize, message);
        }
    }

    fn in_archive(&self, side: Side) -> bool {
        self.nav
            .try_borrow()
            .is_ok_and(|nav| nav.panel(side).in_archive())
    }

    fn on_device(&self, side: Side) -> bool {
        self.nav
            .try_borrow()
            .is_ok_and(|nav| nav.panel(side).on_device())
    }

    fn on_server(&self, side: Side) -> bool {
        let nav = self.nav.try_borrow();
        nav.is_ok_and(|nav| nav.panel(side).location().is_some_and(device::is_server))
    }

    fn needs_reading(&self, side: Side) -> bool {
        self.in_archive(side) || self.on_device(side)
    }

    /// Ctrl+Q: shows the file under the cursor in place of the panel that is
    /// not `side`, or that panel again.
    fn toggle_quick(&self, side: Side) {
        self.execute(Command::Activate(side));
        if self.quick.borrow().is_some() {
            return self.close_quick();
        }
        let hwnd = match viewer::create_quick(self.hwnd) {
            Ok(hwnd) => hwnd,
            Err(error) => {
                return self.warn(&format!("Cannot open the quick view:\n{error}"));
            }
        };
        let side = side.other();
        self.quick.replace(Some(Quick {
            hwnd,
            side,
            shown: Shown::Nothing,
            cancel: Arc::default(),
        }));
        self.view(side).set_cover(Some(hwnd));
        self.view(side).set_title(" Quick view");
        self.layout();
        // SAFETY: shows the new child window.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
        self.follow_quick();
    }

    fn close_quick(&self) {
        let Some(quick) = self.quick.take() else {
            return;
        };
        quick.cancel.store(true, Ordering::Relaxed);
        self.view(quick.side).set_cover(None);
        // SAFETY: ends the timer, and destroys a child window of this thread
        // that is not in a message now; the main window hands the focus on
        // to the active panel.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), QUICK_TIMER);
            if quick_has_focus(quick.hwnd) {
                let _ = SetFocus(Some(self.hwnd));
            }
            let _ = DestroyWindow(quick.hwnd);
        }
        if let Ok(nav) = self.nav.try_borrow() {
            let all = ViewChange {
                location: true,
                layout: true,
                status: true,
                ..ViewChange::default()
            };
            self.view(quick.side)
                .apply(&all, nav.panel(quick.side), &self.separator);
        }
        self.layout();
    }

    /// Has the quick view show what is under the cursor now, a moment later:
    /// a key held down goes past many files. Closes it when the panel it
    /// covers is wanted.
    fn follow_quick(&self) {
        let covered = self.quick.borrow().as_ref().map(|quick| quick.side);
        let Some(side) = covered else {
            return;
        };
        let wanted = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            (nav.active() != side).then(|| to_show(nav.panel(side.other())))
        };
        let Some(wanted) = wanted else {
            return self.close_quick();
        };
        let mut quick = self.quick.borrow_mut();
        let Some(quick) = quick.as_mut().filter(|quick| quick.shown != wanted) else {
            return;
        };
        quick.shown = wanted;
        quick.cancel.store(true, Ordering::Relaxed);
        quick.cancel = Arc::default();
        // SAFETY: (re)starts a timer of the live main window.
        unsafe {
            SetTimer(
                Some(self.hwnd),
                QUICK_TIMER,
                tuning::numbers().quick_view_ms as u32,
                None,
            )
        };
    }

    /// Reads what the quick view is to show, on a thread.
    fn load_quick(&self) {
        // SAFETY: ends a timer of the live main window.
        let _ = unsafe { KillTimer(Some(self.hwnd), QUICK_TIMER) };
        let wanted = self.quick.borrow().as_ref().map(|quick| {
            let cancel = quick.cancel.clone();
            (quick.hwnd, quick.side, quick.shown.clone(), cancel)
        });
        let Some((hwnd, side, shown, cancel)) = wanted else {
            return;
        };
        let (path, in_archive) = match shown {
            Shown::Nothing => {
                self.view(side).set_title(" Quick view");
                return viewer::show(hwnd, Opened::note(""));
            }
            Shown::Folder {
                path,
                modified,
                in_archive,
            } => return self.count_quick((hwnd, side), path, modified, in_archive, cancel),
            Shown::File {
                path, in_archive, ..
            } => (path, in_archive),
        };
        self.view(side).set_title(&format!(" {}", path.shown()));
        let archives = self.archives.clone();
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("quick-view".to_owned())
            .spawn(move || {
                let loaded = if device::is_on(&path) {
                    read_from_device(&path, &cancel).and_then(Opened::new)
                } else if in_archive {
                    let content = archives.content(&path, &cancel);
                    content.and_then(|content| {
                        Opened::new(Subject::Member(path.clone(), Arc::new(content)))
                    })
                } else if online_only(&path) {
                    let note = "This file is not on this computer. F3 fetches and shows it.";
                    Ok(Opened::note(note))
                } else {
                    Opened::new(Subject::File(path))
                };
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let loaded = loaded.unwrap_or_else(|error| {
                    Opened::note(&format!("This file cannot be shown:\n{error}"))
                });
                post_quick(target, cancel, loaded);
            });
        if let Err(error) = started {
            viewer::show(hwnd, Opened::note(&error.to_string()));
        }
    }

    /// Shows how much space a folder takes. It is counted on a thread, which
    /// also tells how far it is.
    fn count_quick(
        &self,
        (hwnd, side): (HWND, Side),
        path: PathBuf,
        modified: Option<SystemTime>,
        in_archive: bool,
        cancel: Arc<AtomicBool>,
    ) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.view(side).set_title(&format!(" {name}"));
        let mut head = format!("{name}\n\nFolder");
        if let Some(modified) = modified {
            head.push_str(&format!(", {}", crate::ui::format::date_time(modified)));
        }
        let (archives, target) = (self.archives.clone(), self.hwnd.0 as usize);
        let separator = self.separator.clone();
        let started = std::thread::Builder::new()
            .name("quick-view".to_owned())
            .spawn(move || {
                // Of what an archive takes only its own size is known.
                let cluster = (!in_archive).then(|| drives::cluster_size(&path)).flatten();
                let note = |found: &Contents, more: &str| {
                    let space = text::space(found, cluster.is_some(), &separator);
                    let note = Opened::note(&format!("{head}\n\n{space}{more}"));
                    post_quick(target, cancel.clone(), note);
                };
                let mut told = Instant::now();
                let go_on = &mut |found: &Contents| {
                    if told.elapsed() > archive_progress() {
                        told = Instant::now();
                        note(found, "\n\nCounting\u{2026}");
                    }
                    !cancel.load(Ordering::Relaxed)
                };
                let found = branch::contents(&*archives, &path, cluster.unwrap_or(0), go_on);
                if let Some(found) = found {
                    note(&found, "");
                }
            });
        if let Err(error) = started {
            viewer::show(hwnd, Opened::note(&error.to_string()));
        }
    }

    fn on_quick_loaded(&self, (cancel, loaded): QuickLoaded) {
        // One for another file may still arrive.
        let hwnd = self.quick.borrow().as_ref().and_then(|quick| {
            let current = Arc::ptr_eq(&quick.cancel, &cancel);
            current.then_some(quick.hwnd)
        });
        if let Some(hwnd) = hwnd {
            viewer::show(hwnd, loaded);
        }
    }

    /// A key pressed in the quick view. Only asks whether it is a shortcut
    /// unless `run`.
    fn on_quick_key(&self, key: VIRTUAL_KEY, run: bool) -> bool {
        if run {
            let side = self.nav.try_borrow().map(|nav| nav.active());
            return side.is_ok_and(|side| self.on_key(side, key));
        }
        let action = |map: &Keymap| map.action(pressed(key));
        self.keymap
            .try_borrow()
            .is_ok_and(|map| action(&map).is_some())
    }

    /// Reads a file in an archive or on a device on a thread and then shows
    /// it, or opens it in the editor. Esc stops; so does another file.
    fn unpack(&self, side: Side, path: PathBuf, edit: bool) {
        self.stop_unpacking();
        let cancel = Arc::new(AtomicBool::new(false));
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let on_device = device::is_on(&path);
        let doing = if on_device { "Reading" } else { "Unpacking" };
        self.view(side)
            .show_message(&format!("{doing} {name}\u{2026} (Esc stops)"));
        self.unpacking.replace(Some(Background {
            side,
            cancel: cancel.clone(),
        }));
        let archives = self.archives.clone();
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("unpack".to_owned())
            .spawn(move || {
                let content = if on_device {
                    edit::on_device::stamp(&path).and_then(|stamp| {
                        Ok(match read_from_device(&path, &cancel)? {
                            Subject::Read(_, bytes) if edit => Member::Edit(bytes, stamp),
                            subject => Member::View(subject),
                        })
                    })
                } else if edit {
                    edit::archived::stamp(&archives, &path).and_then(|stamp| {
                        let bytes = archives.to_edit(&path, &cancel)?;
                        Ok(Member::Edit(bytes, stamp))
                    })
                } else {
                    let content = archives.content(&path, &cancel);
                    content.map(|c| Member::View(Subject::Member(path.clone(), Arc::new(c))))
                };
                let unpacked: Unpacked = (cancel, path, content);
                let raw = Box::into_raw(Box::new(unpacked));
                // SAFETY: on success the main window takes ownership of the
                // box; on failure it is reclaimed here.
                unsafe {
                    let main = Some(HWND(target as *mut _));
                    if PostMessageW(
                        main,
                        WM_APP_UNPACKED,
                        WPARAM(edit.into()),
                        LPARAM(raw as isize),
                    )
                    .is_err()
                    {
                        drop(Box::from_raw(raw));
                    }
                }
            });
        if let Err(error) = started {
            self.stop_unpacking();
            self.warn(&format!("Cannot unpack the file:\n{error}"));
        }
    }

    /// Copies a file from a device and opens the copy as Explorer would. Esc
    /// stops; so does another file.
    fn lend(&self, side: Side, path: PathBuf) {
        self.fetch(side, path, |path, cancel| {
            lent::lend(path, cancel).map(Member::Open)
        });
    }

    /// Gets a copy of a file on a thread, for another program.
    fn fetch(
        &self,
        side: Side,
        path: PathBuf,
        copy: impl FnOnce(&Path, &AtomicBool) -> std::io::Result<Member> + Send + 'static,
    ) {
        self.stop_unpacking();
        let cancel = Arc::new(AtomicBool::new(false));
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.view(side)
            .show_message(&format!("Opening {name}\u{2026} (Esc stops)"));
        self.unpacking.replace(Some(Background {
            side,
            cancel: cancel.clone(),
        }));
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("lend".to_owned())
            .spawn(move || {
                let copy = copy(&path, &cancel);
                let raw = Box::into_raw(Box::new((cancel, path, copy) as Unpacked));
                // SAFETY: on success the main window takes ownership of the
                // box; on failure it is reclaimed here.
                unsafe {
                    let main = Some(HWND(target as *mut _));
                    let sent = PostMessageW(main, WM_APP_UNPACKED, WPARAM(0), LPARAM(raw as isize));
                    if sent.is_err() {
                        drop(Box::from_raw(raw));
                    }
                }
            });
        if let Err(error) = started {
            self.stop_unpacking();
            self.warn(&format!("Cannot open the file:\n{error}"));
        }
    }

    /// Returns whether there was anything to stop.
    fn stop_unpacking(&self) -> bool {
        let Some(unpacking) = self.unpacking.take() else {
            return false;
        };
        unpacking.cancel.store(true, Ordering::Relaxed);
        self.restore_status(unpacking.side);
        true
    }

    fn restore_status(&self, side: Side) {
        if let Ok(nav) = self.nav.try_borrow() {
            let change = ViewChange {
                status: true,
                ..ViewChange::default()
            };
            self.view(side)
                .apply(&change, nav.panel(side), &self.separator);
        }
    }

    fn on_unpacked(&self, (cancel, path, content): Unpacked, edit: bool) {
        // A stopped one may still arrive.
        let current = self
            .unpacking
            .borrow()
            .as_ref()
            .is_some_and(|u| Arc::ptr_eq(&u.cancel, &cancel));
        if !current {
            return;
        }
        let side = self.unpacking.take().map(|unpacking| unpacking.side);
        if let Some(side) = side {
            self.restore_status(side);
        }
        if let Err(error) = &content
            && let Some(locked) = Locked::of(error)
            && let Some(archive) = path.parent().and_then(|at| self.archives.archive_of(at))
            && let Some(side) = side
        {
            if crate::window::password::unlock(self.hwnd, &self.archives, &archive, locked) {
                self.unpack(side, path, edit);
            }
            return;
        }
        match content {
            Ok(Member::View(subject)) => self.show_viewer(subject, Vec::new()),
            Ok(Member::Open(copy)) => {
                let target = self.hwnd.0 as usize;
                shell::open(copy, move |message| post_error(target, message));
            }
            Ok(Member::Outside(fetched)) => {
                let copy = edited::add(self.hwnd, fetched);
                self.edit_path(&copy);
            }
            Ok(Member::Edit(bytes, stamp)) => {
                let archive = path.parent().and_then(|at| self.archives.archive_of(at));
                let way = match archive {
                    Some(archive) => editor::Way::Archive(self.way_into(archive)),
                    None if device::is_on(&path) => editor::Way::Device,
                    None => return,
                };
                let packed = editor::Packed {
                    way,
                    main: self.hwnd,
                };
                if let Err(message) = editor::open_packed(&path, bytes, stamp, packed) {
                    self.warn(&message);
                }
            }
            Err(error) if edit => self.warn(&editor::cannot_edit(&path, &error.to_string())),
            Err(error) => self.warn(&format!("Cannot open {}:\n{error}", path.shown())),
        }
    }

    /// Compares what the panels show on a thread, and then marks what
    /// differs. Esc stops.
    fn compare_panels(&self, side: Side, contents: bool, hide_same: bool) {
        self.stop_comparing();
        self.execute(Command::Activate(side));
        let Ok(sides) = self.nav.try_borrow().map(|nav| nav.compared()) else {
            return;
        };
        let sides = match sides {
            Ok(sides) => sides,
            Err(why) => return self.warn(&why),
        };
        let options = compare::Options {
            tolerance: Duration::from_secs(self.prefs.borrow().compare_seconds),
            contents,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.view(side)
            .show_message("Comparing\u{2026} (Esc stops)");
        self.comparing.replace(Some(Background {
            side,
            cancel: cancel.clone(),
        }));
        let archives = self.archives.clone();
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("compare".to_owned())
            .spawn(move || {
                let mut told = Instant::now();
                let found =
                    compare::compare(&sides, options, &*archives, &cancel, &mut |percent| {
                        if told.elapsed() < archive_progress() {
                            return;
                        }
                        told = Instant::now();
                        let main = Some(HWND(target as *mut _));
                        let percent = WPARAM(usize::from(percent));
                        // SAFETY: a plain message without pointers.
                        let _ = unsafe { PostMessageW(main, WM_APP_COMPARING, percent, LPARAM(0)) };
                    });
                let compared: Compared = (cancel, sides, options, hide_same, found);
                let raw = Box::into_raw(Box::new(compared));
                // SAFETY: on success the main window takes ownership of the
                // box; on failure it is reclaimed here.
                unsafe {
                    let main = Some(HWND(target as *mut _));
                    if PostMessageW(main, WM_APP_COMPARED, WPARAM(0), LPARAM(raw as isize)).is_err()
                    {
                        drop(Box::from_raw(raw));
                    }
                }
            });
        if let Err(error) = started {
            self.stop_comparing();
            self.warn(&format!("Cannot compare the panels:\n{error}"));
        }
    }

    /// Returns whether there was anything to stop.
    /// Stops the deletions that are running, if `all`; forgets those that have
    /// ended. Whether there were any.
    fn stop_deleting(&self, all: bool) -> bool {
        let mut ended = Vec::new();
        self.deleting.borrow_mut().retain(|(stop, side)| {
            let gone = stop.load(Ordering::Relaxed) || all;
            if gone {
                stop.store(true, Ordering::Relaxed);
                ended.push(*side);
            }
            !gone
        });
        for side in &ended {
            self.restore_status(*side);
        }
        !ended.is_empty()
    }

    fn stop_comparing(&self) -> bool {
        let Some(comparing) = self.comparing.take() else {
            return false;
        };
        comparing.cancel.store(true, Ordering::Relaxed);
        self.restore_status(comparing.side);
        true
    }

    fn on_compared(&self, (cancel, sides, options, hide_same, found): Compared) {
        // A stopped one may still arrive.
        let current = self
            .comparing
            .borrow()
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(&c.cancel, &cancel));
        if !current {
            return;
        }
        self.stop_comparing();
        let Ok(found) = found else {
            return;
        };
        let marked = match self.nav.try_borrow_mut() {
            Ok(mut nav) => nav.mark_compared(sides, &found, hide_same),
            Err(_) => None,
        };
        let Some((effects, hidden)) = marked else {
            return self.warn(
                "The panels changed while they were compared. Nothing was marked; compare again.",
            );
        };
        self.apply(effects);
        let mut text = found.text(options, hidden, &self.separator);
        if hide_same && found.same > 0 {
            text.push_str("\n\nThe same files are hidden. Esc shows them again.");
        }
        self.inform(&text);
    }

    /// Whether `action` cannot be done where the panel is; says so.
    fn refused_in_archive(&self, side: Side, action: Action) -> bool {
        use Action as A;
        if action == A::Permissions {
            let nav = self.nav.try_borrow();
            if nav.is_ok_and(|nav| {
                nav.panel(side)
                    .location()
                    .is_some_and(|here| device::has_permissions(here) || !device::is_on(here))
            }) && !self.in_archive(side)
            {
                return false;
            }
            self.warn(
                "Properties are shown for files on this computer, on servers with SSH and in \
                 containers.",
            );
            return true;
        }
        if self.on_device(side) {
            let what = match action {
                A::EditExternally if !self.on_server(side) => {
                    "The editor of this program (F4) opens files on a device."
                }
                A::MultiRename if !self.on_server(side) => {
                    "Files on a device can only be renamed one at a time."
                }
                A::Pack | A::Unpack => {
                    "Archives on a device cannot be made or opened. Copy the files to a folder on \
                     this computer first."
                }
                A::FindFiles => {
                    "Searching on a device is not supported. The branch view lists the files of \
                     all folders below this one, and the quick filter finds names in it."
                }
                _ => return false,
            };
            let what = if self.on_server(side) {
                what.replace("on a device", "on a server")
            } else {
                what.to_owned()
            };
            self.warn(&format!(
                "{} is not available here.\n\n{what}",
                action.label()
            ));
            return true;
        }
        let what = match action {
            A::EditExternally => {
                "The editor of this program (F4) opens files in ZIP and RAR archives."
            }
            A::Move | A::Rename | A::MultiRename | A::NewFolder | A::NewFile | A::Pack => {
                "Files in an archive can only be copied to a folder (F5) or deleted (F8)."
            }
            A::ContextMenu => "Explorer's menu does not work inside an archive.",
            A::FindFiles => "Searching inside archives is not supported.",
            _ => return false,
        };
        let refused = self.in_archive(side);
        if refused {
            self.warn(&format!(
                "{} is not available here.\n\n{what}",
                action.label()
            ));
        }
        refused
    }

    /// How the editor changes files in an archive.
    fn way_into(&self, archive: PathBuf) -> edit::archived::Way {
        let archives = self.archives.clone();
        edit::archived::Way {
            ops: Arc::new(Extracting::new(WindowsOps, archives.clone())),
            packing: Packing {
                archive,
                local: format::from_clock,
                clock: format::to_clock,
                level: LEVEL,
                remove_sources: false,
                rar: archives.rar(),
            },
            archives,
            temp: std::env::temp_dir(),
        }
    }

    /// F4: opens the cursor file in the editor of this program, or in the
    /// one from the settings.
    fn edit_file(&self, side: Side, external: bool) {
        let Some(path) = self.cursor_file(side) else {
            return;
        };
        if external && device::is_server(&path) {
            self.edit_copy(side, path);
        } else if external {
            self.edit_path(&path);
        } else if self.needs_reading(side) {
            if editor::come_to(&path) {
                return;
            }
            let archive = path.parent().and_then(|at| self.archives.archive_of(at));
            let format = archive.and_then(|archive| Format::of(archive.file_name()?));
            if format == Some(Format::Rar) && self.archives.rar().is_none() {
                return self.warn(transfer::NEEDS_RAR);
            }
            self.unpack(side, path, true);
        } else if let Err(message) = editor::open(&path, self.hwnd) {
            post_error(self.hwnd.0 as usize, message);
        }
    }

    /// Shows a find result in the active panel with the cursor on it, and
    /// brings the main window forward.
    fn go_to_found(&self, path: &Path) {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let Some((side, filtered)) = self.nav.try_borrow().ok().map(|nav| {
            let side = nav.active();
            (side, nav.panel(side).filter().is_some())
        }) else {
            return;
        };
        // A quick filter could hide the file.
        if filtered {
            self.edit_model(|nav| nav.set_filter(""));
        }
        self.edit_model(|nav| nav.navigate(side, folder.to_path_buf(), Some(name.to_os_string())));
        self.come_forward();
    }

    /// Brings the main window to the front with the active panel focused.
    fn come_forward(&self) {
        let Ok(side) = self.nav.try_borrow().map(|nav| nav.active()) else {
            return;
        };
        // SAFETY: restores, raises and focuses this thread's main window.
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.view(side).list));
        }
    }

    /// A modal warning over the main window.
    fn warn(&self, message: &str) {
        dialogs::warn(self.hwnd, ferrum_core::APP_NAME, message);
    }

    fn inform(&self, message: &str) {
        dialogs::tell(self.hwnd, ferrum_core::APP_NAME, message);
    }

    /// Asks a yes/no question; `risky` makes No the default.
    fn confirm(&self, message: &str, weight: Weight) -> bool {
        dialogs::ask(self.hwnd, ferrum_core::APP_NAME, message, weight)
    }

    /// F7: asks for a name, makes the folder (and any missing parents) and
    /// puts the cursor on it. Placeholders can make several.
    fn new_folder(&self, side: Side) {
        let asked = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let current = panel.location()?.to_path_buf();
            let entry = match panel.row(panel.cursor()) {
                Some(Row::Entry { entry, .. }) => Some(entry),
                _ => None,
            };
            let name = entry.map(|entry| entry.path());
            let under = rename::Item {
                // Without a name it only says which folder this is.
                path: current.join(name.as_deref().unwrap_or(Path::new("x"))),
                is_folder: entry.is_some_and(|entry| entry.is_dir()),
                size: entry.map_or(0, |entry| entry.size()),
                // The date of a new folder is today.
                modified: Some(SystemTime::now()),
            };
            Some((current, name, under))
        });
        let Some((current, name, under)) = asked else {
            return self.warn("This panel shows no folder.");
        };
        let check = |typed: &str| -> std::result::Result<Vec<NewFolder>, String> {
            let names = rename::folder_names(typed, &under, name.is_some(), multi_rename::CLOCK)?;
            let made = names.iter();
            made.map(|name| match device::is_server(&current) {
                // `%` is an ordinary character there.
                true => on_time(&current, name, fileops::new_folder),
                false => fileops::new_folder(&current, &expand_environment(name)),
            })
            .collect()
        };
        let offered = name.as_deref().unwrap_or(Path::new("")).to_string_lossy();
        let before = self.prefs.borrow().new_folders.clone();
        let Some((typed, made)) = new_folder::ask(self.hwnd, &offered, &before, &check) else {
            return;
        };
        Typed::remember(&mut self.prefs.borrow_mut().new_folders, &typed);
        let failed = made.iter().find_map(|folder| {
            let made = match device::is_on(&folder.path) {
                true if device::is_server(&folder.path) => on_time(&folder.path, "", |path, _| {
                    device::make_folders(path).map_err(|error| error.to_string())
                })
                .map_err(std::io::Error::other),
                true => device::make_folders(&folder.path),
                false => std::fs::create_dir_all(&folder.path),
            };
            let error = made.err()?;
            Some(format!("Cannot create {}:\n{error}", folder.path.shown()))
        });
        if let Some(focus) = made.into_iter().find_map(|folder| folder.focus) {
            self.edit_model(|nav| nav.reload_with_focus(side, focus));
        }
        if let Some(failed) = failed {
            self.warn(&failed);
        }
    }

    /// Shift+F4: makes an empty file and puts the cursor on it.
    fn new_file(&self, side: Side) {
        let nav = self.nav.try_borrow();
        let current = nav
            .ok()
            .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
        let Some(current) = current else {
            return self.warn("This panel shows no folder.");
        };
        let check = |typed: &str| match device::is_server(&current) {
            true => on_time(&current, typed, fileops::new_file),
            false => fileops::new_file(&current, typed),
        };
        let Some(file) = new_folder::ask_file(self.hwnd, &check) else {
            return;
        };
        let make = |path: &Path, _: &str| {
            let made = match device::is_on(path) {
                true => device::write(path, 0, None, &mut std::io::Cursor::new([0u8; 0])),
                false => std::fs::File::create_new(path).map(drop),
            };
            made.map_err(|error| error.to_string())
        };
        let made = match device::is_server(&file.path) {
            true => on_time(&file.path, "", make),
            false => make(&file.path, ""),
        };
        if let Err(error) = made {
            return self.warn(&format!("Cannot create {}:\n{error}", file.path.shown()));
        }
        if let Some(focus) = file.focus {
            self.edit_model(|nav| nav.reload_with_focus(side, focus));
        }
    }

    /// For transfers out of archives; `whole` when the sources are archives.
    fn unpacking(&self, whole: bool) -> FromArchive {
        let prefs = self.prefs.borrow();
        FromArchive {
            archives: self.archives.clone(),
            whole,
            ask_bytes: prefs.unpack_ask_gb.saturating_mul(1 << 30),
            ask_files: prefs.unpack_ask_files,
        }
    }

    /// Alt+F9: asks where to unpack the marked archives, the one under the
    /// cursor, or the one the panel is in.
    fn unpack_archives(&self, side: Side) {
        let asked = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let location = panel.location()?;
            let other = nav.panel(side.other());
            let other = other.location().filter(|_| !other.needs_reading());
            let (folder, names) = match self.archives.archive_of(location) {
                Some(archive) => {
                    let name = archive.file_name()?.to_owned();
                    (archive.parent()?.to_path_buf(), vec![name])
                }
                None => (location.to_path_buf(), panel.target_names()),
            };
            Some((
                Sources {
                    operation: Operation::Copy,
                    folder,
                    names,
                    incomplete: panel.incomplete(),
                    unpacking: Some(self.unpacking(true)),
                    packing: None,
                    count: Some(panel.target_count()),
                    folders: Vec::new(),
                },
                other.map(Path::to_path_buf),
            ))
        });
        let Some((sources, other)) = asked else {
            beep();
            return;
        };
        // The plan names those that are none.
        let any = |name: &OsString| {
            Path::new(name)
                .file_name()
                .is_some_and(ferrum_core::archive::is_archive_name)
        };
        if !sources.names.iter().any(any) {
            self.warn(
                "Put the cursor on an archive (ZIP, 7z, RAR or TAR), or mark some, to unpack.",
            );
            return;
        }
        let suggested = transfer::into_folder(other.as_deref().unwrap_or(&sources.folder));
        self.ask_transfer(sources, &suggested);
    }

    /// Alt+F5: asks for the archive to pack the marked files, or the cursor
    /// file, into.
    fn pack_files(&self, side: Side) {
        let asked = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let folder = panel.location()?.to_path_buf();
            let names = panel.target_names();
            let name = transfer::archive_name(&folder, &names);
            let other = nav.panel(side.other());
            let to = other.location().filter(|_| !other.needs_reading());
            let to = to.unwrap_or(&folder).join(&name).shown();
            let sources = Sources {
                operation: Operation::Copy,
                folder,
                names,
                incomplete: panel.incomplete(),
                unpacking: None,
                packing: Some(IntoArchive {
                    archives: self.archives.clone(),
                    name: Some(name),
                }),
                count: Some(panel.target_count()),
                folders: Vec::new(),
            };
            (!sources.names.is_empty()).then_some((sources, to))
        });
        match asked {
            Some((sources, to)) => self.ask_transfer(sources, &to),
            None => beep(),
        }
    }

    /// F5 and F6: asks where the marked files, or the cursor file, go. The
    /// other panel's folder is suggested.
    fn transfer(&self, side: Side, operation: Operation) {
        let Some((sources, other)) = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let packs = !panel.in_archive();
            let sources = Sources {
                operation,
                folder: panel.location()?.to_path_buf(),
                names: panel.target_names(),
                incomplete: panel.incomplete(),
                unpacking: panel.in_archive().then(|| self.unpacking(false)),
                packing: packs.then(|| IntoArchive {
                    archives: self.archives.clone(),
                    name: None,
                }),
                count: Some(panel.target_count()),
                folders: match nav.panel(side.other()) {
                    other if operation == Operation::Copy && packs && !other.in_archive() => {
                        other.marked_folders()
                    }
                    _ => Vec::new(),
                },
            };
            let other = nav.panel(side.other());
            let other = other
                .location()
                .filter(|place| match ferrum_core::archive::locate(place) {
                    Some((archive, _)) => {
                        packs
                            && archive
                                .file_name()
                                .is_some_and(ferrum_core::archive::can_change)
                    }
                    // Nothing goes straight from an archive to a device.
                    None => !other.in_archive() && (packs || !other.on_device()),
                })
                .map(Path::to_path_buf);
            (!sources.names.is_empty()).then_some((sources, other))
        }) else {
            beep();
            return;
        };
        let suggested = transfer::suggestion(&sources, other.as_deref());
        self.ask_transfer(sources, &suggested);
    }

    fn ask_transfer(&self, sources: Sources, suggested: &str) {
        if let Some(unpacking) = &sources.unpacking {
            let inside = self.archives.archive_of(&sources.folder);
            let mut names = sources.names.iter().map(OsString::as_os_str);
            let missing = match inside.as_ref().and_then(|archive| archive.file_name()) {
                Some(name) if !unpacking.whole => self.archives.needs_unrar(name),
                _ => names.any(|name| self.archives.needs_unrar(name)),
            };
            if missing {
                return self.warn(ferrum_core::archive::rar::NEEDS_UNRAR);
            }
        }
        let settings = self.prefs.borrow().copy.clone();
        if let Err(error) = transfer::ask(self.hwnd, &self.separator, sources, suggested, &settings)
        {
            self.warn(&format!("Cannot open the window:\n{}", error.message()));
        }
    }

    /// Files were dropped on a panel: asks as F5 or F6 would.
    fn on_dropped(&self, dropped: Dropped) {
        let Some((folder, names)) = plan::common_folder(&dropped.paths) else {
            self.warn(
                "These files cannot be copied together. Drop those of one drive at a time, and \
                 for a whole drive open it and choose its contents.",
            );
            return;
        };
        let sources = Sources {
            operation: dropped.operation,
            names,
            folder,
            incomplete: false,
            unpacking: None,
            packing: Some(IntoArchive {
                archives: self.archives.clone(),
                name: None,
            }),
            count: None,
            folders: Vec::new(),
        };
        self.ask_transfer(sources, &transfer::into_folder(&dropped.target));
    }

    /// Where a drop at a screen point goes: the folder row under it, or the
    /// panel's folder.
    fn drop_folder(&self, side: Side, mut at: POINT) -> Option<PathBuf> {
        let view = self.view(side);
        // SAFETY: converts a point for a live list.
        let _ = unsafe { ScreenToClient(view.list, &mut at) };
        let row = view.hit_row(at.x, at.y);
        let nav = self.nav.try_borrow().ok()?;
        let panel = nav.panel(side);
        let folder = panel.location()?;
        if panel.in_archive() {
            let (archive, _) = ferrum_core::archive::locate(folder)?;
            if !archive
                .file_name()
                .is_some_and(ferrum_core::archive::can_change)
            {
                return None;
            }
        }
        match row.and_then(|row| panel.row(row)) {
            Some(Row::Entry { entry, .. }) if entry.is_dir() => Some(folder.join(entry.path())),
            Some(Row::Parent) if panel.branch().is_none() => folder.parent().map(Path::to_path_buf),
            _ => Some(folder.to_path_buf()),
        }
    }

    /// Tells about jobs that a crash cut short. Nothing is continued; only
    /// their temporary files are deleted, and only on a yes.
    fn explain_interrupted(&self, jobs: Vec<Interrupted>) {
        for job in jobs {
            let renamed = job.renamed(&WindowsOps);
            let text = job.text(&renamed, crate::ui::format::date_time);
            // What is on a server can only be looked at when it is connected.
            if renamed.first().is_some_and(|one| !device::is_on(&one.to)) {
                self.offer_old_names(job, &text, &renamed);
                continue;
            }
            let question = transfer::temporary_question(&job);
            let delete = if question.is_empty() {
                self.warn(&text);
                false
            } else {
                self.confirm(&format!("{text}{question}"), Weight::Think)
            };
            let failed: String = job
                .dismiss(delete)
                .iter()
                .map(|(path, error)| format!("\n{}: {error}", path.shown()))
                .collect();
            if !failed.is_empty() {
                self.warn(&format!("Could not delete:{failed}"));
            }
        }
    }

    /// After a multi-rename that was cut short.
    fn offer_old_names(&self, job: Interrupted, text: &str, renamed: &[Renamed]) {
        let question = format!("{text}\n\nGive these items their old names back?");
        if self.confirm(&question, Weight::Think) {
            let root = renamed[0].from.parent().unwrap_or(Path::new(""));
            let outcome = rename_job::run(
                &Work::undo(renamed),
                &WindowsOps,
                transfer::records().as_deref(),
                root,
                &AtomicBool::new(false),
                &AtomicUsize::new(0),
            );
            if !outcome.is_clean() {
                // The record stays, so that this is asked again next time.
                self.warn(&outcome.text());
                return;
            }
        }
        job.dismiss(false);
    }

    /// A job ended: shows its result in the panels, or finishes exiting.
    fn on_transferred(&self, finished: Finished) {
        if self.closing.get() {
            if !transfer::running() {
                // SAFETY: destroys this thread's main window.
                let _ = unsafe { DestroyWindow(self.hwnd) };
            }
            return;
        }
        if let Some(left) = &finished.left {
            for side in [Side::Left, Side::Right] {
                self.edit_model(|nav| match nav.panel(side).location() {
                    Some(place) if place == finished.folder => {
                        nav.navigate(side, left.clone(), None)
                    }
                    _ => Effects::default(),
                });
            }
        }
        let focus = finished.renamed.as_deref();
        self.edit_model(|nav| nav.refresh_folder(&finished.folder, &finished.done, focus));
        if finished.target != finished.folder {
            self.edit_model(|nav| nav.refresh_folder(&finished.target, &[], None));
        }
        // Other folders of an archive that was written, and the one it is in.
        if let Some(archive) = self.archives.archive_of(&finished.target) {
            let shown = |side| {
                let nav = self.nav.try_borrow().ok()?;
                let place = nav.panel(side).location()?.to_path_buf();
                let same = self.archives.archive_of(&place).as_ref() == Some(&archive);
                (place != finished.target && (same || archive.parent() == Some(&place)))
                    .then_some(place)
            };
            for place in [Side::Left, Side::Right].into_iter().filter_map(shown) {
                self.edit_model(|nav| nav.refresh_folder(&place, &[], None));
            }
        }
        // A rename adds nothing but the new name.
        let added = finished
            .renamed
            .is_none()
            .then_some(finished.target.as_path());
        self.edit_model(|nav| {
            nav.refresh_branches(
                &finished.folder,
                &finished.names,
                &finished.done,
                added,
                focus,
            )
        });
    }

    /// Closing with a job running asks, then waits for it to stop cleanly.
    /// Returns true when the window may go now.
    fn may_close(&self) -> bool {
        if !transfer::running() {
            return true;
        }
        let stop = self.confirm(
            "Files are still being copied or moved. Stop and exit?\n\nWhat is finished stays.",
            Weight::Careful,
        );
        if stop && !transfer::running() {
            return true;
        }
        if stop {
            self.closing.set(true);
            transfer::cancel_all();
        }
        false
    }

    /// Checks a typed new name. `None` when the name did not change.
    fn check_rename(&self, typed: &str) -> std::result::Result<Option<(Sources, PathBuf)>, String> {
        let Some((folder, name)) = self.renaming.borrow().clone() else {
            return Ok(None);
        };
        let typed = typed.trim();
        if typed.is_empty() {
            return Err("Type a new name.".to_owned());
        }
        if name == typed {
            return Ok(None);
        }
        if typed.contains(['\\', '/']) || matches!(typed, "." | "..") {
            return Err("Type a name only. To move somewhere else, use Move.".to_owned());
        }
        let on_server = device::is_server(&folder);
        let typed = match on_server {
            true => &servers::typed_name(typed)?,
            false => typed,
        };
        if name == typed {
            return Ok(None);
        }
        if !on_server && let Some(problem) = fileops::name_problem(typed) {
            return Err(problem);
        }
        let to = folder.join(typed);
        let recase = !on_server && typed.to_lowercase() == name.to_string_lossy().to_lowercase();
        let there = || match device::is_on(&to) {
            // Unsure is no: the rename itself replaces nothing.
            true if on_server => {
                on_time(&to, "", |to, _| Ok(matches!(device::stat(to), Ok(Some(_)))))
                    .unwrap_or(false)
            }
            true => device::exists(&to),
            false => std::fs::symlink_metadata(&to).is_ok(),
        };
        if !recase && there() {
            return Err(format!("{typed} already exists."));
        }
        let sources = Sources {
            operation: Operation::Move,
            folder,
            names: vec![name],
            incomplete: false,
            unpacking: None,
            packing: None,
            count: None,
            folders: Vec::new(),
        };
        Ok(Some((sources, to)))
    }

    /// F8 and Shift+F8: deletes the marked files, or the cursor file, after
    /// asking. Recycling stops for a decision when the bin cannot take an
    /// item (see `shell_ops`).
    fn delete_targets(&self, side: Side, mode: DeleteMode) {
        let (folder, names, incomplete) = match self.nav.try_borrow() {
            Ok(nav) => {
                let panel = nav.panel(side);
                (
                    panel.location().map(Path::to_path_buf),
                    panel.target_names(),
                    panel.incomplete(),
                )
            }
            Err(_) => return,
        };
        let Some(folder) = folder.filter(|_| !names.is_empty()) else {
            // SAFETY: plays the system warning sound.
            let _ = unsafe { MessageBeep(MB_ICONWARNING) };
            return;
        };
        let mut what = fileops::describe(&names);
        if incomplete {
            what.push_str(transfer::INCOMPLETE);
        }
        if let Some((archive, _)) = ferrum_core::archive::locate(&folder) {
            return self.delete_in_archive(&archive, folder, names, &what);
        }
        if device::is_on(&folder) {
            return self.delete_on_device(side, folder, names, &what);
        }
        if device::is_kept(&folder) {
            let question = "Windows lets only Explorer delete files on a linked phone.\n\n\
                            Show the files in Explorer, selected, to delete them there?";
            if self.confirm(question, Weight::Plain) {
                let target = self.hwnd.0 as usize;
                // Explorer may take a while to answer.
                drop(std::thread::Builder::new().spawn(move || {
                    if let Err(error) = shell_items::show_in_explorer(&folder, &names) {
                        let why = error.message();
                        post_error(target, format!("Explorer did not show the files:\n{why}"));
                    }
                }));
            }
            return;
        }
        let asked = match mode {
            DeleteMode::Recycle => self.confirm(
                &format!("Move to the Recycle Bin?\n\n{what}"),
                Weight::Think,
            ),
            DeleteMode::Permanent => self.confirm(
                &format!("Delete permanently? This cannot be undone.\n\n{what}"),
                Weight::Final,
            ),
        };
        if !asked {
            return;
        }
        let paths = names.iter().map(|name| folder.join(name)).collect();
        let target = self.hwnd.0 as usize;
        let stop = Arc::new(AtomicBool::new(false));
        self.deleting.borrow_mut().push((stop.clone(), side));
        // Most are done before there is anything to tell.
        let (began, told) = (std::time::Instant::now(), AtomicU32::new(u32::MAX));
        let tell = move |percent: u32| {
            if began.elapsed().as_millis() < 500 || told.swap(percent, Ordering::Relaxed) == percent
            {
                return;
            }
            // SAFETY: carries no pointers.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_DELETING,
                    WPARAM(percent as usize),
                    LPARAM(0),
                )
            };
        };
        let watch = Watch {
            stop: stop.clone(),
            tell: Some(Box::new(tell)),
        };
        shell_ops::delete(self.hwnd, paths, mode, watch, move |outcome| {
            // Tells the window that this one has ended.
            stop.store(true, Ordering::Relaxed);
            let raw = Box::into_raw(Box::new((folder, names)));
            // SAFETY: on success the main window takes ownership of the box;
            // on failure it is reclaimed here.
            unsafe {
                let main = Some(HWND(target as *mut _));
                if PostMessageW(main, WM_APP_DELETED, WPARAM(0), LPARAM(raw as isize)).is_err() {
                    drop(Box::from_raw(raw));
                }
            }
            if let Outcome::Failed(message) = outcome {
                post_error(target, message);
            }
        });
    }

    /// The same on a device, which has no Recycle Bin.
    fn delete_on_device(&self, side: Side, folder: PathBuf, names: Vec<OsString>, what: &str) {
        let place = match device::is_server(&folder) {
            true => {
                let name = device::name_of(&folder).unwrap_or_default();
                let who = if device::is_as_root(&folder) {
                    " as root"
                } else {
                    ""
                };
                format!("{} {name}{who}", device::word(&folder))
            }
            false => "device".to_owned(),
        };
        let question = format!("Delete from the {place}? This cannot be undone.\n\n{what}");
        if !self.confirm(&question, Weight::Final) {
            return;
        }
        let work = |path: &Path, go_on: &mut device::GoOn| match device::delete(path, go_on) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            done => done,
        };
        self.work_there(side, folder, names, ["Deleting", "Not deleted"], work);
    }

    /// Does something with items on a device or a server, on a thread. Esc
    /// stops. `words` say what is done, and what was not if something failed.
    fn work_there(
        &self,
        side: Side,
        folder: PathBuf,
        names: Vec<OsString>,
        words: [&'static str; 2],
        work: impl Fn(&Path, &mut device::GoOn) -> std::io::Result<device::Failed> + Send + 'static,
    ) {
        let [doing, not_done] = words;
        self.view(side)
            .show_message(&format!("{doing}\u{2026} (Esc stops)"));
        let stop = Arc::new(AtomicBool::new(false));
        self.deleting.borrow_mut().push((stop.clone(), side));
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("work-there".to_owned())
            .spawn(move || {
                let mut failed = Vec::new();
                let (mut before, mut told) = (0, Instant::now());
                for name in &names {
                    let mut last = 0;
                    let done = work(&folder.join(name), &mut |count| {
                        last = count;
                        if told.elapsed() >= Duration::from_millis(300) {
                            told = Instant::now();
                            // SAFETY: carries no pointers.
                            let _ = unsafe {
                                PostMessageW(
                                    Some(HWND(target as *mut _)),
                                    WM_APP_DELETING,
                                    WPARAM((before + count) as usize),
                                    LPARAM(1),
                                )
                            };
                        }
                        !stop.load(Ordering::Relaxed)
                    });
                    before += last.max(1);
                    match done {
                        Ok(more) => failed.extend(more),
                        Err(_) if stop.load(Ordering::Relaxed) => break,
                        Err(error) => {
                            let gone = ferrum_core::remote::sftp::carry::is_lost(&error);
                            failed.push((folder.join(name), error));
                            // The others would not fare better.
                            if gone {
                                break;
                            }
                        }
                    }
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
                // Tells the window that this one has ended.
                stop.store(true, Ordering::Relaxed);
                let failed: Vec<String> = failed
                    .iter()
                    .map(|(path, error)| {
                        let path = path.strip_prefix(&folder).unwrap_or(path);
                        format!("{}: {error}", path.shown())
                    })
                    .collect();
                let raw = Box::into_raw(Box::new((folder, names)));
                // SAFETY: on success the main window takes ownership of the
                // box; on failure it is reclaimed here.
                unsafe {
                    let main = Some(HWND(target as *mut _));
                    if PostMessageW(main, WM_APP_DELETED, WPARAM(0), LPARAM(raw as isize)).is_err()
                    {
                        drop(Box::from_raw(raw));
                    }
                }
                if !failed.is_empty() {
                    let more = failed.len().saturating_sub(10);
                    let mut lines = failed[..failed.len() - more].join("\n");
                    if more > 0 {
                        lines.push_str(&format!("\nand {more} more"));
                    }
                    post_error(target, format!("{not_done}:\n{lines}"));
                }
            });
        if let Err(error) = started {
            self.stop_deleting(false);
            self.restore_status(side);
            self.warn(&format!("{not_done}:\n{error}"));
        }
    }

    /// Alt+Enter: the properties of the marked files, in Windows' own window or
    /// for a server in ours.
    fn show_properties(&self, side: Side) {
        let chosen = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let entries = panel.target_entries();
            let rights: Vec<_> = entries.iter().filter_map(|e| e.rights().cloned()).collect();
            // A link to a folder is not gone into.
            let is_folder = |e: &&Entry| e.is_dir() && !e.attributes().reparse_point;
            let folders = entries.iter().any(is_folder);
            let folder = panel.location()?.to_path_buf();
            let files = entries.iter().filter(|entry| !entry.is_dir());
            let bytes: u64 = files.clone().map(|entry| entry.size()).sum();
            let exact = text::group_digits(bytes, &self.separator);
            let size = match (files.count(), entries.len()) {
                (0, 1) => "Folder".to_owned(),
                (_, 1) => format!("{} ({exact} bytes)", text::human_bytes(bytes)),
                (files, all) => format!(
                    "{} in {files} of {all} items, without what is in folders",
                    text::human_bytes(bytes)
                ),
            };
            let date = match &entries[..] {
                [entry] => entry.modified().map(crate::ui::format::date_time),
                _ => None,
            };
            let about = (size, date.unwrap_or_default());
            Some((folder, panel.target_names(), rights, folders, about))
        });
        let Some((folder, names, rights, folders, (size, modified))) =
            chosen.filter(|c| !c.1.is_empty())
        else {
            return beep();
        };
        if !device::is_on(&folder) {
            if let Err(error) = shell_items::properties(self.hwnd, &folder, &names) {
                self.warn(&format!(
                    "Windows cannot show the properties:\n{}",
                    error.message()
                ));
            }
            return;
        }
        if rights.len() != names.len() {
            return self.warn("This server does not tell permissions.");
        }
        let what = match &names[..] {
            [name] => device::shown_below(&name.to_string_lossy()),
            names => format!("{} items", names.len()),
        };
        let location = String::from_utf8_lossy(&ferrum_core::remote::servers::remote_path(&folder))
            .into_owned();
        let about = properties::About {
            what: &what,
            location: &location,
            size: &size,
            modified: &modified,
            rights: &rights,
            folders,
            folder: &folder,
        };
        let Some((modes, below)) = properties::open(self.hwnd, &about) else {
            return;
        };
        let work =
            move |path: &Path, go_on: &mut device::GoOn| device::permit(path, modes, below, go_on);
        let not_done = match modes.has_owner() && !device::is_as_root(&folder) {
            true => {
                "Not everything was changed. Usually only root may give files to another user: \
                 Remote > Work as root opens this folder as root"
            }
            false => "Not everything was changed",
        };
        let words = ["Changing properties", not_done];
        self.work_there(side, folder, names, words, work);
    }

    /// Alt+F3 on a server: opens a copy in the editor from the settings, which
    /// goes back whenever it was saved.
    fn edit_copy(&self, side: Side, path: PathBuf) {
        if let Some(copy) = edited::copy_of(&path) {
            return self.edit_path(&copy);
        }
        let known = edited::known(&path);
        self.fetch(side, path, move |path, cancel| {
            edited::fetch(path, known, cancel).map(Member::Outside)
        });
    }

    /// The same in an archive, where the Recycle Bin is no help.
    fn delete_in_archive(&self, archive: &Path, folder: PathBuf, names: Vec<OsString>, what: &str) {
        let name = archive.file_name().unwrap_or_default();
        use ferrum_core::archive::Format;
        match Format::of(name) {
            Some(Format::Zip) => {}
            Some(Format::Rar) if self.archives.rar().is_some() => {}
            Some(Format::Rar) => return self.warn(transfer::NEEDS_RAR),
            _ => return self.warn("Files can only be deleted from ZIP and RAR archives."),
        }
        let question = format!(
            "Delete from the archive {}? This cannot be undone.\n\n{what}",
            name.to_string_lossy()
        );
        if !self.confirm(&question, Weight::Final) {
            return;
        }
        let started = transfer::delete(
            self.hwnd,
            &self.separator,
            folder,
            names,
            self.archives.clone(),
        );
        if let Err(error) = started {
            self.warn(&format!("Cannot delete:\n{}", error.message()));
        }
    }

    /// Opens `path` in the editor from the settings.
    fn edit_path(&self, path: &Path) {
        let (program, params) = editor_command(&self.prefs.borrow().editor, path);
        let target = self.hwnd.0 as usize;
        let directory = path.parent().map(Path::to_path_buf);
        shell::launch(program, params, directory, move |message| {
            post_error(target, message)
        });
    }

    /// Maps a key in a panel list to a command. Returns false when unhandled.
    fn on_key(&self, side: Side, key: VIRTUAL_KEY) -> bool {
        let chord = pressed(key);
        let action = self
            .keymap
            .try_borrow()
            .ok()
            .and_then(|map| map.action(chord));
        if let Some(action) = action {
            return self.run_action(side, action);
        }
        if chord.ctrl || chord.shift || chord.alt {
            return false;
        }
        // Fixed keys: list navigation, and Esc to drop a quick filter.
        let page = self.view(side).page_rows();
        let command = match key {
            VK_UP => Command::CursorUp,
            VK_DOWN => Command::CursorDown,
            VK_PRIOR => Command::PageUp(page),
            VK_NEXT => Command::PageDown(page),
            VK_HOME => Command::Home,
            VK_END => Command::End,
            VK_ESCAPE => {
                if self.stop_unpacking() || self.stop_comparing() || self.stop_deleting(true) {
                    return true;
                }
                self.execute(Command::Activate(side));
                let mut stopped = false;
                self.edit_model(|nav| {
                    let effects = nav.stop_scan();
                    stopped = effects.is_some();
                    effects.unwrap_or_default()
                });
                if stopped {
                    return true;
                }
                let filtered = self
                    .nav
                    .try_borrow()
                    .is_ok_and(|nav| nav.panel(side).filter().is_some());
                if !filtered {
                    return false;
                }
                self.edit_model(Navigator::drop_filter);
                return true;
            }
            _ => return false,
        };
        self.execute(Command::Activate(side));
        self.execute(command);
        true
    }

    /// Runs an action for a panel, from a shortcut, the menu or the
    /// function-key bar. Returns false when it did nothing.
    fn run_action(&self, side: Side, action: Action) -> bool {
        use Action as A;
        // The menu refuses by itself, also for the right mouse button.
        if action != A::ContextMenu && self.refused_in_archive(side, action) {
            return true;
        }
        let command = match action {
            A::Open => Command::Open,
            A::GoParent => Command::GoParent,
            A::SwitchPanel => {
                let quick = self.quick.borrow().as_ref().map(|quick| quick.hwnd);
                let Some(quick) = quick else {
                    self.execute(Command::Activate(side));
                    self.execute(Command::SwitchPanel);
                    return true;
                };
                // To the quick view and back.
                let next = if quick_has_focus(quick) {
                    self.view(side).list
                } else {
                    quick
                };
                // SAFETY: focuses a live window of this thread.
                let _ = unsafe { SetFocus(Some(next)) };
                return true;
            }
            A::QuickView => {
                self.toggle_quick(side);
                return true;
            }
            A::ToggleMark => Command::ToggleMarkAndAdvance,
            A::MarkAll => Command::MarkAll,
            A::UnmarkAll => Command::UnmarkAll,
            A::Unsorted => Command::SortBy(SortKey::Unsorted),
            A::ReverseSort => Command::ReverseSort,
            A::MarkSameExtension
            | A::SaveMarks
            | A::RestoreMarks
            | A::SaveMarksToFile
            | A::LoadMarksFromFile
            | A::ShowAll
            | A::ShowPrograms
            | A::ShowMarked => {
                self.execute(Command::Activate(side));
                self.mark_action(side, action);
                return true;
            }
            A::CopyNames | A::CopyPaths | A::CopyDetails | A::CopyPathDetails => {
                self.copy_names(
                    side,
                    matches!(action, A::CopyPaths | A::CopyPathDetails),
                    matches!(action, A::CopyDetails | A::CopyPathDetails),
                );
                return true;
            }
            A::MarkAndSize => {
                self.size_folder(side);
                Command::ToggleMarkAndAdvance
            }
            A::Refresh => Command::Refresh,
            A::SortByName => Command::SortBy(SortKey::Name),
            A::SortByExtension => Command::SortBy(SortKey::Extension),
            A::SortByModified => Command::SortBy(SortKey::Modified),
            A::SortBySize => Command::SortBy(SortKey::Size),
            A::HistoryBack => Command::HistoryBack(1),
            A::HistoryForward => Command::HistoryForward(1),
            A::InvertMarks => Command::InvertMarks {
                include_folders: false,
            },
            A::InvertMarksAll => Command::InvertMarks {
                include_folders: true,
            },
            A::NewTab => Command::NewTab,
            A::DuplicateTab
            | A::RenameTab
            | A::LockTab
            | A::LockTabLoosely
            | A::CopyTab
            | A::MoveTabLeft
            | A::MoveTabRight
            | A::SaveTabs
            | A::SaveTabsBoth
            | A::LoadTabs
            | A::ReplaceTabs
            | A::CloseTab
            | A::CloseAllTabs
            | A::CloseDuplicateTabs
            | A::TabList
            | A::BackgroundTransfers => {
                self.execute(Command::Activate(side));
                let index = self.nav.try_borrow().map_or(0, |nav| nav.tabs(side).1);
                self.tab_action(side, index, action);
                return true;
            }
            A::NextTab => Command::NextTab,
            A::PreviousTab => Command::PreviousTab,
            A::HistoryList => {
                self.show_history_menu(side);
                return true;
            }
            A::QuickFilter => {
                self.open_prompt(side, PromptKind::Filter);
                return true;
            }
            A::EditPath => {
                self.open_prompt(side, PromptKind::Path);
                return true;
            }
            A::MarkByMask => {
                self.open_prompt(side, PromptKind::Mark);
                return true;
            }
            A::UnmarkByMask => {
                self.open_prompt(side, PromptKind::Unmark);
                return true;
            }
            A::DriveLeft => {
                self.show_drive_menu(Side::Left);
                return true;
            }
            A::DriveRight => {
                self.show_drive_menu(Side::Right);
                return true;
            }
            A::SendCommand => {
                self.send_command(side);
                return true;
            }
            A::Containers => {
                // Those of the server that the panel shows.
                let nav = self.nav.try_borrow();
                let server = nav.ok().and_then(|nav| match nav.panel(side).location()? {
                    here if device::is_container(here) => containers::parts(here).1,
                    here if device::is_ssh(here) => device::name_of(here),
                    _ => None,
                });
                if let Some(name) = containers_window::open(self.hwnd, server.as_deref()) {
                    let folder = name.clone();
                    self.connect(side, name, move || containers::connect(&folder));
                }
                return true;
            }
            A::AsRoot => {
                self.work_as_root(side);
                return true;
            }
            A::NewConnection | A::Connections => {
                self.show_connections(side, action == A::NewConnection);
                return true;
            }
            A::Terminal => {
                self.open_terminal(side);
                return true;
            }
            A::Exit => {
                // SAFETY: posts to the live main window.
                let _ = unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                return true;
            }
            A::View => {
                self.view_file(side);
                return true;
            }
            A::Edit | A::EditExternally => {
                self.edit_file(side, action == A::EditExternally);
                return true;
            }
            A::Permissions => {
                self.show_properties(side);
                return true;
            }
            A::ContextMenu => {
                self.show_context_menu(side, None);
                return true;
            }
            A::FindFiles => {
                let folder = self
                    .nav
                    .try_borrow()
                    .ok()
                    .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
                find::open(folder.as_deref(), &self.separator, self.hwnd);
                return true;
            }
            A::NewFolder => {
                self.new_folder(side);
                return true;
            }
            A::NewFile => {
                self.new_file(side);
                return true;
            }
            A::CopyServerPath => {
                let chosen = self.nav.try_borrow().ok().and_then(|nav| {
                    let panel = nav.panel(side);
                    Some((panel.location()?.to_path_buf(), panel.target_names()))
                });
                match chosen.filter(|(folder, _)| device::is_server(folder)) {
                    Some((folder, names)) => self.copy_server_paths(side, &folder, &names),
                    None => self.warn("This panel does not show a server."),
                }
                return true;
            }
            A::Disconnect => {
                let places = connected::all();
                if places.is_empty() {
                    self.warn("There is no connection to a server or container.");
                    return true;
                }
                let nav = self.nav.try_borrow();
                let here = nav
                    .ok()
                    .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
                self.disconnect(connected::choose(self.hwnd, &places, here.as_deref()));
                return true;
            }
            A::Delete => {
                self.delete_targets(side, DeleteMode::Recycle);
                return true;
            }
            A::DeletePermanently => {
                self.delete_targets(side, DeleteMode::Permanent);
                return true;
            }
            A::Pack => {
                self.pack_files(side);
                return true;
            }
            A::Compare | A::CompareContents | A::CompareHideSame => {
                let hide_same = action == A::CompareHideSame;
                self.compare_panels(side, action == A::CompareContents, hide_same);
                return true;
            }
            A::Settings => {
                self.show_settings();
                return true;
            }
            A::Synchronize => {
                let start = self.nav.try_borrow().ok().map(|nav| {
                    let prefs = self.prefs.borrow();
                    sync_window::Start {
                        folders: [Side::Left, Side::Right].map(|side| {
                            let location = nav.panel(side).location();
                            location.map(Path::to_path_buf).unwrap_or_default()
                        }),
                        marked: [Side::Left, Side::Right]
                            .into_iter()
                            .flat_map(|side| nav.panel(side).marked_in_folder())
                            .collect(),
                        tolerance: Duration::from_secs(prefs.compare_seconds),
                        separator: &self.separator,
                        masks: prefs.sync_masks.clone(),
                        memory: self.settings.borrow().folder().join("sync"),
                        archives: self.archives.clone(),
                    }
                });
                if let Some(start) = start {
                    sync_window::open(start, self.hwnd);
                }
                return true;
            }
            A::Unpack => {
                self.unpack_archives(side);
                return true;
            }
            A::Copy => {
                self.transfer(side, Operation::Copy);
                return true;
            }
            A::Move => {
                self.transfer(side, Operation::Move);
                return true;
            }
            A::BranchView => {
                self.execute(Command::Activate(side));
                let options = self.branch_options();
                self.edit_model(|nav| nav.toggle_branch(options));
                return true;
            }
            A::BranchOptions => {
                self.open_prompt(side, PromptKind::Branch);
                return true;
            }
            A::MultiRename => {
                let asked = self.nav.try_borrow().ok().and_then(|nav| {
                    let panel = nav.panel(side);
                    Some((panel.location()?.to_path_buf(), panel.rename_items()))
                });
                match asked {
                    Some((root, items)) if !items.is_empty() => {
                        let (presets, typed) = {
                            let prefs = self.prefs.borrow();
                            (prefs.rename_presets.clone(), prefs.rename_typed.clone())
                        };
                        multi_rename::open(
                            self.hwnd,
                            &self.separator,
                            root,
                            items,
                            (presets, typed),
                        );
                    }
                    _ => beep(),
                }
                return true;
            }
            A::Rename => {
                self.open_prompt(side, PromptKind::Rename);
                return true;
            }
        };
        self.execute(Command::Activate(side));
        self.execute(command);
        true
    }

    /// Marks and filters that say in the status line what came of them.
    fn mark_action(&self, side: Side, action: Action) {
        use Action as A;
        let count = |count: usize, what: &str| {
            let digits = text::group_digits(count as u64, &self.separator);
            let one = if count == 1 { "item" } else { "items" };
            format!("{digits} {one} {what}")
        };
        let marked = || {
            let nav = self.nav.try_borrow();
            nav.map(|nav| nav.panel(side).marked_keys())
                .unwrap_or_default()
        };
        let say = |text: &str| self.view(side).show_message(text);
        match action {
            A::MarkSameExtension => {
                let mut on_file = false;
                self.edit_model(|nav| {
                    let effects = nav.mark_same_extension();
                    on_file = effects.is_some();
                    effects.unwrap_or_default()
                });
                if !on_file {
                    beep();
                }
            }
            A::ShowAll => self.edit_model(Navigator::drop_filter),
            A::ShowPrograms => self.edit_model(|nav| nav.show_only(Some(Filter::programs()))),
            A::RestoreMarks => {
                if !self.nav.try_borrow().is_ok_and(|nav| nav.has_saved_marks()) {
                    return say("There are no marks to restore.");
                }
                self.execute(Command::RestoreMarks);
                say(&count(marked().len(), "marked again"));
            }
            A::LoadMarksFromFile => self.load_marks(side),
            _ => {
                let keys = marked();
                if keys.is_empty() {
                    return say("Nothing is marked.");
                }
                match action {
                    A::ShowMarked => {
                        self.edit_model(|nav| nav.show_only(Some(Filter::only(keys))));
                    }
                    A::SaveMarks => {
                        self.execute(Command::SaveMarks);
                        say(&count(keys.len(), "saved. Restore marks brings them back."));
                    }
                    _ => self.save_marks(side),
                }
            }
        }
    }

    /// The marked items as a text file, one on each line, folders with a
    /// backslash.
    fn save_marks(&self, side: Side) {
        let lines: String = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            let entries = nav.panel(side).targets().into_iter();
            entries
                .map(|entry| format!("{}\r\n", listed(entry, &entry.path())))
                .collect()
        };
        let Some(path) = file_dialog::ask_marks_file(self.hwnd, true) else {
            return;
        };
        // The mark at the start tells other programs that it is UTF-8.
        if let Err(error) = std::fs::write(&path, format!("\u{FEFF}{lines}")) {
            self.warn(&format!("Cannot save the marks:\n{error}"));
        }
    }

    fn load_marks(&self, side: Side) {
        let Some(path) = file_dialog::ask_marks_file(self.hwnd, false) else {
            return;
        };
        let lines = std::fs::read(&path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| ferrum_core::jobs::rename::read_lines(&bytes));
        let lines = match lines {
            Ok(lines) => lines,
            Err(error) => return self.warn(&format!("Cannot load the marks:\n{error}")),
        };
        let mut missing = 0;
        self.edit_model(|nav| {
            let (effects, not_shown) = nav.mark_listed(&lines);
            missing = not_shown;
            effects
        });
        if missing > 0 {
            let digits = text::group_digits(missing as u64, &self.separator);
            let message = format!("Not in this panel, so not marked: {digits} of the file");
            self.view(side).show_message(&message);
        }
    }

    /// Puts the marked items, or the one under the cursor, on the clipboard.
    fn copy_names(&self, side: Side, with_path: bool, with_details: bool) {
        let lines: Vec<String> = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            let panel = nav.panel(side);
            let root = panel.location().unwrap_or(Path::new(""));
            let entries = panel.targets().into_iter();
            entries
                .map(|entry| {
                    let line = if with_path {
                        listed(entry, &root.join(entry.path()))
                    } else {
                        listed(entry, Path::new(entry.name()))
                    };
                    if !with_details {
                        return line;
                    }
                    let size = match entry.has_size() {
                        true => entry.size().to_string(),
                        false => String::new(),
                    };
                    let date = entry.modified().map(crate::ui::format::date_time);
                    let letters = entry.attributes_text();
                    format!("{line}\t{size}\t{}\t{letters}", date.unwrap_or_default())
                })
                .collect()
        };
        if lines.is_empty() {
            beep();
            return;
        }
        let message = match clipboard::set_text(self.hwnd, &lines.join("\r\n")) {
            Ok(()) if lines.len() == 1 => "1 name is on the clipboard.".to_owned(),
            Ok(()) => {
                let digits = text::group_digits(lines.len() as u64, &self.separator);
                format!("{digits} names are on the clipboard.")
            }
            Err(error) => {
                return self.warn(&format!("Cannot use the clipboard:\n{}", error.message()));
            }
        };
        self.view(side).show_message(&message);
    }

    /// Adds up what is in the folder under the cursor, on a thread.
    fn size_folder(&self, side: Side) {
        let Ok(nav) = self.nav.try_borrow() else {
            return;
        };
        let request = nav.panel(side).request();
        let folder = nav.panel(side).folder_to_size();
        let shown = [Side::Left, Side::Right].map(|side| nav.panel(side).request());
        drop(nav);
        let Some((key, path)) = folder else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let mut sizing = self.sizing.borrow_mut();
        // Of folders that are not shown any more nobody wants to know.
        sizing.retain(|(side, request, cancel)| {
            let wanted = shown[side.index()] == *request && Arc::strong_count(cancel) > 1;
            if !wanted {
                cancel.store(true, Ordering::Relaxed);
            }
            wanted
        });
        sizing.push((side, request, cancel.clone()));
        drop(sizing);
        let counted = key.clone();
        let (archives, target) = (self.archives.clone(), self.hwnd.0 as usize);
        // Without a thread it stays a folder without a size.
        let started = std::thread::Builder::new()
            .name("folder-size".to_owned())
            .spawn(move || {
                let go_on = &mut |_: &Contents| !cancel.load(Ordering::Relaxed);
                let Some(found) = branch::contents(&*archives, &path, 0, go_on) else {
                    return;
                };
                let raw = Box::into_raw(Box::new((side, request, key, found.bytes)));
                // SAFETY: on success the window takes ownership of the box; on
                // failure it is reclaimed here.
                unsafe {
                    let lparam = LPARAM(raw as isize);
                    let target = Some(HWND(target as *mut _));
                    if PostMessageW(target, WM_APP_SIZED, WPARAM(0), lparam).is_err() {
                        drop(Box::from_raw(raw));
                    }
                }
            });
        if started.is_ok() {
            self.edit_model(|nav| nav.count_folder(side, &counted));
        }
    }

    /// Runs a model call that is not a plain `Command` and applies its
    /// effects.
    fn edit_model(&self, call: impl FnOnce(&mut Navigator) -> Effects) {
        let Ok(mut nav) = self.nav.try_borrow_mut() else {
            return;
        };
        let effects = call(&mut nav);
        drop(nav);
        self.apply(effects);
    }

    /// Type-ahead: printable characters typed within a second of each other
    /// form a prefix; repeating one letter cycles through its matches.
    fn on_char(&self, side: Side, ch: char) {
        let (prefix, next) = {
            let mut typed = self.type_ahead.borrow_mut();
            if typed.at.is_none_or(|at| at.elapsed() > TYPE_AHEAD_RESET) {
                typed.text.clear();
            }
            typed.text.extend(ch.to_lowercase());
            typed.at = Some(Instant::now());
            let mut chars = typed.text.chars();
            let first = chars.next().unwrap_or(ch);
            let repeated = typed.text.chars().count() > 1 && chars.all(|c| c == first);
            if repeated {
                (first.to_string(), true)
            } else {
                (typed.text.clone(), false)
            }
        };
        self.execute(Command::Activate(side));
        self.edit_model(|nav| nav.jump_to_prefix(&prefix, next));
    }

    fn open_prompt(&self, side: Side, kind: PromptKind) {
        // Only one prompt at a time: close the other one as if focus left it.
        if let Some((_, open)) = self.prompt.get() {
            self.close_prompt(open == PromptKind::Filter, false);
        }
        self.execute(Command::Activate(side));
        if kind == PromptKind::Rename {
            let item = self.nav.try_borrow().ok().and_then(|nav| {
                let panel = nav.panel(side);
                // In a branch view the file has a folder of its own.
                let path = panel.location()?.join(panel.cursor_name()?);
                Some((
                    path.parent()?.to_path_buf(),
                    path.file_name()?.to_os_string(),
                ))
            });
            if item.is_none() {
                beep();
                return;
            }
            *self.renaming.borrow_mut() = item;
        }
        let current = |f: &dyn Fn(&Panel) -> Option<String>| {
            self.nav
                .try_borrow()
                .ok()
                .and_then(|nav| f(nav.panel(side)))
                .unwrap_or_default()
        };
        let view = self.view(side);
        self.prompt.set(Some((side, kind)));
        match kind {
            PromptKind::Path => {
                view.show_path_edit(&current(&|panel| panel.location().map(|p| p.shown())))
            }
            PromptKind::Filter => view.show_prompt(
                "Filter:",
                &current(&|panel| {
                    let typed = panel.filter().filter(|filter| filter.is_typed())?;
                    Some(typed.text().to_owned())
                }),
            ),
            PromptKind::Branch => {
                view.show_prompt("Levels|skip:", &self.prefs.borrow().branch);
            }
            PromptKind::TabName => {
                let index = self.naming.get();
                let name = self.nav.try_borrow().ok().and_then(|nav| {
                    let folder = nav.tab_location(side, index)?;
                    let folder = folder.file_name().unwrap_or(folder.as_os_str());
                    let given = nav.tab_tag(side, index).name;
                    Some(given.unwrap_or_else(|| folder.to_string_lossy().into_owned()))
                });
                view.show_prompt("Tab name:", &name.unwrap_or_default());
            }
            PromptKind::Mark => view.show_prompt("Mark:", &self.last_mask.borrow()),
            PromptKind::Unmark => view.show_prompt("Unmark:", &self.last_mask.borrow()),
            PromptKind::Rename => {
                let item = self.renaming.borrow().clone();
                if let Some((folder, name)) = item {
                    view.show_prompt("Rename:", &name.to_string_lossy());
                    let path = folder.join(&name);
                    let is_folder = match device::is_on(&path) {
                        // The panel knows it, without asking the server.
                        true if device::is_server(&path) => {
                            let nav = self.nav.try_borrow();
                            nav.is_ok_and(|nav| {
                                let panel = nav.panel(side);
                                let row = panel.row(panel.cursor());
                                matches!(row, Some(Row::Entry { entry, .. }) if entry.is_dir())
                            })
                        }
                        true => matches!(device::stat(&path), Ok(Some(entry)) if entry.is_dir()),
                        false => path.is_dir(),
                    };
                    if !is_folder {
                        // Typing replaces the name and keeps the extension.
                        let stem = Path::new(&name).file_stem().unwrap_or(&name);
                        view.select_prompt(stem.encode_wide().count());
                    }
                }
            }
        }
    }

    /// Closes the open prompt. A filter applies as it is typed, so accepting
    /// keeps it and cancelling removes it; a mask applies on accept only; a
    /// path that does not exist keeps the edit open.
    /// `restore_focus` is false while focus is already moving elsewhere.
    fn close_prompt(&self, accept: bool, restore_focus: bool) {
        let Some((side, kind)) = self.prompt.get() else {
            return;
        };
        let view = self.view(side);
        let mut go_to = None;
        if kind == PromptKind::Path && accept {
            match self.resolve_typed_path(side, &view.path_text()) {
                Some(target) => go_to = Some(target),
                None if restore_focus => {
                    // Not found: say so and let the user correct it.
                    // SAFETY: plays the default system sound.
                    let _ = unsafe { MessageBeep(MB_ICONWARNING) };
                    return;
                }
                None => {}
            }
        }
        let mut rename = None;
        if kind == PromptKind::Rename && accept {
            match self.check_rename(&view.prompt_text()) {
                Ok(checked) => rename = checked,
                Err(message) if restore_focus => {
                    self.prompt_held.set(true);
                    self.warn(&message);
                    self.prompt_held.set(false);
                    // SAFETY: focuses the live prompt edit again.
                    let _ = unsafe { SetFocus(Some(view.prompt)) };
                    return;
                }
                Err(_) => {}
            }
        }
        let mut branch = None;
        if kind == PromptKind::Branch && accept {
            match BranchOptions::parse(&view.prompt_text()) {
                Ok(options) => branch = Some(options),
                Err(message) if restore_focus => {
                    self.prompt_held.set(true);
                    self.warn(&message);
                    self.prompt_held.set(false);
                    // SAFETY: focuses the live prompt edit again.
                    let _ = unsafe { SetFocus(Some(view.prompt)) };
                    return;
                }
                Err(_) => {}
            }
        }
        self.prompt.set(None);
        let text = view.prompt_text();
        if restore_focus {
            // Focus first: hiding a focused window would strand the keyboard.
            // SAFETY: moves focus to a live list of this thread.
            let _ = unsafe { SetFocus(Some(view.list)) };
        }
        match kind {
            PromptKind::Path => view.hide_path_edit(),
            _ => view.hide_prompt(),
        }
        match (kind, accept) {
            (PromptKind::Path, _) => {
                if let Some((path, focus)) = go_to {
                    self.edit_model(|nav| nav.navigate(side, path, focus));
                }
            }
            (PromptKind::Branch, _) => {
                if let Some(options) = branch {
                    options
                        .text()
                        .clone_into(&mut self.prefs.borrow_mut().branch);
                    self.edit_model(|nav| nav.show_branch(options));
                }
            }
            (PromptKind::Filter, true) => {}
            (PromptKind::Filter, false) => self.edit_model(|nav| nav.set_filter("")),
            (PromptKind::Mark | PromptKind::Unmark, true) => {
                *self.last_mask.borrow_mut() = text.clone();
                let mark = kind == PromptKind::Mark;
                self.edit_model(|nav| nav.mark_by_mask(&text, mark));
            }
            (PromptKind::Mark | PromptKind::Unmark, false) => {}
            (PromptKind::TabName, true) => {
                let index = self.naming.get();
                let name = text.trim();
                self.edit_model(|nav| {
                    // The folder's own name keeps following the folder.
                    let plain = nav
                        .tab_location(side, index)
                        .and_then(Path::file_name)
                        .is_some_and(|folder| folder == name);
                    let tag = TabTag {
                        name: (!name.is_empty() && !plain).then(|| name.to_owned()),
                        ..nav.tab_tag(side, index)
                    };
                    nav.set_tab_tag(side, index, tag)
                });
            }
            (PromptKind::TabName, false) => {}
            (PromptKind::Rename, _) => {
                if let Some((sources, to)) = rename
                    && let Err(error) =
                        transfer::start(self.hwnd, &self.separator, sources, Destination::As(to))
                {
                    self.warn(&format!("Cannot rename:\n{}", error.message()));
                }
            }
        }
    }

    /// Where a typed location leads: a folder, or a file's folder with the
    /// cursor on the file. `None` when nothing is there. Environment
    /// variables such as `%USERPROFILE%` are expanded. A place that does not
    /// answer is taken for a folder: the panel then waits for it.
    fn resolve_typed_path(&self, side: Side, typed: &str) -> Option<(PathBuf, Option<OsString>)> {
        let typed = expand_environment(typed);
        let current = self
            .nav
            .try_borrow()
            .ok()
            .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
        let path = location::resolve_input(current.as_deref(), &typed)?;
        let asked = path.clone();
        let is_file = probe::in_time(move || {
            if ferrum_core::archive::locate(&asked).is_some() {
                return Some(false);
            }
            if device::is_on(&asked) {
                return match device::stat(&asked) {
                    Ok(found) => found.map(|entry| !entry.is_dir()),
                    // The panel signs in, and says what is wrong.
                    Err(_) if device::is_server(&asked) => Some(false),
                    Err(_) => None,
                };
            }
            std::fs::metadata(&asked).ok().map(|found| !found.is_dir())
        });
        if is_file.unwrap_or(Some(false))? {
            let name = path.file_name()?.to_os_string();
            Some((path.parent()?.to_path_buf(), Some(name)))
        } else {
            Some((path, None))
        }
    }

    /// The quick filter follows the text as it is typed.
    fn on_prompt_changed(&self) {
        if let Some((side, PromptKind::Filter)) = self.prompt.get() {
            let text = self.view(side).prompt_text();
            self.edit_model(|nav| nav.set_filter(&text));
        }
    }

    /// Alt+F1 / Alt+F2: the drives and connected devices as a menu under the panel's drive button.
    /// Each entry's letter is its mnemonic; the panel's drive starts
    /// selected.
    fn show_drive_menu(&self, side: Side) {
        let drives = drives::list();
        // Those on a cable, then those linked with Phone Link.
        let mut devices: Vec<(String, &str, PathBuf)> = probe::in_time(device::names)
            .unwrap_or_default()
            .into_iter()
            .map(|name| {
                let root = device::root(&name);
                (name, "Device", root)
            })
            .collect();
        let phones = probe::in_time(drives::linked_phones).unwrap_or_default();
        devices.extend(
            phones
                .into_iter()
                .map(|(name, storage)| (name, "Phone Link", storage)),
        );
        let first_server = devices.len();
        for root in connected::all() {
            let (name, kind) = connected::label(&root);
            devices.push((name, kind, root));
        }
        if drives.is_empty() {
            return;
        }
        let here = self
            .nav
            .try_borrow()
            .ok()
            .and_then(|nav| Some(nav.panel(side).location()?.to_path_buf()));
        let device_here = here.as_deref().and_then(|here| {
            devices
                .iter()
                .position(|(_, _, root)| here.starts_with(root) || device::same_place(here, root))
        });
        let current = here
            .as_deref()
            .filter(|_| device_here.is_none())
            .and_then(location::drive_letter);
        let mut bar = RECT::default();
        // SAFETY: builds, shows and destroys a popup menu owned by this
        // thread; the path bar is a live window. No model borrow is held
        // while the menu runs its modal loop.
        let chosen = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            for drive in &drives {
                let flags = if Some(drive.letter) == current {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let text = HSTRING::from(drive.menu_text());
                let _ = AppendMenuW(menu, flags, drive.letter as usize, &text);
            }
            for (index, (name, kind, _)) in devices.iter().enumerate() {
                if index == first_server {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                }
                let flags = if device_here == Some(index) {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let text = HSTRING::from(format!("{}\t{kind}", name.replace('&', "&&")));
                let _ = AppendMenuW(menu, flags, DEVICE_ITEMS + index, &text);
            }
            let known = current
                .and_then(|c| drives.iter().position(|d| d.letter == c))
                .or(device_here.map(|index| drives.len() + index));
            if let Some(index) = known {
                for _ in 0..=index {
                    let _ = PostMessageW(
                        Some(self.hwnd),
                        WM_KEYDOWN,
                        WPARAM(VK_DOWN.0.into()),
                        LPARAM(0),
                    );
                }
            }
            let _ = GetWindowRect(self.view(side).drive, &mut bar);
            let chosen = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0,
                bar.left,
                bar.bottom,
                self.hwnd,
                None,
            )
            .0 as u32;
            let _ = DestroyMenu(menu);
            chosen
        };
        let device = (chosen as usize).checked_sub(DEVICE_ITEMS);
        if let Some((_, _, root)) = device.and_then(|index| devices.get(index)) {
            self.execute(Command::Activate(side));
            // On a server where it was last.
            let key = drives::root_of(root).unwrap_or_default().to_lowercase();
            let last = self.server_places.borrow().get(&key).cloned();
            let to = last.unwrap_or_else(|| root.clone());
            self.edit_model(|nav| nav.navigate(side, to, None));
            // SAFETY: moves focus to a live list of this thread.
            let _ = unsafe { SetFocus(Some(self.view(side).list)) };
            return;
        }
        let Some(letter) = char::from_u32(chosen).filter(char::is_ascii_uppercase) else {
            return;
        };
        let target = self
            .nav
            .try_borrow()
            .map(|nav| nav.drive_target(side, letter))
            .unwrap_or_else(|_| location::drive_root(letter));
        // A remembered folder may be gone; fall back to the root.
        let target = if probe::is_no_folder(&target) {
            location::drive_root(letter)
        } else {
            target
        };
        self.execute(Command::Activate(side));
        self.edit_model(|nav| nav.navigate(side, target, None));
        // SAFETY: moves focus to a live list of this thread.
        let _ = unsafe { SetFocus(Some(self.view(side).list)) };
    }

    /// Leaves servers and containers. Asks first when something is not done.
    fn disconnect(&self, places: Vec<PathBuf>) {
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

    fn on_leave_timer(&self) {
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

    fn leave(&self, places: &[PathBuf]) {
        let there = |path: &Path| places.iter().any(|place| connected::goes_with(place, path));
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let home = home.filter(|home| home.is_dir());
        let home = home.unwrap_or_else(|| location::drive_root('C'));
        self.edit_model(|nav| nav.leave(&there, &home));
        for place in places {
            connected::end(place);
        }
    }

    /// Opens a server or a container on a thread, and then goes there.
    fn connect(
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

    fn on_connected(&self, (side, _, start): Connected) {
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
    fn show_connections(&self, side: Side, new: bool) {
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
    fn work_as_root(&self, side: Side) {
        let nav = self.nav.try_borrow();
        let here = nav
            .ok()
            .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
        let Some(folder) = here.filter(|folder| device::has_permissions(folder)) else {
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
            ssh::reach(&there).map_err(ssh::told_already)?;
            Ok(there)
        });
    }

    /// Runs commands on the server or in the container of the panel, in its folder.
    fn send_command(&self, side: Side) {
        let nav = self.nav.try_borrow();
        let here = nav
            .ok()
            .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
        let Some(folder) = here.filter(|folder| device::has_permissions(folder)) else {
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
    fn on_question(&self, question: ssh::Question) {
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
    fn open_terminal(&self, side: Side) {
        let folder = match self.nav.try_borrow() {
            Ok(nav) => nav.panel(side).location().map(Path::to_path_buf),
            Err(_) => return,
        };
        let is_local = |path: &Path| !device::is_on(path) || device::has_permissions(path);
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

    /// Alt+Down: the panel's history as a menu under its path bar.
    fn show_history_menu(&self, side: Side) {
        self.execute(Command::Activate(side));
        let (back, forward, current) = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            let history = nav.history(side);
            let paths = |places: &[ferrum_core::Place]| -> Vec<PathBuf> {
                places.iter().map(|p| p.path.clone()).collect()
            };
            (
                paths(&history.back),
                paths(&history.forward),
                nav.panel(side).location().map(Path::to_path_buf),
            )
        };
        if back.is_empty() && forward.is_empty() {
            return;
        }
        let label = |path: &Path| -> HSTRING {
            // Ampersands would turn into mnemonics.
            HSTRING::from(path.shown().replace('&', "&&"))
        };
        let mut bar = RECT::default();
        // SAFETY: builds, shows and destroys a popup menu owned by this
        // thread; the path bar is a live window. No model borrow is held
        // while the menu runs its modal loop.
        let chosen = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            // Farthest forward place at the top, oldest back place at the bottom.
            for (i, path) in forward.iter().enumerate() {
                let steps = forward.len() - i;
                let _ = AppendMenuW(menu, MF_STRING, HISTORY_FORWARD + steps, &label(path));
            }
            if let Some(current) = &current {
                let _ = AppendMenuW(menu, MF_STRING | MF_CHECKED | MF_GRAYED, 0, &label(current));
            }
            for (i, path) in back.iter().enumerate().rev() {
                let steps = back.len() - i;
                let _ = AppendMenuW(menu, MF_STRING, HISTORY_BACK + steps, &label(path));
            }
            // Start on the previous place, so Enter goes back one: the menu
            // loop reads these keys before any typed by the user. (Keyboard
            // navigation also stops on the greyed current place.)
            let previous = forward.len() + usize::from(current.is_some());
            for _ in 0..=previous {
                let _ = PostMessageW(
                    Some(self.hwnd),
                    WM_KEYDOWN,
                    WPARAM(VK_DOWN.0.into()),
                    LPARAM(0),
                );
            }
            let _ = GetWindowRect(self.view(side).path, &mut bar);
            let chosen = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0,
                bar.left,
                bar.bottom,
                self.hwnd,
                None,
            )
            .0 as usize;
            let _ = DestroyMenu(menu);
            chosen
        };
        let command = match chosen {
            0 => return,
            id if id > HISTORY_FORWARD => Command::HistoryForward(id - HISTORY_FORWARD),
            id if id > HISTORY_BACK => Command::HistoryBack(id - HISTORY_BACK),
            _ => return,
        };
        self.execute(command);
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

    /// The mouse moved over a tab strip with the left button down.
    fn drag_tab(&self, view: &PanelView) {
        let Some(from) = self.tab_dragged.get() else {
            return;
        };
        let to = view.tab_drop(from, pointer());
        if from != to {
            self.tab_dragged.set(Some(to));
            // Letting go is not a click on the tab.
            self.tab_chosen.set(true);
            self.edit_model(|nav| nav.move_tab(view.side, from, to));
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

    /// Applies the preferences: shortcuts, menu, function-key bar and
    /// colors. Reports shortcuts that could not be used.
    fn apply_preferences(&self) {
        let prefs = self.prefs.borrow().clone();
        let (keymap, problems) = Keymap::with_overrides(&prefs.keys);
        if !problems.is_empty() {
            post_error(
                self.hwnd.0 as usize,
                format!(
                    "Some shortcuts in the settings file were not used:\n\n{}",
                    problems.join("\n")
                ),
            );
        }
        let newer = Version::parse(&prefs.update_found).filter(|version| version.is_newer());
        let newer = newer.map(|version| version.to_string());
        if let Ok(menu) = chrome::build_menu(&keymap, newer.as_deref()) {
            // SAFETY: the new bar replaces the old one, which is destroyed
            // after it is no longer attached.
            unsafe {
                let old = GetMenu(self.hwnd);
                let _ = SetMenu(self.hwnd, Some(menu));
                if !old.is_invalid() {
                    let _ = DestroyMenu(old);
                }
            }
        }
        self.strip.set_labels(&keymap);
        self.strip.show(prefs.function_keys);
        let programs_first = prefs.programs_first;
        let look = NameLook {
            full: prefs.full_names,
            brackets: prefs.folder_brackets,
        };
        let fit = prefs.fit_columns;
        drop(prefs);
        self.edit_model(|nav| nav.set_programs_first(programs_first));
        *self.keymap.borrow_mut() = keymap;
        self.refresh_theme();
        // After the fonts, which the widths depend on.
        if let Ok(nav) = self.nav.try_borrow() {
            for view in &self.views {
                view.set_column_options(look, fit, nav.panel(view.side), &self.separator);
            }
        }
    }

    fn on_menu_command(&self, command: MenuCommand) {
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

    /// Takes over what was edited in the file.
    fn reload_settings(&self) {
        let Some(settings) = self.settings.borrow().read() else {
            return;
        };
        let file = Prefs::from(&settings);
        let before = self.on_disk.replace(file.clone());
        self.change_prefs(&before, &file);
    }

    fn change_prefs(&self, before: &Prefs, after: &Prefs) {
        let mut prefs = self.prefs.borrow_mut();
        prefs.take_changes(before, after);
        self.archives.set_rar(&prefs.unrar, &prefs.rar);
        ssh::set_own(&prefs.servers);
        dav::set_trusted(&prefs.certificates);
        tuning::set(&prefs.tuning);
        drop(prefs);
        self.apply_preferences();
    }

    fn show_settings(&self) {
        // The window would hide what the file says otherwise.
        self.reload_settings();
        let settings = self.current_settings();
        let shown = RefCell::new(Prefs::from(&settings));
        let apply = |settings: Settings, portable: Option<bool>| {
            let after = Prefs::from(&settings);
            self.change_prefs(&shown.replace(after.clone()), &after);
            match portable {
                Some(portable) => self.move_settings(portable),
                None => self.save_settings(),
            }
            self.check_when_due();
            self.settings_place()
        };
        settings_window::open(self.hwnd, &settings, &self.settings_place(), &apply);
    }

    fn settings_place(&self) -> Place {
        let file = self.settings.borrow().path().to_path_buf();
        let chosen = std::env::var_os("FERRUM_SETTINGS").is_none();
        let choice = chosen && profile_folder().is_some();
        Place {
            portable: choice.then(|| file.parent() == program_folder().as_deref()),
            file,
        }
    }

    /// Keeps the settings beside the program from now on, or in the profile.
    fn move_settings(&self, portable: bool) {
        if transfer::running() {
            self.save_settings();
            self.warn("The settings can be moved when all transfers have ended.");
            return;
        }
        let folder = if portable {
            program_folder()
        } else {
            profile_folder()
        };
        let Some(folder) = folder else {
            return;
        };
        let settings = self.current_settings();
        let moved = self
            .settings
            .borrow()
            .move_to(&folder, &settings, !portable);
        match moved {
            Ok(file) => {
                transfer::find_interrupted(self.hwnd, file.folder().join("jobs"));
                *self.settings.borrow_mut() = file;
                *self.on_disk.borrow_mut() = Prefs::from(&settings);
            }
            Err(error) => {
                self.save_settings();
                self.warn(&format!(
                    "The settings stay where they are. They could not be moved to\n{}\n\n{error}",
                    folder.shown()
                ));
            }
        }
    }

    /// The check at the start, if it is wanted and a day has passed.
    fn check_when_due(&self) {
        let prefs = self.prefs.borrow();
        let due = prefs.update_check && update::is_due(unix_now(), prefs.update_checked);
        drop(prefs);
        if due {
            self.check_for_update(false);
        }
    }

    fn check_for_update(&self, asked: bool) {
        if self.updating.get() {
            // The one that runs is then answered aloud.
            self.update_asked.set(self.update_asked.get() || asked);
            return;
        }
        self.update_asked.set(asked);
        self.updating.set(update_check::start(self.hwnd, asked));
    }

    fn on_update_checked(&self, checked: Checked) {
        self.updating.set(false);
        let asked = checked.asked || self.update_asked.replace(false);
        if let Ok(latest) = &checked.latest {
            let mut prefs = self.prefs.borrow_mut();
            prefs.update_checked = unix_now();
            prefs.update_found = latest.map(|v| v.to_string()).unwrap_or_default();
            drop(prefs);
            self.apply_preferences();
        }
        if !asked {
            // The menu bar shows a newer version; being offline is no news.
            return;
        }
        match checked.latest {
            Ok(Some(version)) if version.is_newer() => self.show_update(),
            Ok(Some(_)) => self.inform(&format!(
                "You have the latest version, {}.",
                ferrum_core::VERSION
            )),
            Ok(None) => self.inform("No version has been published yet."),
            Err(why) => self.warn(&format!("Could not look for a newer version:\n{why}")),
        }
    }

    fn show_update(&self) {
        let found = self.prefs.borrow().update_found.clone();
        let question = format!(
            "Version {found} is available. You have {}.\n\n\
             Open the page with its notes and download in your browser? \
             Nothing is downloaded or replaced by itself.",
            ferrum_core::VERSION
        );
        if self.confirm(&question, Weight::Plain) {
            let target = self.hwnd.0 as usize;
            shell::open(PathBuf::from(update::page()), move |message| {
                post_error(target, message)
            });
        }
    }

    fn refresh_theme(&self) {
        let theme = create_theme(self.dpi.get(), &self.prefs.borrow());
        for view in &self.views {
            dark::control(view.drive, theme.palette.is_dark());
            dark::control(view.leave, theme.palette.is_dark());
            view.set_fonts(theme.font, theme.list);
            view.apply_palette(&theme.palette);
        }
        dark::frame(self.hwnd, theme.palette.is_dark());
        menu_bar::set_popups(theme.palette.shade.map(|_| theme.palette.is_dark()));
        self.strip.set_dark(theme.palette.is_dark());
        self.strip.set_font(theme.font);
        // Replacing drops the old theme, deleting fonts no control uses now.
        *self.theme.borrow_mut() = theme;
        self.rebuild_icons();
        self.layout();
        // Also the bars, which took the new font while the old colors were set.
        // SAFETY: repaints the live main window and its children.
        let _ = unsafe {
            RedrawWindow(
                Some(self.hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            )
        };
        menu_bar::repaint(self.hwnd);
    }

    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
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

/// Asks a server something for the window, which does not wait for long. What
/// comes later is not heard any more.
fn on_time<T: Send + 'static>(
    path: &Path,
    name: &str,
    ask: impl FnOnce(&Path, &str) -> std::result::Result<T, String> + Send + 'static,
) -> std::result::Result<T, String> {
    let (path, name) = (path.to_path_buf(), name.to_owned());
    crate::files::probe::within(Duration::from_secs(8), move || ask(&path, &name))
        .unwrap_or_else(|| Err("The server does not answer at the moment.".to_owned()))
}

/// The system warning sound.
fn beep() {
    // SAFETY: plays a system sound.
    let _ = unsafe { MessageBeep(MB_ICONWARNING) };
}

/// Where the pointer is on the screen.
fn pointer() -> POINT {
    let mut at = POINT::default();
    // SAFETY: `at` is a valid out-parameter.
    let _ = unsafe { GetCursorPos(&mut at) };
    at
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

fn create_theme(dpi: u32, prefs: &Prefs) -> Theme {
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
    // SAFETY: `lfMessageFont` is a valid LOGFONTW; deleted in Drop.
    let font = unsafe { CreateFontIndirectW(&metrics.lfMessageFont) };
    let list = list_font(dpi, &prefs.font, false, false);
    let list_bold = list_font(dpi, &prefs.font, true, false);
    let list_underlined = list_font(dpi, &prefs.font, true, true);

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
    let high_contrast = contrast.dwFlags.0 & HCF_HIGHCONTRASTON.0 != 0;
    // High contrast always uses the system colors.
    let palette = match prefs.theme {
        _ if high_contrast => Palette::high_contrast(),
        ThemeChoice::Light => Palette::light(),
        ThemeChoice::Dark => Palette::dark(),
        ThemeChoice::System if dark::windows_is_dark() => Palette::dark(),
        ThemeChoice::System => Palette::light(),
    };
    crate::ui::skin::set(palette);
    let color_of = |color: &ExtensionColor| {
        let dark = palette.is_dark();
        Palette::from_rgb(if dark { color.dark } else { color.light })
    };
    // Of an extension that is there twice the last one stays.
    let mut extension_colors: HashMap<String, COLORREF> = prefs
        .extension_colors
        .iter()
        .flat_map(|color| {
            let value = color_of(color);
            color.extensions.iter().map(move |ext| (ext.clone(), value))
        })
        .collect();
    let other_color = extension_colors
        .remove(ExtensionColor::OTHERS)
        .unwrap_or(palette.text);
    // SAFETY: plain GDI object creation; the theme deletes them in Drop.
    let brushes = [
        palette.cursor,
        palette.bar,
        palette.bar,
        palette.window,
        palette.bar_active,
    ]
    .map(|color| unsafe { CreateSolidBrush(color) });
    Theme {
        font,
        list,
        list_bold,
        list_underlined,
        bar_height: text_height + text_height / 2 + 8 * dpi as i32 / 96,
        palette,
        extension_colors,
        other_color,
        brushes,
    }
}

/// The font of the file lists at `dpi`: the one in the settings, or Consolas,
/// which every Windows has. Where a font is not installed Windows picks
/// another monospaced one.
fn list_font(dpi: u32, wanted: &str, bold: bool, underlined: bool) -> HFONT {
    let (name, size) = parse_font(wanted);
    let height = size.unwrap_or(10.0) * dpi as f32 / 72.0;
    let mut logfont = LOGFONTW {
        lfHeight: -(height.round() as i32),
        lfWeight: if bold { 700 } else { 400 },
        lfUnderline: u8::from(underlined),
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: CLEARTYPE_QUALITY,
        lfPitchAndFamily: FIXED_PITCH.0 | FF_MODERN.0,
        ..Default::default()
    };
    // Leaves room for the closing zero.
    let units = name.unwrap_or("Consolas").encode_utf16().take(31);
    for (slot, unit) in logfont.lfFaceName.iter_mut().zip(units) {
        *slot = unit;
    }
    // SAFETY: `logfont` is a valid LOGFONTW; the theme deletes the font.
    unsafe { CreateFontIndirectW(&logfont) }
}

impl Drop for Theme {
    fn drop(&mut self) {
        for brush in self.brushes {
            if !brush.is_invalid() {
                // SAFETY: the brushes were created by `create_theme`; paints
                // that use them have finished.
                let _ = unsafe { DeleteObject(brush.into()) };
            }
        }
        for font in [self.font, self.list, self.list_bold, self.list_underlined] {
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
/// the model: keys and clicks become commands; typing jumps by name.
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
            // SAFETY: ends the registration made in `App::start`.
            let _ = unsafe { RevokeDragDrop(hwnd) };
            // SAFETY: removes the subclass installed by `subclass_list`.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(list_proc), id) };
            default()
        }
        // Alt chords (history) arrive as system keys; unhandled ones keep
        // their system meaning (Alt+F4, menu access).
        (WM_SYSKEYDOWN, Some(app)) => {
            app.forget_clicks(side);
            let handled = app.on_key(side, VIRTUAL_KEY(wparam.0 as u16));
            app.skip_char.set(handled);
            if handled { LRESULT(0) } else { default() }
        }
        (WM_KEYDOWN, Some(app)) => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            app.forget_clicks(side);
            let started = Instant::now();
            let handled = app.on_key(side, key);
            app.skip_char.set(handled);
            if handled {
                // Any command ends type-ahead: the next letter starts afresh.
                app.type_ahead.borrow_mut().at = None;
            }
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
        (WM_CHAR, Some(app)) => {
            if !app.skip_char.replace(false)
                && let Some(ch) = char::from_u32(wparam.0 as u32)
                && !ch.is_control()
            {
                app.on_char(side, ch);
            }
            LRESULT(0)
        }
        (WM_CHAR, None) => LRESULT(0),
        (WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN, Some(app)) => {
            app.on_mouse_down(side, lparam, false);
            if msg == WM_LBUTTONDOWN {
                if !app.drag_from(side, lparam)
                    && wparam.0 & (MK_CONTROL.0 | MK_SHIFT.0) as usize == 0
                {
                    app.on_slow_click(side, lparam);
                } else {
                    app.forget_clicks(side);
                }
            } else {
                app.forget_clicks(side);
            }
            if msg == WM_RBUTTONDOWN {
                app.on_right_down(side, lparam);
            }
            LRESULT(0)
        }
        (WM_RBUTTONUP, Some(app)) => {
            app.on_right_up();
            LRESULT(0)
        }
        (WM_CAPTURECHANGED, Some(app)) => {
            app.take_right_press();
            default()
        }
        (WM_TIMER, Some(app)) if wparam.0 == WAIT_TIMER => {
            if let Ok(nav) = app.nav.try_borrow() {
                app.view(side).end_wait(nav.panel(side));
            }
            LRESULT(0)
        }
        (WM_TIMER, Some(app)) if wparam.0 == HOLD_TIMER => {
            app.on_right_held();
            LRESULT(0)
        }
        (WM_TIMER, Some(app)) if wparam.0 == RENAME_TIMER => {
            app.on_rename_timer(side);
            LRESULT(0)
        }
        (WM_PAINT, Some(app)) => {
            let result = default();
            if let (Ok(nav), Ok(theme)) = (app.nav.try_borrow(), app.theme.try_borrow()) {
                let active = nav.active() == side;
                app.view(side)
                    .erase_extension_line(nav.panel(side), active, &theme);
            }
            result
        }
        // The list would color the row under the pointer.
        (WM_MOUSEMOVE, _) => LRESULT(0),
        // The name would scroll away under the edit.
        (WM_MOUSEWHEEL | WM_VSCROLL, Some(app)) => {
            app.forget_clicks(side);
            if app.view(side).prompt_is_over_name() {
                app.close_prompt(false, true);
            }
            default()
        }
        // From the column header, which asks its parent.
        (WM_NOTIFY, Some(app)) => {
            // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
            let code = unsafe { (*(lparam.0 as *const NMHDR)).code };
            if code == NM_CUSTOMDRAW
                && let Ok(theme) = app.theme.try_borrow()
            {
                // SAFETY: this notification carries an NMCUSTOMDRAW.
                let draw = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
                let text = theme.palette.is_dark().then_some(theme.palette.bar_text);
                let joined = app.view(side).joins_extension();
                return LRESULT(dark::draw_header(draw, text, joined) as isize);
            }
            default()
        }
        // Keys and right-clicks are handled above; never a second menu.
        (WM_CONTEXTMENU, _) => LRESULT(0),
        (WM_LBUTTONDBLCLK, Some(app)) => {
            app.forget_clicks(side);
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

/// Draws a tab strip in the Dark theme.
unsafe extern "system" fn tabs_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    main: usize,
) -> LRESULT {
    // SAFETY: as in `list_proc`.
    let app = unsafe { GetWindowLongPtrW(HWND(main as *mut _), GWLP_USERDATA) } as *const App;
    // SAFETY: when non-null, the App outlives every child window.
    if let Some(app) = unsafe { app.as_ref() }
        && matches!(msg, WM_PAINT | WM_ERASEBKGND)
        && let Ok(theme) = app.theme.try_borrow()
        && theme.palette.shade.is_some()
        && let Some(view) = app.views.iter().find(|view| view.tabs == hwnd)
    {
        if msg == WM_PAINT {
            view.paint_tabs(&theme);
            return LRESULT(0);
        }
        return LRESULT(1);
    }
    if msg == WM_NCDESTROY {
        // SAFETY: removes the subclass installed at creation.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(tabs_proc), id) };
    }
    // SAFETY: as above.
    if let Some(app) = unsafe { app.as_ref() }
        && let Some(view) = app.views.iter().find(|view| view.tabs == hwnd)
    {
        match msg {
            WM_LBUTTONDOWN => {
                app.tab_chosen.set(false);
                let pressed = view.tab_at(pointer());
                // SAFETY: the click selects the tab; then the mouse is
                // captured until the button is up.
                let result = unsafe {
                    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                    if pressed.is_some() {
                        SetCapture(hwnd);
                    }
                    result
                };
                app.tab_dragged.set(pressed);
                return result;
            }
            WM_MOUSEMOVE if app.tab_dragged.get().is_some() => {
                app.drag_tab(view);
                return LRESULT(0);
            }
            WM_LBUTTONUP if app.tab_dragged.take().is_some() => {
                // SAFETY: ends the capture from above.
                let _ = unsafe { ReleaseCapture() };
            }
            WM_CAPTURECHANGED => app.tab_dragged.set(None),
            _ => {}
        }
    }
    // SAFETY: forwards the unmodified message along the subclass chain.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn subclass_prompt(edit: HWND, main: HWND) {
    // SAFETY: installs a subclass on a live edit; it is removed in the
    // edit's WM_NCDESTROY.
    let _ = unsafe { SetWindowSubclass(edit, Some(prompt_proc), 0, main.0 as usize) };
}

/// Enter accepts the prompt, Esc cancels it; leaving it accepts a filter
/// and drops a mask.
unsafe extern "system" fn prompt_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    main: usize,
) -> LRESULT {
    // SAFETY: as in `list_proc`.
    let app = unsafe { GetWindowLongPtrW(HWND(main as *mut _), GWLP_USERDATA) } as *const App;
    // SAFETY: when non-null, the App outlives every child window.
    let app = unsafe { app.as_ref() };
    let default = || {
        // SAFETY: forwards the unmodified message along the subclass chain.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    };
    match (msg, app) {
        (WM_NCDESTROY, _) => {
            // SAFETY: removes the subclass installed by `subclass_prompt`.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(prompt_proc), id) };
            default()
        }
        (WM_KEYDOWN, Some(app))
            if matches!(VIRTUAL_KEY(wparam.0 as u16), VK_RETURN | VK_ESCAPE) =>
        {
            app.close_prompt(VIRTUAL_KEY(wparam.0 as u16) == VK_RETURN, true);
            LRESULT(0)
        }
        // Enter and Esc would beep in a single-line edit.
        (WM_CHAR, _) if matches!(wparam.0, 0x0d | 0x1b) => LRESULT(0),
        (WM_KILLFOCUS, Some(app)) => {
            let result = default();
            if let Some((_, kind)) = app.prompt.get()
                && !app.prompt_held.get()
            {
                app.close_prompt(kind == PromptKind::Filter, false);
            }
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
        dwICC: ICC_STANDARD_CLASSES | ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES | ICC_TAB_CLASSES,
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
        hIcon: crate::app::chrome::app_icon(),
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
            tuning::numbers().start_width as i32 * dpi / 96,
            tuning::numbers().start_height as i32 * dpi / 96,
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
                if find::translate(&msg)
                    || sync_window::translate(&msg)
                    || multi_rename::translate(&msg)
                    || transfer::translate(&msg)
                    || background::translate(&msg)
                    || editor::translate(&msg)
                {
                    continue;
                }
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

/// Expands `%NAME%` environment variables; text without any is unchanged.
pub fn expand_environment(text: &str) -> String {
    if !text.contains('%') {
        return text.to_owned();
    }
    let source = HSTRING::from(text);
    // SAFETY: `source` is NUL-terminated; the first call asks for the size,
    // the second fills a buffer of that size.
    unsafe {
        let needed = ExpandEnvironmentStringsW(&source, None) as usize;
        if needed == 0 {
            return text.to_owned();
        }
        let mut buffer = vec![0u16; needed];
        let written = ExpandEnvironmentStringsW(&source, Some(&mut buffer)) as usize;
        if written == 0 || written > buffer.len() {
            return text.to_owned();
        }
        String::from_utf16_lossy(&buffer[..written - 1])
    }
}

fn merge_effects(into: &mut Effects, other: Effects) {
    for (mine, theirs) in into.panels.iter_mut().zip(other.panels) {
        mine.merge(theirs);
    }
    for (mine, theirs) in into.tabs.iter_mut().zip(other.tabs) {
        *mine |= theirs;
    }
    into.active_changed |= other.active_changed;
    if other.view.is_some() {
        into.view = other.view;
    }
    if other.launch.is_some() {
        into.launch = other.launch;
    }
}

/// How often the progress of reading an archive is shown.
fn archive_progress() -> Duration {
    tuning::ms(tuning::numbers().archive_progress_ms)
}

/// Seconds since 1970.
fn unix_now() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |time| time.as_secs())
}

impl Prefs {
    /// Takes what differs between `before` and `after`, and leaves the rest.
    fn take_changes(&mut self, before: &Prefs, after: &Prefs) {
        macro_rules! take {
            ($($field:ident)*) => {$(
                if after.$field != before.$field {
                    self.$field = after.$field.clone();
                }
            )*};
        }
        take!(theme font function_keys programs_first full_names fit_columns folder_brackets);
        take!(icons tuning keys extension_colors editor unrar rar unpack_ask_gb unpack_ask_files);
        take!(compare_seconds update_check lock_split servers certificates);
    }
}

impl From<&Settings> for Prefs {
    fn from(settings: &Settings) -> Self {
        Self {
            theme: settings.theme,
            font: settings.font.clone(),
            function_keys: settings.function_keys,
            programs_first: settings.programs_first,
            full_names: settings.full_names,
            fit_columns: settings.fit_columns,
            folder_brackets: settings.folder_brackets,
            lock_split: settings.lock_split,
            keys: settings.keys.clone(),
            icons: settings.icons,
            extension_colors: settings.extension_colors.clone(),
            tuning: settings.tuning.clone(),
            editor: settings.editor.clone(),
            unrar: settings.unrar.clone(),
            rar: settings.rar.clone(),
            unpack_ask_gb: settings.unpack_ask_gb,
            unpack_ask_files: settings.unpack_ask_files,
            compare_seconds: settings.compare_seconds,
            update_check: settings.update_check,
            update_checked: settings.update_checked,
            update_found: settings.update_found.clone(),
            branch: settings.branch.clone(),
            rename_presets: settings.rename_presets.clone(),
            rename_typed: settings.rename_typed.clone(),
            sync_masks: settings.sync_masks.clone(),
            new_folders: settings.new_folders.clone(),
            servers: settings.servers.clone(),
            certificates: settings.certificates.clone(),
            copy: settings.copy.clone(),
        }
    }
}
