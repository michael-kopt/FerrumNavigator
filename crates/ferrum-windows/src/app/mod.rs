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

mod actions;
pub mod chrome;
mod comparing;
mod connections;
mod deleting;
#[cfg(windows)]
pub mod drop_target;
mod making;
mod marks;
mod messages;
mod mouse;
mod options;
#[cfg(windows)]
pub mod panel_view;
mod places;
mod procs;
pub mod prompts;
mod quick;
mod tabs;
mod theme;
mod transfers;
pub mod viewing;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use ferrum_core::Enumerator;
use ferrum_core::archive::Archives;
use ferrum_core::edit;
use ferrum_core::jobs::rename::{Preset, Typed};
use ferrum_core::keymap::Keymap;
use ferrum_core::panel::requests::{TypeAhead, UnderCursor};
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::remote::servers::Server;
use ferrum_core::settings::{
    CopySettings, ExtensionColor, Icons, Loaded, SettingsFile, ThemeChoice,
};
use ferrum_core::sync::compare::{self, Comparison, Listed};
use ferrum_core::tuning::{self, Tuning};
use ferrum_core::{BranchOptions, Command, Effects, Navigator, Side, TabLock, Waker, metrics};
use windows::Win32::Foundation::POINT;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, HBRUSH, InvalidateRect, MONITOR_DEFAULTTONULL, MonitorFromRect, UpdateWindow,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::Controls::{
    ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, ICC_TAB_CLASSES,
    INITCOMMONCONTROLSEX, InitCommonControlsEx,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, SetFocus};
use windows::Win32::UI::Shell::IContextMenu;
use windows::Win32::UI::Shell::SetWindowSubclass;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA,
    GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW, IDC_ARROW, IsIconic, LoadCursorW,
    MB_ICONERROR, MB_ICONWARNING, MB_OK, MSG, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SW_RESTORE, SW_SHOWDEFAULT, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, ShowWindow, TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WINDOWPLACEMENT,
    WM_APP, WM_DESTROY, WM_NCDESTROY, WNDCLASSEXW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::app::chrome::FunctionStrip;
use crate::app::options::settings_file;
use crate::app::panel_view::{PanelView, Theme};
use crate::app::procs::subclass_list;
use crate::app::procs::subclass_prompt;
use crate::app::procs::tabs_proc;
use crate::app::tabs::open_tab_at;
use crate::app::tabs::restored_tabs;
use crate::app::theme::create_theme;
use crate::files::drives;
use crate::files::fs_enum::FindFileEnumerator;
use crate::files::shell;
use crate::files::shell_ops;
use crate::files::watch::DirectoryWatcher;
use crate::remote::containers;
use crate::remote::dav;
use crate::remote::edited;
use crate::remote::lent;
use crate::remote::ssh;
use crate::ui::dialogs::{self, Weight};
use crate::ui::icons::IconCache;
use crate::view::editor;
use crate::view::viewer::{Opened, Subject};
use crate::window::background;
use crate::window::find;
use crate::window::multi_rename;
use crate::window::sync_window;
use crate::window::transfer;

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

/// The devices in the menu of drives, whose items are their letters.
const DEVICE_ITEMS: usize = 0x1000;

/// lParam is a `Box<Connected>`.
const WM_APP_CONNECTED: u32 = WM_APP + 13;

/// The panel, the server, and the folder to start in or what went wrong.
type Connected = (Side, String, std::io::Result<PathBuf>);

/// The panel, the listing in it, the folder there and the size of its files.
type FolderSize = (Side, u64, String, u64);

/// The file under the cursor in place of the other panel.
struct Quick {
    hwnd: HWND,
    /// The panel it covers.
    side: Side,
    shown: UnderCursor,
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
                effects.merge(nav.open_tabs(side, states, active));
            }
            effects.merge(nav.execute(Command::Activate(settings.active)));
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

    fn needs_reading(&self, side: Side) -> bool {
        self.in_archive(side) || self.on_device(side)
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

/// How often the progress of reading an archive is shown.
fn archive_progress() -> Duration {
    tuning::ms(tuning::numbers().archive_progress_ms)
}
