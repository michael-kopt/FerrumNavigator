//! F5 copy and F6 move: one window per operation that goes from the
//! question to the report.
//!
//! 1. Ask where to, with the options.
//! 2. Plan on a worker thread. Nothing is written yet.
//! 3. Review, only when something is already there or was refused: one row
//!    per conflict, each with a decision.
//! 4. Run the job: progress, and a question for each failure.
//! 5. Report, only when something did not go as planned.
//!
//! Until the job runs the main window is disabled, as under a dialog; after
//! that the panels can be used. Short jobs never show progress. A rename
//! starts at step 2 without a window, which appears only when needed. So
//! does a synchronization, which was reviewed in its own window.
//!
//! Threading contract: everything here runs on the UI thread. Workers leave
//! a message in the mailbox and post `WM_APP_MAIL`; jobs post `WM_APP_JOB`.
//! No `RefCell` borrow is held while messages are sent to controls.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrum_core::archive;
use ferrum_core::archive::pack::{self, Packing};
use ferrum_core::archive::rar::Locked;
use ferrum_core::archive::{Archives, Extracting, Format};
use ferrum_core::jobs::fileops;
use ferrum_core::jobs::job::{
    Answer, Failure, FileOps, Job, Keep, Options, Progress, Report, Verify,
};
use ferrum_core::jobs::journal::{self, Interrupted, Record};
use ferrum_core::jobs::parallel::{self, Queued, Work};
use ferrum_core::jobs::plan::{
    self, Choice, Conflict, Destination, Links, NodeKind, Operation, Overwrite, Plan, PlanError,
    Planner, Reason, Refusal, Request, Steps, Unpack,
};
use ferrum_core::panel::mask::Mask;
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown;
use ferrum_core::settings::CopySettings;
use ferrum_core::sync::sync_plan;
use ferrum_core::text::{group_digits, human_bytes, size_beside, time_left};
use ferrum_core::tuning;
use ferrum_core::{Enumerator, Waker};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, DT_CALCRECT, DT_EDITCONTROL, DT_NOPREFIX, DT_WORDBREAK,
    DeleteObject, DrawTextW, GetDC, HBRUSH, HFONT, HGDIOBJ, InvalidateRect, ReleaseDC,
    SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCOLUMNW, LVIF_TEXT,
    LVM_GETITEMCOUNT, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMCOUNT, LVN_GETDISPINFOW, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_OWNERDATA, LVS_REPORT, LVS_SHOWSELALWAYS, NMHDR, NMLVDISPINFOW, PBM_SETPOS, PBM_SETRANGE32,
    WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_LISTVIEWW, WC_STATICW,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SystemParametersInfoForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, IsWindowEnabled, SetFocus, VIRTUAL_KEY, VK_F2, VK_F7, VK_F8,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CB_SETEDITSEL, CBS_AUTOHSCROLL,
    CBS_DROPDOWN, CBS_DROPDOWNLIST, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, FLASHW_ALL, FLASHW_TIMERNOFG,
    FLASHWINFO, FlashWindowEx, GWL_EXSTYLE, GWL_STYLE, GWLP_USERDATA, GetForegroundWindow,
    GetParent, GetWindowLongPtrW, GetWindowRect, HMENU, IDC_ARROW, IsChild, IsDialogMessageW,
    IsWindowVisible, LoadCursorW, MF_SEPARATOR, MF_STRING, MSG, MoveWindow, NONCLIENTMETRICSW,
    PostMessageW, RegisterClassExW, SC_MINIMIZE, SPI_GETNONCLIENTMETRICS, SW_HIDE, SW_SHOW,
    SW_SHOWNA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
    ShowWindow, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenuEx, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DPICHANGED, WM_ERASEBKGND,
    WM_KEYDOWN, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_SETFONT, WM_SYSCOMMAND, WM_TIMER,
    WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT, WS_GROUP,
    WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VSCROLL,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::files::copy_ops::{WindowsOps, same_volume};
use crate::ui::accessible;
use crate::ui::format;
use crate::ui::meter::Meter;

/// To the main window: lParam is a `Box<Finished>`.
pub const WM_APP_TRANSFERRED: u32 = WM_APP + 40;
/// To the window that called `synchronize`: it ended. wParam is one of
/// the `SYNC_` values.
pub const WM_APP_SYNCED: u32 = WM_APP + 71;
/// Nothing was changed.
pub const SYNC_NOT_RUN: usize = 0;
pub const SYNC_DONE: usize = 1;
/// Something was left out, failed or stopped.
pub const SYNC_PARTLY: usize = 2;
/// From a worker: the mailbox has something.
const ONLY_ZIP: &str = "Files can only be put into ZIP and RAR archives, not into others.";
/// Why nothing can be changed in a RAR archive.
pub const NEEDS_RAR: &str =
    "RAR archives are changed by the program Rar. Set its folder in Options > Settings > Programs.";
const WM_APP_MAIL: u32 = WM_APP + 41;
/// From the job thread: a question or the end.
const WM_APP_JOB: u32 = WM_APP + 42;
/// To the main window: lParam is a `Box<Vec<Interrupted>>`.
pub const WM_APP_INTERRUPTED: u32 = WM_APP + 44;
/// To itself: destroy the window, outside any of its own methods.
const WM_APP_GONE: u32 = WM_APP + 43;
/// To the main window: lParam is a `Box<CopySettings>`, to be saved.
pub const WM_APP_COPY_SETTINGS: u32 = WM_APP + 45;

const CLASS: PCWSTR = w!("FerrumTransfer");
const PROGRESS_CLASS: PCWSTR = w!("msctls_progress32");
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_PUSHLIKE: u32 = 0x1000;
const BS_GROUPBOX: u32 = 0x0007;
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const SS_CENTER: u32 = 0x0001;
const SS_RIGHT: u32 = 0x0002;
const SS_ETCHEDHORZ: u32 = 0x0010;
const SS_PATHELLIPSIS: u32 = 0x8000;
const SS_NOPREFIX: u32 = 0x0080;
const SS_EDITCONTROL: u32 = 0x2000;

const TICK: usize = 1;
/// Steps of the progress bar.
const BAR: f64 = 1000.0;

const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_LABEL: u16 = 100;
const ID_TARGET: u16 = 101;
const ID_VERIFY: u16 = 102;
const ID_LINKS: u16 = 103;
const ID_PERMISSIONS: u16 = 105;
const ID_STORAGE: u16 = 106;
const ID_HARD_LINKS: u16 = 107;
const ID_LIST: u16 = 104;
const ID_PATHS: u16 = 108;
const ID_OWN_FOLDER: u16 = 109;
const ID_USE_PATHS: u16 = 114;
const ID_NEW_NAMES: u16 = 149;
const ID_OVERWRITE: u16 = 110;
const ID_OLDER: u16 = 111;
const ID_SKIP: u16 = 112;
const ID_BOTH: u16 = 113;
const ID_OVERWRITE_ALL: u16 = 115;
const ID_BAR: u16 = 120;
const ID_DETAIL: u16 = 121;
const ID_REPORT: u16 = 122;
const ID_RETRY: u16 = 130;
const ID_PASS: u16 = 131;
const ID_PASS_ALL: u16 = 132;
const ID_FROM: u16 = 140;
const ID_TO: u16 = 141;
const ID_SHARE: u16 = 142;
const ID_RATE: u16 = 143;
const ID_FILES: u16 = 144;
const ID_BYTES: u16 = 145;
const ID_PAUSE: u16 = 146;
const ID_BACKGROUND: u16 = 147;
const ID_NEW_FOLDER: u16 = 150;
const ID_TYPE_LABEL: u16 = 151;
const ID_TYPE: u16 = 152;
const ID_TYPES: u16 = 153;
const ID_COUNT: u16 = 154;
const ID_QUEUE: u16 = 155;
const ID_ADVANCED: u16 = 157;
const ID_LINE: u16 = 158;
const ID_RULE_LABEL: u16 = 159;
const ID_RULE: u16 = 160;
const ID_SAVE: u16 = 161;
const ID_UNREADABLE: u16 = 162;
const ID_PROTECTED: u16 = 163;
const ID_ALL_FOLDERS: u16 = 164;
/// The packers, in the order of `Format::ALL`.
const ID_PACKERS: [u16; 6] = [170, 171, 172, 173, 174, 175];
const ID_PACKER_BOX: u16 = 176;
const ID_LEVEL_LABEL: u16 = 177;
const ID_LEVEL: u16 = 178;
const ID_MOVE_IN: u16 = 179;
const ID_SEPARATE: u16 = 180;

/// The boxes whose state can be saved, by their names in the settings.
const SAVED_BOXES: [(&str, u16); 7] = [
    ("verify", ID_VERIFY),
    ("permissions", ID_PERMISSIONS),
    ("skip_unreadable", ID_UNREADABLE),
    ("replace_read_only", ID_PROTECTED),
    ("skip_links", ID_LINKS),
    ("sparse", ID_STORAGE),
    ("hard_links", ID_HARD_LINKS),
];

const COLUMNS: [(&str, i32); 4] = [
    ("Already there", 250),
    ("New", 165),
    ("Existing", 165),
    ("What to do", 110),
];

/// Tells the main window which panels to refresh after a job.
#[derive(Debug)]
pub struct Finished {
    pub folder: PathBuf,
    pub target: PathBuf,
    /// All sources, which may be gone now.
    pub names: Vec<OsString>,
    /// Sources that were dealt with completely.
    pub done: Vec<OsString>,
    /// The new name, when a single item was renamed in its folder.
    pub renamed: Option<OsString>,
    /// Deleting from an archive took `folder` along, up to this one.
    pub left: Option<PathBuf>,
}

/// The sources of a transfer.
#[derive(Debug, Clone)]
pub struct Sources {
    pub operation: Operation,
    pub folder: PathBuf,
    /// Names in the folder, or paths below it.
    pub names: Vec<OsString>,
    /// They come from a list that does not have every file.
    pub incomplete: bool,
    /// Set when they are in an archive, or are archives to unpack.
    pub unpacking: Option<Unpacking>,
    /// Set when they may go into an archive.
    pub packing: Option<IntoArchive>,
    /// How many files and folders these are, and the size of the files.
    pub count: Option<(u64, u64, u64)>,
    /// Folders marked in the other panel, which can all get a copy.
    pub folders: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct IntoArchive {
    pub archives: Arc<Archives>,
    /// The destination is an archive in any case, by this name when only a
    /// folder is typed.
    pub name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Unpacking {
    pub archives: Arc<Archives>,
    /// The sources are archives, all of which is unpacked.
    pub whole: bool,
    /// More than this asks first.
    pub ask_bytes: u64,
    pub ask_files: u64,
}

impl Unpacking {
    /// What to ask before running `steps`, if anything: an archive of a few
    /// KB can hold more than the drive.
    fn question(&self, steps: &Steps, target: &Path) -> Option<String> {
        let (bytes, files) = (steps.totals.bytes, steps.totals.files);
        let free = crate::files::copy_ops::free_space(target);
        let full = free.filter(|&free| free < bytes);
        if full.is_none() && bytes <= self.ask_bytes && files <= self.ask_files {
            return None;
        }
        let size = human_bytes(bytes);
        let count = if files == 1 {
            "1 file"
        } else {
            &format!("{files} files")
        };
        let room = full.map_or(String::new(), |free| {
            format!("\n\nOnly {} are free there.", human_bytes(free))
        });
        Some(format!(
            "This unpacks {size} in {count} to\n{}{room}\n\nGo on?",
            target.shown()
        ))
    }
}

impl Sources {
    fn whole(&self) -> bool {
        self.unpacking.as_ref().is_some_and(|u| u.whole)
    }

    /// The folder a typed relative path starts from: never one in an archive.
    fn base(&self) -> PathBuf {
        self.unpacking
            .as_ref()
            .and_then(|u| u.archives.archive_of(&self.folder))
            .and_then(|archive| archive.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.folder.clone())
    }

    /// The question is only what archive to pack into.
    fn packs(&self) -> bool {
        self.packing.as_ref().is_some_and(|p| p.name.is_some())
    }

    fn has_paths(&self) -> bool {
        self.names
            .iter()
            .any(|n| Path::new(n).components().count() > 1)
    }
}

/// Added to questions about files from an unfinished branch view or search.
pub const INCOMPLETE: &str = "\n\nThis list is incomplete. Only the files listed at this \
                              moment are included.";

/// Where running jobs keep their records.
static JOURNALS: Mutex<Option<PathBuf>> = Mutex::new(None);

thread_local! {
    static OPEN: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

enum Mail {
    Planned(std::result::Result<Plan, PlanError>),
    /// This archive needs a password first.
    Locked(PathBuf, Locked),
    /// With a question to ask before starting.
    Ready(std::result::Result<(Steps, Option<String>), String>),
}

/// Where to, and the archive that is in.
type IntoResult = std::result::Result<(Destination, Option<PathBuf>), String>;

struct Review {
    plan: Plan,
    conflicts: Vec<Conflict>,
    choices: Vec<Option<Choice>>,
}

enum Phase {
    Ask,
    /// For its turn, after those asked for before.
    Waiting,
    /// Planning, or turning the plan into steps.
    Working,
    Review(Review),
    Running(Job),
    Report,
}

/// So many problems are listed in one message.
fn refusals_shown() -> usize {
    tuning::numbers().transfer_problems as usize
}

/// What the window shows. Follows the phase, but waits for `transfer_quiet_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    None,
    Ask,
    Progress,
    Question,
    Review,
    Report,
}

struct Transfer {
    hwnd: HWND,
    main: HWND,
    /// The window it belongs to: the main window or, for a synchronization,
    /// the one that shows the comparison.
    owner: HWND,
    /// This is a synchronization.
    sync: bool,
    /// This deletes from an archive.
    deletes: Cell<bool>,
    /// The folder that will be left then, once it is known.
    left: Arc<Mutex<Option<PathBuf>>>,
    /// The owner still has to be told how the synchronization ended.
    untold: Cell<bool>,
    /// Items were left out before it began.
    left_out: Cell<bool>,
    separator: String,
    sources: Sources,
    /// Where the items go, for refreshing and the progress text.
    target: RefCell<PathBuf>,
    renamed: RefCell<Option<OsString>>,
    /// The archive the items go into.
    into: RefCell<Option<PathBuf>>,
    phase: RefCell<Phase>,
    page: Cell<Page>,
    options: Cell<Options>,
    /// What was planned last, to plan it again with paths kept.
    request: RefCell<Option<Request>>,
    /// For what is there already, chosen beforehand.
    rule: Cell<Overwrite>,
    copy: RefCell<CopySettings>,
    /// How hard to compress, and whether packing deletes the files.
    pack: Cell<(u8, bool)>,
    /// Shown in the list of background transfers instead of a window.
    background: Cell<bool>,
    /// The user went on with something else: never stop them from that.
    apart: Cell<bool>,
    /// Folders left out because they cannot be read.
    unread: RefCell<String>,
    meter: RefCell<Meter>,
    /// The report is short enough to be shown without its field.
    brief: Cell<bool>,
    share: Cell<f64>,
    /// The review offers to keep paths.
    same_names: Cell<bool>,
    /// Whether names from a server cannot be used here.
    odd_names: Cell<bool>,
    mailbox: Arc<Mutex<Option<Mail>>>,
    cancel: Arc<AtomicBool>,
    /// When the work began that may show progress.
    since: Cell<Instant>,
    guard: Cell<Option<Instant>>,
    /// This window disabled the main window.
    modal: Cell<bool>,
    /// Where the program put the window.
    placed: Cell<(i32, i32)>,
    font: Cell<HFONT>,
    last_focus: Cell<Option<HWND>>,
    controls: Vec<(u16, HWND)>,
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

/// Sets where jobs keep their records, and looks there, on a thread, for
/// jobs that a crash cut short. Any are posted to `main`.
pub fn find_interrupted(main: HWND, dir: PathBuf) {
    *JOURNALS.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.clone());
    let target = main.0 as usize;
    // Without the thread the records stay for the next start.
    let _ = std::thread::Builder::new()
        .name("interrupted-jobs".to_owned())
        .spawn(move || {
            let found = journal::interrupted(&dir);
            if found.is_empty() {
                return;
            }
            let raw = Box::into_raw(Box::new(found));
            // SAFETY: on success the main window takes ownership of the box;
            // on failure it is reclaimed here.
            unsafe {
                let sent = PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_INTERRUPTED,
                    WPARAM(0),
                    LPARAM(raw as isize),
                );
                if sent.is_err() {
                    drop(Box::from_raw(raw));
                }
            }
        });
}

/// Where running jobs keep their records.
pub fn records() -> Option<PathBuf> {
    JOURNALS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The question about an interrupted job's temporary files; empty when it
/// left none.
pub fn temporary_question(job: &Interrupted) -> String {
    if job.temporary.is_empty() {
        return String::new();
    }
    let mut text = "\n\nDelete the unfinished copy it left?".to_owned();
    for path in &job.temporary {
        text.push_str(&format!("\n{}", path.shown()));
    }
    text
}

/// Asks where to copy or move `sources`, offering `suggested`.
pub fn ask(
    main: HWND,
    separator: &str,
    sources: Sources,
    suggested: &str,
    settings: &CopySettings,
) -> Result<()> {
    let transfer = create(main, main, separator, sources)?;
    transfer.fill_choices(settings);
    set_text(transfer.control(ID_TARGET), suggested);
    // Contents scattered over a folder are hard to collect again.
    transfer.send(ID_OWN_FOLDER, BM_SETCHECK, 1, 0);
    transfer.offer_packers(settings);
    transfer.set_modal(true);
    transfer.show(Page::Ask);
    Ok(())
}

/// Starts without asking, for a rename.
pub fn start(main: HWND, separator: &str, sources: Sources, to: Destination) -> Result<()> {
    create(main, main, separator, sources)?.begin(to, Links::Keep, None);
    Ok(())
}

/// Deletes `names` in `folder`, which is in an archive, for good. The user
/// has agreed.
pub fn delete(
    main: HWND,
    separator: &str,
    folder: PathBuf,
    names: Vec<OsString>,
    archives: Arc<Archives>,
) -> Result<()> {
    let sources = Sources {
        operation: Operation::Copy,
        folder: folder.clone(),
        names: names.clone(),
        incomplete: false,
        unpacking: None,
        packing: Some(IntoArchive {
            archives: archives.clone(),
            name: None,
        }),
        count: None,
        folders: Vec::new(),
    };
    let transfer = create(main, main, separator, sources)?;
    set_text(transfer.hwnd, "Delete");
    transfer.deletes.set(true);
    transfer.into.replace(archives.archive_of(&folder));
    let left = transfer.left.clone();
    transfer.work(move || {
        Mail::Ready(match archives.deletion(&folder, &names) {
            Ok((steps, remains)) => {
                let gone = (remains != folder).then_some(remains);
                *left.lock().unwrap_or_else(|e| e.into_inner()) = gone;
                Ok((steps, None))
            }
            Err(error) => Err(error.to_string()),
        })
    });
    Ok(())
}

/// Carries out a reviewed comparison for the window `owner`, which gets
/// `WM_APP_SYNCED` afterwards.
pub fn synchronize(main: HWND, owner: HWND, separator: &str, plan: sync_plan::Plan) -> Result<()> {
    let [left, right] = plan.roots().clone();
    let sources = Sources {
        operation: Operation::Copy,
        folder: left,
        names: Vec::new(),
        incomplete: false,
        unpacking: None,
        packing: None,
        count: None,
        folders: Vec::new(),
    };
    let transfer = create(main, owner, separator, sources)?;
    set_text(transfer.hwnd, "Synchronize");
    transfer.target.replace(right);
    transfer.work(move || {
        let ready = plan.steps();
        if ready.left_out.is_empty() {
            return Mail::Ready(Ok((ready.steps, None)));
        }
        let mut lines = String::new();
        for (path, why) in ready.left_out.iter().take(refusals_shown()) {
            lines.push_str(&format!("\n{}: {why}", path.shown()));
        }
        if ready.left_out.len() > refusals_shown() {
            let more = ready.left_out.len() - refusals_shown();
            lines.push_str(&format!("\nand {more} more"));
        }
        let changed = "changed after the comparison";
        Mail::Ready(if ready.steps.steps.is_empty() {
            Err(format!("the folders {changed}.\n{lines}"))
        } else {
            let question = format!(
                "Some folders {changed}. These items are left out:{lines}\n\nGo on with the rest?"
            );
            Ok((ready.steps, Some(question)))
        })
    });
    Ok(())
}

/// Gives these windows their dialog keys; `true` means the message was
/// handled. Call for every message before translating it.
pub fn translate(msg: &MSG) -> bool {
    let open = OPEN.with_borrow(Clone::clone);
    // SAFETY: `msg` came from GetMessageW; only messages for a visible live
    // window of this thread, or its children, are taken.
    open.into_iter().any(|hwnd| unsafe {
        IsWindowVisible(hwnd).as_bool()
            && (hwnd == msg.hwnd || IsChild(hwnd, msg.hwnd).as_bool())
            && (transfer_of(hwnd).is_some_and(|t| t.on_key(msg))
                || IsDialogMessageW(hwnd, msg).as_bool())
    })
}

/// Whether a job is running (or about to).
pub fn running() -> bool {
    each(|t| {
        matches!(
            *t.phase.borrow(),
            Phase::Running(_) | Phase::Working | Phase::Waiting
        )
    })
    .into_iter()
    .any(|busy| busy)
}

/// Those that take something from, or bring something to, what `there` says.
pub fn using(there: &dyn Fn(&Path) -> bool) -> Vec<usize> {
    each(|t| {
        let busy = !matches!(&*t.phase.borrow(), Phase::Ask | Phase::Report);
        let used = there(&t.sources.folder) || there(&t.target.borrow());
        (busy && used).then_some(t.hwnd.0 as usize)
    })
    .into_iter()
    .flatten()
    .collect()
}

/// Stops these.
pub fn stop(ids: &[usize]) {
    let these = |t: &Transfer| ids.contains(&(t.hwnd.0 as usize));
    each(|t| these(t).then(|| t.drop_waiting()));
    each(|t| these(t).then(|| t.stop()));
}

/// Stops every job. They end soon after, and say so to the main window.
pub fn cancel_all() {
    // Those waiting first, or the next would start.
    each(Transfer::drop_waiting);
    each(Transfer::stop);
}

/// Starts the waiting transfers whose turn it is.
fn start_next() {
    let open = OPEN.with_borrow(Clone::clone);
    let (mut transfers, mut queue) = (Vec::new(), Vec::new());
    for transfer in open.into_iter().filter_map(transfer_of) {
        let waiting = match &*transfer.phase.borrow() {
            Phase::Ask | Phase::Report => continue,
            Phase::Waiting => true,
            Phase::Working | Phase::Review(_) | Phase::Running(_) => false,
        };
        transfers.push(transfer);
        queue.push(Queued {
            work: transfer.touches(),
            waiting,
        });
    }
    if !queue.iter().any(|one| one.waiting) {
        return;
    }
    let at_once = tuning::numbers().transfers_at_once as usize;
    for index in parallel::next(&queue, at_once) {
        transfers[index].start_waiting();
    }
}

/// A transfer for the list of background transfers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Its window, as a number.
    pub id: usize,
    pub verb: &'static str,
    pub from: String,
    pub to: String,
    pub state: String,
    pub percent: u32,
    /// Without a window of its own.
    pub background: bool,
    pub waiting: bool,
    pub paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Pause,
    /// Without waiting for those before it.
    Start,
    /// In a window of its own again.
    Show,
    Cancel,
}

/// All that run or wait, in their order.
pub fn lines() -> Vec<Line> {
    each(Transfer::line).into_iter().flatten().collect()
}

pub fn control(id: usize, what: Control) {
    let hwnd = HWND(id as *mut _);
    // It may have ended since it was listed.
    if !OPEN.with_borrow(|open| open.contains(&hwnd)) {
        return;
    }
    let Some(transfer) = transfer_of(hwnd) else {
        return;
    };
    match what {
        Control::Pause => transfer.toggle_pause(),
        Control::Start => transfer.start_waiting(),
        Control::Show => transfer.to_front(),
        Control::Cancel => transfer.command(ID_CANCEL),
    }
}

/// Stops every job and waits, but not for long: Windows is shutting down.
pub fn cancel_and_wait(limit: Duration) {
    cancel_all();
    let until = Instant::now() + limit;
    let busy = || {
        each(|t| matches!(&*t.phase.borrow(), Phase::Running(job) if job.report().is_none()))
            .into_iter()
            .any(|busy| busy)
    };
    while busy() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn each<T>(call: impl Fn(&Transfer) -> T) -> Vec<T> {
    let open = OPEN.with_borrow(Clone::clone);
    open.into_iter().filter_map(transfer_of).map(call).collect()
}

fn create<'a>(main: HWND, owner: HWND, separator: &str, sources: Sources) -> Result<&'a Transfer> {
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None)? };
    let title = match sources.operation {
        _ if sources.whole() => w!("Unpack"),
        _ if sources.packs() => w!("Pack"),
        Operation::Copy => w!("Copy"),
        Operation::Move => w!("Move"),
    };
    // SAFETY: the class is registered; strings outlive the calls; children
    // are created on the window made here.
    let (hwnd, controls) = unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            title,
            // Without WS_CLIPCHILDREN: a frame does not paint what is in it.
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            0,
            0,
            0,
            0,
            Some(owner),
            None,
            Some(instance.into()),
            None,
        )?;
        let text = SS_NOPREFIX | SS_EDITCONTROL;
        let tab = WS_TABSTOP.0;
        let check = tab | BS_AUTOCHECKBOX;
        let radio = tab | BS_AUTORADIOBUTTON;
        let report = tab | WS_VSCROLL.0 | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32;
        let list = tab | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS;
        let ok = tab | BS_DEFPUSHBUTTON;
        // In tab order.
        let drop = tab | WS_VSCROLL.0 | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32;
        let choice = tab | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32;
        let path = SS_NOPREFIX | SS_PATHELLIPSIS;
        let specs: Vec<(u16, PCWSTR, PCWSTR, u32)> = vec![
            (ID_LABEL, WC_STATICW, w!(""), text),
            (ID_TARGET, WC_COMBOBOXW, w!(""), drop),
            (ID_NEW_FOLDER, WC_BUTTONW, w!("+ F7"), tab),
            (
                ID_TYPE_LABEL,
                WC_STATICW,
                w!("Only files of this t&ype:"),
                0,
            ),
            (ID_TYPE, WC_COMBOBOXW, w!(""), drop),
            (ID_TYPES, WC_BUTTONW, w!("+ F8"), tab),
            (ID_COUNT, WC_STATICW, w!(""), SS_RIGHT | SS_NOPREFIX),
            (
                ID_OWN_FOLDER,
                WC_BUTTONW,
                w!("Into a &folder with the archive's name"),
                check,
            ),
            (ID_PATHS, WC_BUTTONW, w!("Keep relative &folders"), check),
            (
                ID_MOVE_IN,
                WC_BUTTONW,
                w!("&Move to archive (delete the files when packed)"),
                check,
            ),
            (
                ID_SEPARATE,
                WC_BUTTONW,
                w!("Create &separate archives, one per file or folder"),
                check,
            ),
            (ID_LEVEL_LABEL, WC_STATICW, w!("Compression &rate:"), 0),
            (ID_LEVEL, WC_COMBOBOXW, w!(""), choice),
            (ID_PACKER_BOX, WC_BUTTONW, w!("Packer"), BS_GROUPBOX),
            (ID_PACKERS[0], WC_BUTTONW, w!("&ZIP"), radio | WS_GROUP.0),
            (ID_PACKERS[1], WC_BUTTONW, w!("&7z"), radio),
            (ID_PACKERS[2], WC_BUTTONW, w!("RAR"), radio),
            (ID_PACKERS[3], WC_BUTTONW, w!("&TAR"), radio),
            (ID_PACKERS[4], WC_BUTTONW, w!("T&GZ"), radio),
            (ID_PACKERS[5], WC_BUTTONW, w!("G&Z (one file)"), radio),
            (
                ID_PERMISSIONS,
                WC_BUTTONW,
                w!("Copy NTFS &permissions (may need administrator rights)"),
                check,
            ),
            (
                ID_VERIFY,
                WC_BUTTONW,
                w!("&Verify (compare contents after copying)"),
                check,
            ),
            (ID_LIST, WC_LISTVIEWW, w!(""), list | WS_GROUP.0),
            (ID_OVERWRITE, WC_BUTTONW, w!("&Overwrite"), tab),
            (ID_OVERWRITE_ALL, WC_BUTTONW, w!("Overwrite &all"), tab),
            (ID_OLDER, WC_BUTTONW, w!("Overwrite ol&der"), tab),
            (ID_SKIP, WC_BUTTONW, w!("&Skip"), tab),
            (ID_BOTH, WC_BUTTONW, w!("&Keep both"), tab),
            (ID_USE_PATHS, WC_BUTTONW, w!("Keep &folders"), tab),
            (ID_NEW_NAMES, WC_BUTTONW, w!("Change &names"), tab),
            (ID_DETAIL, WC_STATICW, w!(""), SS_CENTER | SS_NOPREFIX),
            (ID_FROM, WC_STATICW, w!(""), path),
            (ID_TO, WC_STATICW, w!(""), path),
            (ID_BAR, PROGRESS_CLASS, w!(""), 0),
            (ID_SHARE, WC_STATICW, w!(""), SS_CENTER | SS_NOPREFIX),
            (ID_RATE, WC_STATICW, w!(""), SS_CENTER | SS_NOPREFIX),
            (ID_FILES, WC_STATICW, w!(""), SS_NOPREFIX),
            (ID_BYTES, WC_STATICW, w!(""), SS_RIGHT | SS_NOPREFIX),
            (ID_PAUSE, WC_BUTTONW, w!("&Pause"), tab),
            (ID_REPORT, WC_EDITW, w!(""), report),
            (ID_RETRY, WC_BUTTONW, w!("&Retry"), tab),
            (ID_PASS, WC_BUTTONW, w!("&Skip"), tab),
            (ID_PASS_ALL, WC_BUTTONW, w!("Skip &all"), tab),
            (ID_OK, WC_BUTTONW, w!("OK"), ok),
            (ID_QUEUE, WC_BUTTONW, w!("F2 &Queue"), tab),
            (ID_CANCEL, WC_BUTTONW, w!("Cancel"), tab),
            (ID_BACKGROUND, WC_BUTTONW, w!("&Background"), tab),
            (
                ID_ADVANCED,
                WC_BUTTONW,
                w!("&Advanced options"),
                check | BS_PUSHLIKE,
            ),
            (ID_LINE, WC_STATICW, w!(""), SS_ETCHEDHORZ),
            (
                ID_RULE_LABEL,
                WC_STATICW,
                w!("&When a file is there already:"),
                0,
            ),
            (ID_RULE, WC_COMBOBOXW, w!(""), choice),
            (ID_SAVE, WC_BUTTONW, w!("Save as &default"), tab),
            (
                ID_UNREADABLE,
                WC_BUTTONW,
                w!("Skip all which cannot be opened for &reading"),
                check,
            ),
            (
                ID_PROTECTED,
                WC_BUTTONW,
                w!("Overwrite read-&only files, too"),
                check,
            ),
            (
                ID_ALL_FOLDERS,
                WC_BUTTONW,
                w!("Copy to all &marked folders in the target panel"),
                check,
            ),
            (
                ID_LINKS,
                WC_BUTTONW,
                w!("&Leave out junctions and symbolic links"),
                check,
            ),
            (
                ID_STORAGE,
                WC_BUTTONW,
                w!("Keep &sparse and compressed files so"),
                check,
            ),
            (
                ID_HARD_LINKS,
                WC_BUTTONW,
                w!("Keep &hard links between copied files"),
                check,
            ),
            (0, WC_STATICW, w!(""), 0),
        ];
        let mut controls = Vec::new();
        for (id, class, caption, style) in specs {
            let edge = matches!(id, ID_LIST | ID_REPORT);
            let control = CreateWindowExW(
                if edge {
                    WS_EX_CLIENTEDGE
                } else {
                    WINDOW_EX_STYLE::default()
                },
                class,
                caption,
                WS_CHILD | WINDOW_STYLE(style),
                0,
                0,
                0,
                0,
                Some(hwnd),
                Some(HMENU(usize::from(id) as *mut _)),
                Some(instance.into()),
                None,
            )?;
            match id {
                ID_LIST => accessible::name(control, "Files in the way"),
                ID_BAR => {
                    accessible::name(control, "Progress");
                    // Removed in the bar's WM_NCDESTROY.
                    let _ = SetWindowSubclass(control, Some(bar_proc), 0, 0);
                }
                ID_TARGET => accessible::name(control, "To"),
                ID_NEW_FOLDER => accessible::name(control, "New folder, F7"),
                ID_TYPES => accessible::name(control, "Choose a type, F8"),
                ID_LEVEL => accessible::name(control, "Compression rate"),
                ID_REPORT => accessible::name(control, "Report"),
                _ => {}
            }
            controls.push((id, control));
        }
        (hwnd, controls)
    };
    let sync = owner != main;
    let transfer = Box::new(Transfer {
        hwnd,
        main,
        owner,
        sync,
        deletes: Cell::new(false),
        left: Arc::default(),
        untold: Cell::new(sync),
        left_out: Cell::new(false),
        separator: separator.to_owned(),
        target: RefCell::new(sources.folder.clone()),
        sources,
        renamed: RefCell::new(None),
        into: RefCell::new(None),
        phase: RefCell::new(Phase::Ask),
        page: Cell::new(Page::None),
        options: Cell::new(Options::default()),
        request: RefCell::new(None),
        rule: Cell::default(),
        copy: RefCell::default(),
        pack: Cell::new((pack::LEVEL, false)),
        background: Cell::new(false),
        apart: Cell::new(false),
        unread: RefCell::default(),
        meter: RefCell::default(),
        brief: Cell::new(false),
        share: Cell::new(0.0),
        same_names: Cell::new(false),
        odd_names: Cell::new(false),
        mailbox: Arc::default(),
        cancel: Arc::default(),
        since: Cell::new(Instant::now()),
        guard: Cell::new(None),
        modal: Cell::new(false),
        placed: Cell::default(),
        font: Cell::new(HFONT::default()),
        last_focus: Cell::new(None),
        controls,
    });
    // SAFETY: the pointer stays valid until WM_NCDESTROY takes it back,
    // which only happens from the message loop (WM_APP_GONE), never while a
    // caller of this function uses the reference.
    let transfer = unsafe {
        let raw = Box::into_raw(transfer);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        &*raw
    };
    OPEN.with_borrow_mut(|open| open.push(hwnd));
    crate::ui::skin::dress(hwnd);
    transfer.fill_columns();
    transfer.update_font();
    Ok(transfer)
}

/// Draws the progress bar with its speeds; for everything else, such as
/// what screen readers ask, it stays the bar of Windows.
unsafe extern "system" fn bar_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            // SAFETY: asks for the parent of a live window.
            let parent = unsafe { GetParent(hwnd) }.unwrap_or_default();
            if let Some(transfer) = transfer_of(parent)
                && let Ok(meter) = transfer.meter.try_borrow()
            {
                meter.paint(hwnd, transfer.share.get());
                return LRESULT(0);
            }
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_NCDESTROY => {
            // SAFETY: removes the subclass installed at creation.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(bar_proc), id) };
        }
        _ => {}
    }
    // SAFETY: hands the message on unchanged.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn transfer_of<'a>(hwnd: HWND) -> Option<&'a Transfer> {
    // SAFETY: zero, or the pointer stored by `create`, valid until
    // WM_NCDESTROY clears it.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Transfer).as_ref() }
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_GONE => {
            // SAFETY: destroys this thread's window.
            let _ = unsafe { DestroyWindow(hwnd) };
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            OPEN.with_borrow_mut(|open| open.retain(|&h| h != hwnd));
            // SAFETY: takes back the box stored by `create`; nothing else
            // refers to it once the userdata is cleared. Dropping it stops
            // the planner and the job.
            unsafe {
                let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Transfer;
                if !ptr.is_null() {
                    let transfer = Box::from_raw(ptr);
                    transfer.cancel.store(true, Ordering::Relaxed);
                    let _ = DeleteObject(HGDIOBJ(transfer.font.get().0));
                }
            }
            start_next();
        }
        _ => {}
    }
    let handled = transfer_of(hwnd).and_then(|t| t.handle(msg, wparam, lparam));
    // SAFETY: forwards unhandled messages to the default procedure.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

fn set_text(hwnd: HWND, text: &str) {
    // Setting the same again would flicker.
    if crate::app::panel_view::window_text(hwnd) == text {
        return;
    }
    // SAFETY: sets the text of a live window; the string outlives the call.
    let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(text)) };
}

fn enable(hwnd: HWND, on: bool) {
    // SAFETY: enables or disables a live window of this thread.
    let _ = unsafe { EnableWindow(hwnd, on) };
}

fn focus(hwnd: HWND) {
    // SAFETY: focuses a live window of this thread.
    let _ = unsafe { SetFocus(Some(hwnd)) };
}

/// Lets a waiting thread put `mail` where the window finds it.
fn deliver(target: usize, mailbox: &Mutex<Option<Mail>>, mail: Mail) {
    *mailbox.lock().unwrap_or_else(|e| e.into_inner()) = Some(mail);
    post(target, WM_APP_MAIL);
}

fn post(target: usize, message: u32) {
    // SAFETY: posting to a destroyed window fails harmlessly.
    let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), message, WPARAM(0), LPARAM(0)) };
}

fn describe(kind: NodeKind, stamp: plan::Stamp) -> String {
    let what = match kind {
        NodeKind::File => human_bytes(stamp.size),
        NodeKind::Folder => "folder".to_owned(),
        NodeKind::Link => "link".to_owned(),
    };
    match stamp.modified {
        Some(time) => format!("{}  {what}", format::date_time(time)),
        None => what,
    }
}

/// Whether nothing goes on because the server is gone for the moment.
fn waits_for_server(progress: &Progress) -> bool {
    crate::remote::ssh::is_waiting(&progress.current)
        || crate::remote::ssh::is_waiting(&progress.target)
}

/// How long the window waits for a server to tell what a typed path is.
const SERVER_ANSWER: Duration = Duration::from_secs(5);

/// Reads a typed destination. One on a server is looked up only where that
/// matters, and from another thread, as it may have to sign in again and ask
/// for something. Planning checks the rest.
fn find_destination(
    base: &Path,
    folder: &Path,
    names: &[OsString],
    typed: &str,
) -> std::result::Result<Destination, String> {
    let path = ferrum_core::panel::location::resolve_input(Some(base), typed);
    let Some(server) = path.filter(|path| device::is_server(path)) else {
        return plan::destination_from(base, folder, names, typed);
    };
    let is_folder = typed.trim().trim_matches('"').trim().ends_with(['\\', '/']);
    if is_folder || names.len() != 1 {
        return Ok(Destination::Folder(server));
    }
    let (base, folder) = (base.to_path_buf(), folder.to_path_buf());
    let (names, typed) = (names.to_vec(), typed.to_owned());
    let found = crate::files::probe::within(SERVER_ANSWER, move || {
        plan::destination_from(&base, &folder, &names, &typed)
    });
    found.unwrap_or_else(|| {
        let name = device::name_of(&server).unwrap_or_default();
        Err(format!(
            "{name} does not answer yet. Try again in a moment."
        ))
    })
}

fn refusals(refused: &[Refusal]) -> String {
    let mut text = String::new();
    for refusal in refused.iter().take(refusals_shown()) {
        text.push_str(&format!("\n{}: {}", refusal.path.shown(), refusal.reason));
    }
    if refused.len() > refusals_shown() {
        text.push_str(&format!("\nand {} more", refused.len() - refusals_shown()));
    }
    text
}

impl Transfer {
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_COMMAND if wparam.0 >> 16 == 0 => {
                if self.guard.get().is_none_or(|since| {
                    since.elapsed() >= tuning::ms(tuning::numbers().transfer_guard_ms)
                }) {
                    self.command((wparam.0 & 0xFFFF) as u16);
                }
            }
            WM_CLOSE => self.command(ID_CANCEL),
            WM_SYSCOMMAND if wparam.0 as u32 & 0xFFF0 == SC_MINIMIZE => {
                self.command(ID_BACKGROUND);
            }
            WM_APP_MAIL => {
                let mail = self
                    .mailbox
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                match mail {
                    Some(Mail::Planned(result)) => self.planned(result),
                    Some(Mail::Locked(archive, why)) => self.unlock(&archive, why),
                    Some(Mail::Ready(result)) => self.ready(result),
                    None => {}
                }
            }
            WM_APP_JOB => self.on_job(),
            WM_TIMER if wparam.0 == TICK => self.tick(),
            // Like a dialog: the focus comes back to the control that had it.
            WM_ACTIVATE => {
                // SAFETY: focus calls on this thread's windows.
                unsafe {
                    if wparam.0 & 0xFFFF == 0 {
                        let focused = GetFocus();
                        if IsChild(self.hwnd, focused).as_bool() {
                            self.last_focus.set(Some(focused));
                        }
                    } else if let Some(target) = self.last_focus.get()
                        && IsWindowVisible(target).as_bool()
                    {
                        let _ = SetFocus(Some(target));
                    }
                }
            }
            WM_NOTIFY => {
                // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
                let header = unsafe { &*(lparam.0 as *const NMHDR) };
                if header.code != LVN_GETDISPINFOW {
                    return None;
                }
                // SAFETY: for LVN_GETDISPINFOW lParam is an NMLVDISPINFOW
                // that the list owns for this call.
                self.fill_row(unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) });
            }
            WM_DPICHANGED => {
                self.update_font();
                self.layout(self.page.get());
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn command(&self, id: u16) {
        match (self.page.get(), id) {
            (Page::Ask, ID_OK) => self.accept(false),
            (Page::Ask, ID_QUEUE) => self.accept(true),
            (Page::Ask, ID_NEW_FOLDER) => self.type_new_folder(),
            (Page::Ask, ID_TYPES) => self.offer_types(),
            (Page::Ask, ID_ADVANCED) => {
                self.copy.borrow_mut().advanced = self.checked(ID_ADVANCED);
                self.save_choices();
                self.layout(Page::Ask);
                self.stay_on_screen();
            }
            (Page::Ask, ID_SAVE) => {
                self.remember_options();
                self.save_choices();
                set_text(self.control(ID_SAVE), "Saved");
            }
            (Page::Ask, ID_SEPARATE) => {
                self.allow_packers();
                self.name_archive();
            }
            (Page::Ask, id) if ID_PACKERS.contains(&id) => {
                self.allow_packers();
                self.name_archive();
            }
            (Page::Progress, ID_PAUSE) => self.toggle_pause(),
            (Page::Progress, ID_BACKGROUND) => self.to_background(),
            // Accepted already; the plan is on its way.
            (Page::Review, ID_OK) => self.proceed(),
            (Page::Review, ID_OVERWRITE) => self.choose(Choice::Overwrite, false),
            (Page::Review, ID_OVERWRITE_ALL) => {
                self.choose(Choice::Overwrite, true);
                // Unless there is something that cannot be overwritten.
                self.proceed();
            }
            (Page::Review, ID_OLDER) => self.choose(Choice::OverwriteOlder, false),
            (Page::Review, ID_SKIP) => self.choose(Choice::Skip, false),
            (Page::Review, ID_USE_PATHS) => self.plan_again(|request| request.keep_paths = true),
            (Page::Review, ID_NEW_NAMES) => self.plan_again(|request| request.new_names = true),
            (Page::Review, ID_BOTH) => self.choose(Choice::KeepBoth, false),
            // Enter: Retry is the default.
            (Page::Question, ID_RETRY | ID_OK) => self.answer(Answer::Retry),
            (Page::Question, ID_PASS) => self.answer(Answer::Skip),
            (Page::Question, ID_PASS_ALL) => self.answer(Answer::SkipAll),
            (Page::Report, ID_OK | ID_CANCEL) => self.close(),
            (_, ID_CANCEL) => {
                self.stop();
                let running = matches!(*self.phase.borrow(), Phase::Running(_));
                if running {
                    set_text(self.control(ID_DETAIL), "Stopping...");
                    enable(self.control(ID_PAUSE), false);
                    enable(self.control(ID_CANCEL), false);
                } else {
                    self.close();
                }
            }
            _ => {}
        }
    }

    fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Phase::Running(job) = &*self.phase.borrow() {
            job.cancel();
        }
    }

    /// Hides the window, gives the main window back and destroys this one
    /// from the message loop.
    fn close(&self) {
        // Enabled first, or Windows would activate another program.
        self.set_modal(false);
        self.page.set(Page::None);
        // SAFETY: calls on live windows of this thread.
        unsafe {
            if GetForegroundWindow() == self.hwnd {
                let _ = SetForegroundWindow(self.owner);
            }
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.tell(SYNC_NOT_RUN);
        post(self.hwnd.0 as usize, WM_APP_GONE);
    }

    /// Tells the owner, once, how the synchronization ended.
    fn tell(&self, how: usize) {
        if self.untold.replace(false) {
            // SAFETY: posting to a destroyed window fails harmlessly.
            let _ =
                unsafe { PostMessageW(Some(self.owner), WM_APP_SYNCED, WPARAM(how), LPARAM(0)) };
        }
    }

    fn set_modal(&self, on: bool) {
        if self.modal.replace(on) != on {
            enable(self.main, !on);
        }
    }

    fn accept(&self, queued: bool) {
        if !matches!(*self.phase.borrow(), Phase::Ask) {
            return;
        }
        let edit = self.control(ID_TARGET);
        let typed = crate::app::expand_environment(&crate::app::panel_view::window_text(edit));
        let plain = typed.trim().trim_matches('"').trim().to_owned();
        // Several files come out of an archive, so they need a folder.
        let typed = if self.sources.whole() && !plain.is_empty() {
            format!("{plain}\\")
        } else {
            typed
        };
        let base = self.sources.base();
        let (folder, names) = (&self.sources.folder, &self.sources.names);
        let to = self
            .archive_target(&base, &typed)
            .unwrap_or_else(|| Ok((find_destination(&base, folder, names, &typed)?, None)));
        match to {
            Ok((to, into)) => {
                let verify = if self.checked(ID_VERIFY) {
                    Verify::Contents
                } else {
                    Verify::SizeAndTime
                };
                let keep = Keep {
                    permissions: self.checked(ID_PERMISSIONS),
                    storage: self.checked(ID_STORAGE),
                    hard_links: self.checked(ID_HARD_LINKS),
                };
                self.options.set(Options {
                    verify,
                    keep,
                    skip_unreadable: self.checked(ID_UNREADABLE),
                    replace_protected: self.checked(ID_PROTECTED),
                });
                self.rule.set(self.chosen_rule());
                let links = if self.checked(ID_LINKS) {
                    Links::Skip
                } else {
                    Links::Keep
                };
                let types = crate::app::panel_view::window_text(self.control(ID_TYPE));
                {
                    let mut copy = self.copy.borrow_mut();
                    CopySettings::remember(&mut copy.targets, &plain);
                    CopySettings::remember(&mut copy.types, &types);
                }
                if self.sources.packs() {
                    let level = self.send(ID_LEVEL, CB_GETCURSEL, 0, 0).clamp(0, 9) as u8;
                    self.pack.set((level, self.checked(ID_MOVE_IN)));
                    let mut copy = self.copy.borrow_mut();
                    copy.packer = self.packer();
                    copy.pack_level = level;
                }
                self.save_choices();
                let separate = into.clone().filter(|_| self.separate());
                let mut request = self.request(to, links, into);
                request.only = (!types.trim().is_empty()).then(|| Mask::parse(&types));
                if let Some(archive) = separate {
                    return self.pack_each(&request, &archive, queued);
                }
                if self.checked(ID_ALL_FOLDERS) && !self.sources.folders.is_empty() {
                    request.into = None;
                    request.destination = Destination::Folder(self.sources.folders[0].clone());
                    self.copy_to_others(&request, queued);
                }
                if queued {
                    self.wait(request);
                    self.background.set(true);
                    self.leave_window();
                    crate::window::background::changed(self.main);
                    start_next();
                } else {
                    self.adopt(&request);
                    self.plan(request);
                }
            }
            Err(message) => {
                self.warn(&message);
                focus(edit);
            }
        }
    }

    /// Reads a typed destination that is an archive or in one; `None` when
    /// it is neither.
    fn archive_target(&self, base: &Path, typed: &str) -> Option<IntoResult> {
        let mut path = ferrum_core::panel::location::resolve_input(Some(base), typed)?;
        let end = typed.trim().trim_matches('"').trim();
        let folder = end.ends_with(['\\', '/']);
        if let Some(name) = self.sources.packing.as_ref().and_then(|p| p.name.as_ref()) {
            if folder || path.is_dir() {
                path.push(name);
            }
            let file = path.file_name()?.to_owned();
            // The name decides, whatever button is pressed.
            let format = match Format::of(&file) {
                Some(format) => format,
                None if archive::is_archive_name(&file) => {
                    let known = "Archives can be written as ZIP, 7z, RAR, TAR, TGZ and GZ.";
                    return Some(Err(known.to_owned()));
                }
                None => {
                    let mut file = file;
                    file.push(self.packer().ending());
                    path.set_file_name(file);
                    self.packer()
                }
            };
            if !self.can_use(format) {
                return Some(Err(match format {
                    Format::Rar => {
                        "RAR archives are packed by the program Rar. Set its folder in Options > Settings > \
                         Programs, or choose another packer."
                    }
                    _ => "A .gz file holds one file. Choose TGZ for several files or for folders.",
                }
                .to_owned()));
            }
            let can_add = matches!(format, Format::Zip | Format::Rar);
            if !can_add && !self.separate() && path.exists() {
                return Some(Err(format!(
                    "{} is there already. Files can only be added to ZIP and RAR archives. \
                     Choose another name, or delete it first.",
                    path.shown()
                )));
            }
            return Some(Ok((Destination::Folder(path.clone()), Some(path))));
        }
        let (found, inside) = archive::locate(&path)?;
        let onto = inside.as_os_str().is_empty() && !folder && self.sources.names.len() == 1;
        if !onto {
            let name = found.file_name().unwrap_or_default();
            if !archive::can_change(name) {
                return Some(Err(ONLY_ZIP.to_owned()));
            }
            let archives = self.sources.packing.as_ref().map(|p| &p.archives);
            if Format::of(name) == Some(Format::Rar) && archives.is_some_and(|a| a.rar().is_none())
            {
                return Some(Err(NEEDS_RAR.to_owned()));
            }
        }
        if self.sources.names.len() != 1 {
            return Some(
                self.may_pack()
                    .map(|_| (Destination::Folder(path), Some(found))),
            );
        }
        if onto {
            // One file onto another, as anywhere else.
            return None;
        }
        Some(self.may_pack().and_then(|archives| {
            let parent = path.parent().unwrap_or(&path);
            let there = path.file_name().map(|last| archives.stat(parent, last));
            let is_folder = match there {
                _ if folder => true,
                Some(Ok(Some(entry))) => entry.is_dir(),
                Some(Err(error)) => return Err(format!("{}: {error}", found.shown())),
                _ => false,
            };
            let to = if is_folder {
                Destination::Folder(path.clone())
            } else {
                let last = path.file_name().unwrap_or_default().to_string_lossy();
                if let Some(problem) = fileops::name_problem(&last) {
                    return Err(problem);
                }
                Destination::As(path.clone())
            };
            Ok((to, Some(found)))
        }))
    }

    fn packer(&self) -> Format {
        let on = ID_PACKERS.iter().position(|id| self.checked(*id));
        Format::ALL[on.unwrap_or(0)]
    }

    fn separate(&self) -> bool {
        self.sources.packs() && self.checked(ID_SEPARATE)
    }

    /// Whether these files can be packed so, on this computer.
    fn can_use(&self, format: Format) -> bool {
        match format {
            Format::Rar => self
                .sources
                .packing
                .as_ref()
                .is_some_and(|p| p.archives.rar().is_some()),
            Format::Gz => {
                let (files, folders, _) = self.sources.count.unwrap_or_default();
                folders == 0 && (files == 1 || self.separate())
            }
            _ => true,
        }
    }

    /// Fills in the packers when the question is about an archive.
    fn offer_packers(&self, settings: &CopySettings) {
        if !self.sources.packs() {
            return;
        }
        for level in 0..=9 {
            let text = match level {
                0 => "0 (only store)".to_owned(),
                9 => "9 (smallest)".to_owned(),
                _ => level.to_string(),
            };
            self.add_line(ID_LEVEL, &text);
        }
        self.send(ID_LEVEL, CB_SETCURSEL, settings.pack_level.into(), 0);
        self.choose_packer(settings.packer);
        if settings.packer == Format::Rar && !self.can_use(Format::Rar) {
            self.choose_packer(Format::Zip);
        }
        enable(self.control(ID_SEPARATE), self.sources.names.len() > 1);
        self.allow_packers();
        self.name_archive();
    }

    fn choose_packer(&self, format: Format) {
        for (id, one) in ID_PACKERS.into_iter().zip(Format::ALL) {
            self.send(id, BM_SETCHECK, usize::from(one == format), 0);
        }
    }

    fn allow_packers(&self) {
        for (id, format) in ID_PACKERS.into_iter().zip(Format::ALL) {
            // Without its program RAR says so when it is used.
            let on = format == Format::Rar || self.can_use(format);
            enable(self.control(id), on);
        }
        if self.packer() == Format::Gz && !self.can_use(Format::Gz) {
            self.choose_packer(Format::TarGz);
        }
        enable(self.control(ID_LEVEL), self.packer() != Format::Tar);
    }

    /// Gives the typed archive the ending of the chosen packer. Separate
    /// ones are shown as a star, as each gets the name of what is in it.
    fn name_archive(&self) {
        let field = self.control(ID_TARGET);
        let typed = crate::app::panel_view::window_text(field);
        let typed = typed.trim().trim_matches('"');
        let at = typed.rfind(['\\', '/']).map_or(0, |at| at + 1);
        let (folder, name) = typed.split_at(at);
        let suggested = self
            .sources
            .packing
            .as_ref()
            .and_then(|p| p.name.as_deref());
        let own = archive::stem(suggested.unwrap_or_default());
        let single = match &self.sources.names[..] {
            [name] => Path::new(name).file_name().map(|n| n.to_string_lossy()),
            _ => None,
        };
        let format = self.packer();
        let base = archive::stem(name);
        // "notes.txt" becomes notes.zip, but notes.txt.gz.
        let ours = base.is_empty() || base == "*" || Some(base) == single.as_deref();
        let base = match &single {
            _ if self.separate() => "*",
            Some(single) if format == Format::Gz && (ours || base == own) => single,
            _ if ours => own,
            _ => base,
        };
        set_text(field, &format!("{folder}{base}{}", format.ending()));
    }

    /// Packs each file and folder into an archive of its own, one after the
    /// other.
    fn pack_each(&self, request: &Request, like: &Path, queued: bool) {
        let format = like.file_name().and_then(Format::of).unwrap_or(Format::Zip);
        let folder = like.parent().unwrap_or(like);
        let mut taken = HashSet::new();
        for name in &self.sources.names {
            let full = Path::new(name)
                .file_name()
                .unwrap_or(name)
                .to_string_lossy();
            let short = archive_name(&self.sources.folder, std::slice::from_ref(name));
            let mut base = match format {
                Format::Gz => full.clone().into_owned(),
                _ => archive::stem(&short).to_owned(),
            };
            if !taken.insert(base.to_lowercase()) {
                // notes.txt and notes.md, or the same name in two folders.
                base = full.clone().into_owned();
                let mut number = 2;
                while !taken.insert(base.to_lowercase()) {
                    base = format!("{full} ({number})");
                    number += 1;
                }
            }
            let archive = folder.join(format!("{base}{}", format.ending()));
            let sources = Sources {
                names: vec![name.clone()],
                count: None,
                ..self.sources.clone()
            };
            match create(self.main, self.main, &self.separator, sources) {
                Ok(other) => {
                    other.options.set(self.options.get());
                    other.rule.set(self.rule.get());
                    other.pack.set(self.pack.get());
                    other.background.set(queued);
                    other.wait(Request {
                        names: vec![name.clone()],
                        destination: Destination::Folder(archive.clone()),
                        into: Some(archive),
                        ..request.clone()
                    });
                }
                Err(error) => {
                    self.warn(&format!("Cannot pack {full}:\n{}", error.message()));
                }
            }
        }
        self.phase.replace(Phase::Report);
        self.close();
        crate::window::background::changed(self.main);
        start_next();
    }

    fn may_pack(&self) -> std::result::Result<Arc<Archives>, String> {
        match &self.sources.packing {
            Some(packing) => Ok(packing.archives.clone()),
            None if self.sources.unpacking.is_some() => Err(
                "Files in an archive cannot go straight into another one. Copy them to a folder \
                 first."
                    .to_owned(),
            ),
            None => Err("Use F5 or F6 to put files into an archive.".to_owned()),
        }
    }

    /// What reads and writes for this transfer.
    fn ops(&self) -> Arc<dyn FileOps> {
        let archives = match (&self.sources.unpacking, &self.sources.packing) {
            (Some(unpacking), _) => &unpacking.archives,
            (None, Some(packing)) if self.into.borrow().is_some() => &packing.archives,
            _ => return Arc::new(WindowsOps),
        };
        Arc::new(Extracting::new(WindowsOps, archives.clone()))
    }

    fn warn(&self, message: &str) {
        crate::ui::dialogs::warn(self.hwnd, ferrum_core::APP_NAME, message);
    }

    /// Asks a question whose safe answer is no.
    fn ask(&self, question: &str) -> bool {
        // SAFETY: reads the state of a live window of this thread.
        let owner = if unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
            self.hwnd
        } else {
            self.owner
        };
        crate::ui::dialogs::ask(
            owner,
            ferrum_core::APP_NAME,
            question,
            crate::ui::dialogs::Weight::Careful,
        )
    }

    /// One more transfer for each further folder marked in the other
    /// panel. They run one after the other.
    fn copy_to_others(&self, request: &Request, queued: bool) {
        for folder in &self.sources.folders[1..] {
            let made = create(self.main, self.main, &self.separator, self.sources.clone());
            match made {
                Ok(other) => {
                    other.options.set(self.options.get());
                    other.rule.set(self.rule.get());
                    other.background.set(queued);
                    other.wait(Request {
                        destination: Destination::Folder(folder.clone()),
                        ..request.clone()
                    });
                }
                Err(error) => self.warn(&format!(
                    "Nothing goes to {}:\n{}",
                    folder.shown(),
                    error.message()
                )),
            }
        }
    }

    /// What this one reads and changes.
    fn touches(&self) -> Work {
        let folder = &self.sources.folder;
        let target = self.target.borrow().clone();
        let request = self.request.borrow();
        let archive = self.into.borrow().clone();
        let names = &self.sources.names;
        let mut targets = match request.as_ref().map(|r| &r.destination) {
            _ if self.sync || self.deletes.get() => vec![folder.clone(), target.clone()],
            _ if archive.is_some() => archive.into_iter().collect(),
            Some(Destination::As(path)) => vec![path.clone()],
            // What is inside of an archive is not known yet.
            _ if self.sources.unpacking.is_some() => vec![target.clone()],
            _ => names.iter().map(|name| target.join(name)).collect(),
        };
        targets.dedup();
        Work {
            sources: names.iter().map(|name| folder.join(name)).collect(),
            targets,
            moves: self.sources.operation == Operation::Move
                || self.sources.packs() && self.pack.get().1,
            afar: device::is_server(folder) || device::is_server(&target),
        }
    }

    /// Waits for its turn. Nothing on the disk is looked at before.
    fn wait(&self, request: Request) {
        self.adopt(&request);
        self.apart.set(true);
        *self.request.borrow_mut() = Some(request);
        *self.phase.borrow_mut() = Phase::Waiting;
        self.set_modal(false);
    }

    fn start_waiting(&self) {
        if !matches!(*self.phase.borrow(), Phase::Waiting) {
            return;
        }
        let request = self.request.borrow().clone();
        if let Some(request) = request {
            self.plan(request);
        }
    }

    fn drop_waiting(&self) {
        if matches!(*self.phase.borrow(), Phase::Waiting) {
            self.phase.replace(Phase::Report);
            self.close();
        }
    }

    /// Plans on a worker thread.
    fn begin(&self, to: Destination, links: Links, into: Option<PathBuf>) {
        let request = self.request(to, links, into);
        self.adopt(&request);
        self.plan(request);
    }

    /// Notes where the items of `request` go.
    fn adopt(&self, request: &Request) {
        self.into.replace(request.into.clone());
        match &request.destination {
            Destination::Folder(folder) => *self.target.borrow_mut() = folder.clone(),
            Destination::As(path) => {
                if let Some(folder) = path.parent() {
                    *self.target.borrow_mut() = folder.to_path_buf();
                    if folder == self.sources.folder {
                        *self.renamed.borrow_mut() = path.file_name().map(OsString::from);
                    }
                }
            }
        }
    }

    fn request(&self, to: Destination, links: Links, into: Option<PathBuf>) -> Request {
        Request {
            operation: self.sources.operation,
            folder: self.sources.folder.clone(),
            names: self.sources.names.clone(),
            keep_paths: self.checked(ID_PATHS),
            destination: to,
            links,
            unpack: match self.sources.whole() {
                false => Unpack::No,
                true if self.checked(ID_OWN_FOLDER) => Unpack::OwnFolder,
                true => Unpack::Contents,
            },
            into,
            only: None,
            new_names: false,
        }
    }

    /// Plans again, so that fewer items are left out.
    fn plan_again(&self, change: impl FnOnce(&mut Request)) {
        let Some(mut request) = self.request.take() else {
            return;
        };
        change(&mut request);
        self.plan(request);
    }

    fn plan(&self, request: Request) {
        *self.request.borrow_mut() = Some(request.clone());
        let cancel = self.cancel.clone();
        let ops = self.ops();
        let unpacking = self.sources.unpacking.clone();
        self.work(move || {
            if let Some(from) = &unpacking {
                let archives = match from.archives.archive_of(&request.folder) {
                    Some(archive) if !from.whole => vec![archive],
                    _ => request
                        .names
                        .iter()
                        .map(|n| request.folder.join(n))
                        .collect(),
                };
                for archive in archives {
                    if !cancel.load(Ordering::Relaxed)
                        && Format::of(archive.file_name().unwrap_or_default()) == Some(Format::Rar)
                        && let Some(why) = from.archives.locked(&archive)
                    {
                        return Mail::Locked(archive, why);
                    }
                }
            }
            let planner = Planner {
                enumerator: &*ops,
                same_volume: &same_volume,
                cancel: &cancel,
            };
            Mail::Planned(planner.plan(&request))
        });
    }

    /// Asks for a password and plans again; without it nothing is done.
    fn unlock(&self, archive: &Path, why: Locked) {
        let Some(from) = &self.sources.unpacking else {
            return;
        };
        if !crate::window::password::unlock(self.hwnd, &from.archives, archive, why) {
            return self.close();
        }
        if let Some(request) = self.request.take() {
            self.plan(request);
        }
    }

    fn work(&self, call: impl FnOnce() -> Mail + Send + 'static) {
        *self.phase.borrow_mut() = Phase::Working;
        self.since.set(Instant::now());
        enable(self.control(ID_OK), false);
        // SAFETY: a timer of this live window; it ends with the window.
        unsafe {
            SetTimer(
                Some(self.hwnd),
                TICK,
                tuning::numbers().transfer_update_ms as u32,
                None,
            )
        };
        let (target, mailbox) = (self.hwnd.0 as usize, self.mailbox.clone());
        let spawned = std::thread::Builder::new()
            .name("transfer-plan".to_owned())
            .spawn(move || deliver(target, &mailbox, call()));
        if let Err(error) = spawned {
            self.report(&format!("Could not start: {error}"));
        }
    }

    fn planned(&self, result: std::result::Result<Plan, PlanError>) {
        let plan = match result {
            Ok(plan) => plan,
            Err(PlanError::Cancelled) => return self.close(),
            Err(PlanError::Destination(message)) => return self.report(&message),
        };
        let mut plan = plan;
        if let Some(choice) = self.rule.get().choice() {
            plan.decide_all(choice);
        }
        let mut refused = refusals(plan.refused());
        let unread = |refusal: &Refusal| matches!(refusal.reason, Reason::Unreadable(_));
        if self.options.get().skip_unreadable
            && !plan.is_empty()
            && plan.refused().iter().all(unread)
        {
            // Said at the end instead.
            self.unread.replace(std::mem::take(&mut refused));
        }
        self.same_names.set(
            plan.has_same_names()
                && self.sources.has_paths()
                && self.request.borrow().as_ref().is_some_and(|r| {
                    !r.keep_paths
                        && r.unpack != Unpack::Contents
                        && matches!(r.destination, Destination::Folder(_))
                }),
        );
        self.odd_names.set(plan.has_odd_names());
        if plan.is_empty() && !self.odd_names.get() {
            let typed = self
                .request
                .borrow()
                .as_ref()
                .is_some_and(|r| r.only.is_some());
            return self.report(&if refused.is_empty() && typed {
                "Nothing was done: there are no files of this type.".to_owned()
            } else {
                format!("Nothing was done.\n{refused}")
            });
        }
        let conflicts: Vec<Conflict> = plan.conflicts().collect();
        if conflicts.is_empty() && refused.is_empty() {
            return self.prepare(plan);
        }
        let mut text = String::new();
        if !refused.is_empty() {
            text.push_str(&format!("These items will be left out:{refused}"));
            if self.same_names.get() {
                text.push_str(
                    "\n\nFiles from different folders have the same name. \
                     \"Keep folders\" copies them with their folders instead.",
                );
            }
            if self.odd_names.get() {
                text.push_str(
                    "\n\nWindows cannot have some of these names, or not beside others here. \
                     \"Change names\" copies the files with similar ones; on the server they stay \
                     as they are.",
                );
            }
        }
        if !conflicts.is_empty() {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            let count = group_digits(conflicts.len() as u64, &self.separator);
            let items = if conflicts.len() == 1 {
                "item"
            } else {
                "items"
            };
            text.push_str(&format!(
                "{count} {items} already in {}\nDecide for the selected rows, or for all when \
                 none is selected.",
                plan.target().shown()
            ));
        }
        set_text(self.control(ID_LABEL), &text);
        let count = conflicts.len();
        let overwrite = conflicts.iter().any(Conflict::can_overwrite);
        let ready = count == 0 && !plan.is_empty();
        *self.phase.borrow_mut() = Phase::Review(Review {
            plan,
            choices: vec![None; count],
            conflicts,
        });
        self.send(ID_LIST, LVM_SETITEMCOUNT, count, 0);
        for id in [ID_OVERWRITE, ID_OVERWRITE_ALL, ID_OLDER] {
            enable(self.control(id), overwrite);
        }
        enable(self.control(ID_OK), ready);
        self.set_modal(!self.apart.get());
        self.show(Page::Review);
    }

    /// Applies a decision to the selected rows, or to `all`; also to all
    /// when none is selected.
    fn choose(&self, choice: Choice, all: bool) {
        let mut rows = Vec::new();
        let mut row = -1isize;
        if !all {
            loop {
                row = self.send(
                    ID_LIST,
                    LVM_GETNEXTITEM,
                    row as usize,
                    LVNI_SELECTED as isize,
                );
                match usize::try_from(row) {
                    Ok(index) => rows.push(index),
                    Err(_) => break,
                }
            }
        }
        let done = {
            let mut phase = self.phase.borrow_mut();
            let Phase::Review(review) = &mut *phase else {
                return;
            };
            if rows.is_empty() {
                rows = (0..review.conflicts.len()).collect();
            }
            for row in rows {
                if let Some(conflict) = review.conflicts.get(row)
                    && review.plan.decide(conflict.id, choice)
                {
                    review.choices[row] = Some(choice);
                }
            }
            review.choices.iter().all(Option::is_some)
        };
        // SAFETY: repaints the live list.
        let _ = unsafe {
            windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.control(ID_LIST)), None, false)
        };
        enable(self.control(ID_OK), done);
        if done {
            focus(self.control(ID_OK));
        }
    }

    fn proceed(&self) {
        // SAFETY: reads the state of a live button.
        if !unsafe { IsWindowEnabled(self.control(ID_OK)) }.as_bool() {
            return;
        }
        let phase = self.phase.replace(Phase::Working);
        match phase {
            Phase::Review(review) => self.prepare(review.plan),
            other => {
                *self.phase.borrow_mut() = other;
            }
        }
    }

    /// Turns the decided plan into steps; looks up free names on the disk.
    fn prepare(&self, plan: Plan) {
        let ops = self.ops();
        let unpacking = self.sources.unpacking.clone();
        self.work(move || {
            let steps = plan.steps(&*ops).map_err(|e| e.to_string());
            Mail::Ready(steps.map(|steps| {
                let question = unpacking.and_then(|u| u.question(&steps, plan.target()));
                (steps, question)
            }))
        });
    }

    fn ready(&self, result: std::result::Result<(Steps, Option<String>), String>) {
        if self.cancel.load(Ordering::Relaxed) {
            return self.close();
        }
        if let Ok((_, Some(question))) = &result {
            self.left_out.set(self.sync);
            let go_on = self.ask(question);
            if !go_on || self.cancel.load(Ordering::Relaxed) {
                return self.close();
            }
        }
        let started = result.and_then(|(steps, _)| {
            if steps.steps.is_empty() {
                return Ok(None);
            }
            let target = self.hwnd.0 as usize;
            let waker: Waker = Arc::new(move || post(target, WM_APP_JOB));
            let into = self.into.borrow().clone();
            let record = records().map(|dir| Record {
                dir,
                task: match into {
                    Some(_) => journal::Task::Pack,
                    None if self.sync => journal::Task::Sync,
                    None => self.sources.operation.into(),
                },
                from: self.sources.folder.clone(),
                to: match into.as_ref().and_then(|archive| archive.parent()) {
                    Some(parent) => parent.to_path_buf(),
                    None => self.target.borrow().clone(),
                },
            });
            if let Some(archive) = into {
                let (level, remove_sources) = self.pack.get();
                let archives = self.sources.packing.as_ref().map(|p| &p.archives);
                let packing = Packing {
                    archive,
                    local: format::from_clock,
                    clock: format::to_clock,
                    level,
                    remove_sources,
                    rar: archives.and_then(|a| a.rar()),
                };
                return pack::start(
                    steps,
                    self.ops(),
                    packing,
                    self.options.get(),
                    record,
                    waker,
                )
                .map(Some)
                .map_err(|e| e.to_string());
            }
            Job::start(steps, self.ops(), self.options.get(), record, waker)
                .map(Some)
                .map_err(|e| e.to_string())
        });
        match started {
            Ok(Some(job)) => {
                *self.phase.borrow_mut() = Phase::Running(job);
                self.since.set(Instant::now());
                self.set_modal(false);
                self.meter.take();
                self.share.set(0.0);
            }
            // Everything was skipped.
            Ok(None) => self.close(),
            Err(error) => self.report(&format!("Could not start: {error}")),
        }
    }

    fn on_job(&self) {
        let (question, report, total) = match &*self.phase.borrow() {
            Phase::Running(job) => (job.question(), job.report(), job.totals().items()),
            _ => return,
        };
        if let Some(report) = report {
            self.finished(&report, total);
        } else if let Some(failure) = question {
            self.question(&failure);
        }
    }

    fn question(&self, failure: &Failure) {
        let path = failure.source.as_ref().unwrap_or(&failure.target);
        set_text(
            self.control(ID_LABEL),
            &format!("{}\n\n{}", path.shown(), failure.error),
        );
        self.guard.set(None);
        // SAFETY: reads which window has the input.
        if unsafe { GetForegroundWindow() } == self.owner {
            self.guard.set(Some(Instant::now()));
        }
        self.show(Page::Question);
    }

    fn answer(&self, answer: Answer) {
        if let Phase::Running(job) = &*self.phase.borrow() {
            job.answer(answer);
        }
        self.since.set(Instant::now());
        self.show(Page::Progress);
    }

    fn finished(&self, report: &Report, total: u64) {
        let unread = self.unread.take();
        let clean = report.failed.is_empty()
            && report.kept.is_empty()
            && !report.cancelled
            && unread.is_empty();
        let finished = Box::new(Finished {
            folder: self.sources.folder.clone(),
            target: self.target.borrow().clone(),
            names: self.sources.names.clone(),
            done: if clean {
                self.sources.names.clone()
            } else {
                Vec::new()
            },
            renamed: self.renamed.borrow_mut().take().filter(|_| clean),
            left: self
                .left
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .filter(|_| clean),
        });
        self.tell(
            if report.is_clean() && unread.is_empty() && !self.left_out.get() {
                SYNC_DONE
            } else {
                SYNC_PARTLY
            },
        );
        let nothing = report.done == Default::default();
        let quiet = report.is_clean() && unread.is_empty();
        if quiet || (report.cancelled && nothing && report.leftovers.is_empty()) {
            self.phase.replace(Phase::Report);
            self.close();
        } else {
            let words = match self.sources.operation {
                _ if self.sync => ["change", "changes", "made"],
                _ if self.deletes.get() => ["item", "items", "deleted"],
                _ if self.sources.whole() => ["item", "items", "unpacked"],
                _ if self.sources.packs() => ["item", "items", "packed"],
                Operation::Copy => ["item", "items", "copied"],
                Operation::Move => ["item", "items", "moved"],
            };
            let mut text = report.summary(total, words);
            let details = report.details();
            if !details.is_empty() {
                text.push_str(&format!("\n\n{details}"));
            }
            if !unread.is_empty() {
                text.push_str(&format!("\n\nLeft out, not readable:{unread}"));
            }
            self.report(&text);
        }
        let raw = Box::into_raw(finished);
        // SAFETY: on success the main window takes ownership of the box; on
        // failure it is reclaimed here.
        unsafe {
            let sent = PostMessageW(
                Some(self.main),
                WM_APP_TRANSFERRED,
                WPARAM(0),
                LPARAM(raw as isize),
            );
            if sent.is_err() {
                drop(Box::from_raw(raw));
            }
        }
    }

    fn report(&self, text: &str) {
        self.phase.replace(Phase::Report);
        // Lists of files need a field that scrolls, a sentence does not.
        self.brief.set(!text.contains("\n    "));
        set_text(self.control(ID_LABEL), text);
        set_text(self.control(ID_REPORT), &text.replace('\n', "\r\n"));
        enable(self.control(ID_OK), true);
        self.show(Page::Report);
        start_next();
    }

    fn tick(&self) {
        let working = match &*self.phase.borrow() {
            Phase::Working => true,
            Phase::Running(job) if job.report().is_none() && job.question().is_none() => false,
            _ => return,
        };
        if !working {
            self.measure();
        }
        if self.page.get() != Page::Progress {
            if self.since.get().elapsed() < tuning::ms(tuning::numbers().transfer_quiet_ms) {
                return;
            }
            self.show(Page::Progress);
        }
        if self.background.get() {
            return;
        }
        if working {
            set_text(self.control(ID_DETAIL), "Looking at the files...");
        } else {
            self.show_progress();
        }
    }

    /// Notes how far the job is, for its speed.
    fn measure(&self) {
        let phase = self.phase.borrow();
        let Phase::Running(job) = &*phase else {
            return;
        };
        let mut meter = self.meter.borrow_mut();
        if job.paused() || waits_for_server(&job.progress()) {
            return meter.restart();
        }
        let (progress, totals) = (job.progress(), job.totals());
        let bytes = progress.bytes + progress.current_bytes;
        let share = if totals.bytes > 0 {
            bytes as f64 / totals.bytes as f64
        } else {
            progress.steps as f64 / job.step_count().max(1) as f64
        };
        self.share.set(share.min(1.0));
        meter.note(Instant::now(), bytes, share);
    }

    /// Whole percents: 100 only at the very end.
    fn percent(&self) -> u32 {
        (self.share.get() * 100.0) as u32
    }

    fn speed_text(&self) -> Option<String> {
        let speed = self.meter.borrow().speed()? as u64;
        let speed = size_beside(speed, speed.max(1 << 20), &self.separator);
        Some(format!("{speed}/s"))
    }

    fn show_progress(&self) {
        let (progress, totals, paused) = match &*self.phase.borrow() {
            Phase::Running(job) => (job.progress(), job.totals(), job.paused()),
            _ => return,
        };
        let bytes = progress.bytes + progress.current_bytes;
        self.send(ID_BAR, PBM_SETPOS, (self.share.get() * BAR) as usize, 0);
        // SAFETY: repaints a live control.
        let _ = unsafe { InvalidateRect(Some(self.control(ID_BAR)), None, false) };
        let separator = &self.separator;
        let (mut headline, mut rate) = (self.verb().to_owned(), String::new());
        let ends = [&progress.current, &progress.target];
        if ends.iter().all(|path| device::is_server(path)) {
            headline.push_str(
                match crate::remote::ssh::goes_through_here(ends[0], ends[1]) {
                    true => " through this computer",
                    false => " on the server",
                },
            );
        }
        if progress.at_once > 1 {
            headline.push_str(&format!(", {} files at a time", progress.at_once));
        }
        if paused {
            headline.push_str(": paused");
        } else if waits_for_server(&progress) {
            headline.push_str(": connection lost, trying again...");
        } else if totals.bytes > 0
            && let Some(speed) = self.speed_text()
        {
            headline.push_str(&format!(": {speed}"));
            let rest = totals.bytes.saturating_sub(bytes);
            if let Some(left) = self.meter.borrow().left(rest) {
                headline.push_str(&format!(", {}", time_left(left)));
            }
            rate = speed;
        }
        if !self.cancel.load(Ordering::Relaxed) {
            set_text(self.control(ID_DETAIL), &headline);
        }
        let share = format!("{} %", self.percent());
        let files = format!(
            "{} / {}",
            group_digits(progress.items, separator),
            group_digits(totals.items(), separator)
        );
        let size = |bytes| size_beside(bytes, totals.bytes, separator);
        let sizes = match totals.bytes {
            0 => String::new(),
            _ => format!("{} / {}", size(bytes), size(totals.bytes)),
        };
        let place = |what: &str, path: &Path| match path.as_os_str().is_empty() {
            true => String::new(),
            false => format!("{what}: {}", path.shown()),
        };
        for (id, text) in [
            (ID_SHARE, share),
            (ID_RATE, rate),
            (ID_FILES, files),
            (ID_BYTES, sizes),
            (ID_FROM, place("From", &progress.current)),
            (ID_TO, place("To", &progress.target)),
        ] {
            set_text(self.control(id), &text);
        }
    }

    // ----- Queue and background ---------------------------------------------

    fn toggle_pause(&self) {
        let paused = match &*self.phase.borrow() {
            Phase::Running(job) => {
                job.pause(!job.paused());
                job.paused()
            }
            _ => return,
        };
        self.name_pause(paused);
    }

    fn name_pause(&self, paused: bool) {
        let text = if paused { "&Resume" } else { "&Pause" };
        set_text(self.control(ID_PAUSE), text);
    }

    fn to_background(&self) {
        self.background.set(true);
        self.apart.set(true);
        self.leave_window();
        crate::window::background::changed(self.main);
    }

    fn to_front(&self) {
        if matches!(*self.phase.borrow(), Phase::Waiting) {
            return;
        }
        self.background.set(false);
        if !matches!(self.page.get(), Page::None | Page::Progress) {
            // SAFETY: raises this thread's live window.
            let _ = unsafe { SetForegroundWindow(self.hwnd) };
            return;
        }
        self.show(Page::Progress);
        // SAFETY: as above.
        let _ = unsafe { SetForegroundWindow(self.hwnd) };
        self.tick();
    }

    /// Hides the window; its owner has the keyboard then.
    fn leave_window(&self) {
        // SAFETY: calls on live windows of this thread.
        unsafe {
            if GetForegroundWindow() == self.hwnd {
                let _ = SetForegroundWindow(self.owner);
            }
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn line(&self) -> Option<Line> {
        let mut paused = false;
        let state = match &*self.phase.borrow() {
            Phase::Ask | Phase::Report => return None,
            Phase::Waiting => "waiting".to_owned(),
            Phase::Working => "looking at the files".to_owned(),
            Phase::Review(_) => "has a question".to_owned(),
            Phase::Running(job) if job.question().is_some() => "has a question".to_owned(),
            Phase::Running(job) => {
                paused = job.paused();
                let mut state = format!("{} %", self.percent());
                if paused {
                    state.push_str(", paused");
                } else if waits_for_server(&job.progress()) {
                    state.push_str(", connection lost");
                } else if job.totals().bytes > 0
                    && let Some(speed) = self.speed_text()
                {
                    state.push_str(&format!(", {speed}"));
                    let done = job.progress();
                    let rest = job.totals().bytes;
                    let rest = rest.saturating_sub(done.bytes + done.current_bytes);
                    if let Some(left) = self.meter.borrow().left(rest) {
                        state.push_str(&format!(", {}", time_left(left)));
                    }
                }
                state
            }
        };
        let from = match &self.sources.names[..] {
            [name] => self.sources.folder.join(name),
            _ => self.sources.folder.clone(),
        };
        Some(Line {
            id: self.hwnd.0 as usize,
            verb: self.verb(),
            from: from.shown(),
            to: self.target.borrow().shown(),
            percent: self.percent(),
            background: self.background.get(),
            waiting: matches!(*self.phase.borrow(), Phase::Waiting),
            paused,
            state,
        })
    }

    // ----- The question's fields --------------------------------------------

    /// Puts the saved options and what was typed before into the fields.
    fn fill_choices(&self, settings: &CopySettings) {
        for (_, _, text) in Overwrite::ALL {
            self.add_line(ID_RULE, text);
        }
        let rule = Overwrite::ALL
            .iter()
            .position(|(rule, ..)| *rule == settings.overwrite);
        self.send(ID_RULE, CB_SETCURSEL, rule.unwrap_or(0), 0);
        for (name, id) in SAVED_BOXES {
            let on = settings.checked.contains(&name);
            self.send(id, BM_SETCHECK, usize::from(on), 0);
        }
        self.send(ID_ADVANCED, BM_SETCHECK, usize::from(settings.advanced), 0);
        for target in &settings.targets {
            self.add_line(ID_TARGET, target);
        }
        for types in &settings.types {
            self.add_line(ID_TYPE, types);
        }
        if let Some((files, folders, bytes)) = self.sources.count {
            let counted = |count, one: &str, many: &str| {
                let noun = if count == 1 { one } else { many };
                format!("{} {noun}", group_digits(count, &self.separator))
            };
            let mut text = counted(files, "file", "files");
            if files > 0 {
                text = format!("{}, {text}", human_bytes(bytes));
            }
            text.push_str(", ");
            text.push_str(&counted(folders, "folder", "folders"));
            set_text(self.control(ID_COUNT), &text);
        }
        enable(
            self.control(ID_ALL_FOLDERS),
            !self.sources.folders.is_empty(),
        );
        self.copy.replace(settings.clone());
    }

    fn add_line(&self, id: u16, text: &str) {
        let text = HSTRING::from(text);
        self.send(id, CB_ADDSTRING, 0, text.as_ptr() as isize);
    }

    fn chosen_rule(&self) -> Overwrite {
        let index = usize::try_from(self.send(ID_RULE, CB_GETCURSEL, 0, 0));
        let rule = index.ok().and_then(|index| Overwrite::ALL.get(index));
        rule.map_or(Overwrite::Ask, |(rule, ..)| *rule)
    }

    fn remember_options(&self) {
        let mut copy = self.copy.borrow_mut();
        copy.overwrite = self.chosen_rule();
        copy.checked = SAVED_BOXES
            .iter()
            .filter(|(_, id)| self.checked(*id))
            .map(|(name, _)| *name)
            .collect();
    }

    /// Hands the main window what to keep in the settings.
    fn save_choices(&self) {
        let raw = Box::into_raw(Box::new(self.copy.borrow().clone()));
        // SAFETY: on success the main window takes ownership of the box; on
        // failure it is reclaimed here.
        unsafe {
            let sent = PostMessageW(
                Some(self.main),
                WM_APP_COPY_SETTINGS,
                WPARAM(0),
                LPARAM(raw as isize),
            );
            if sent.is_err() {
                drop(Box::from_raw(raw));
            }
        }
    }

    /// The keys written on the buttons.
    fn on_key(&self, msg: &MSG) -> bool {
        if msg.message != WM_KEYDOWN || self.page.get() != Page::Ask {
            return false;
        }
        let id = match VIRTUAL_KEY(msg.wParam.0 as u16) {
            VK_F2 => ID_QUEUE,
            VK_F7 => ID_NEW_FOLDER,
            VK_F8 => ID_TYPES,
            _ => return false,
        };
        self.command(id);
        true
    }

    /// Adds a new folder to the typed path, its name selected for typing
    /// over. It is made when the copying starts.
    fn type_new_folder(&self) {
        const NAME: &str = "New folder";
        let target = self.control(ID_TARGET);
        let typed = crate::app::panel_view::window_text(target);
        let mut path = typed.trim().trim_matches('"').trim().to_owned();
        let slash = if path.contains("://") { '/' } else { '\\' };
        if !path.is_empty() && !path.ends_with(['\\', '/']) {
            path.push(slash);
        }
        let start = path.encode_utf16().count();
        path.push_str(NAME);
        path.push(slash);
        set_text(target, &path);
        focus(target);
        let end = start + NAME.len();
        self.send(ID_TARGET, CB_SETEDITSEL, 0, (end << 16 | start) as isize);
    }

    /// A menu of types: those of the chosen files, then common ones.
    fn offer_types(&self) {
        let mut offered: Vec<(String, String)> = Vec::new();
        for name in &self.sources.names {
            let Some(extension) = Path::new(name).extension() else {
                continue;
            };
            let mask = format!("*.{}", extension.to_string_lossy().to_lowercase());
            if offered.len() < 8 && !offered.iter().any(|(_, m)| *m == mask) {
                offered.push((mask.clone(), mask));
            }
        }
        let own = offered.len();
        offered.extend(tuning::get().filters.iter().cloned());
        let mut at = RECT::default();
        // SAFETY: shows a menu made here at a live button, then destroys it;
        // its strings outlive the calls.
        let chosen = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            for (index, (text, _)) in offered.iter().enumerate() {
                if index == own && own > 0 {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                }
                let _ = AppendMenuW(menu, MF_STRING, index + 1, &HSTRING::from(text));
            }
            let _ = GetWindowRect(self.control(ID_TYPES), &mut at);
            let flags = (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0;
            let chosen = TrackPopupMenuEx(menu, flags, at.left, at.bottom, self.hwnd, None).0;
            let _ = DestroyMenu(menu);
            chosen
        };
        let chosen = usize::try_from(chosen - 1).ok();
        if let Some((_, mask)) = chosen.and_then(|index| offered.get(index)) {
            set_text(self.control(ID_TYPE), mask);
        }
        focus(self.control(ID_TYPE));
    }

    fn verb(&self) -> &'static str {
        match self.sources.operation {
            _ if self.sync => "Synchronize",
            _ if self.deletes.get() => "Delete",
            _ if self.sources.whole() => "Unpack",
            _ if self.sources.packs() => "Pack",
            Operation::Copy => "Copy",
            Operation::Move => "Move",
        }
    }

    // ----- Window ----------------------------------------------------------

    /// Switches to a page, sizes the window for it and focuses its first
    /// field.
    fn show(&self, page: Page) {
        // SAFETY: reads window state of this thread.
        let (visible, front) =
            unsafe { (IsWindowVisible(self.hwnd).as_bool(), GetForegroundWindow()) };
        self.page.set(page);
        if page == Page::Progress && self.background.get() {
            return self.leave_window();
        }
        let verb = self.verb();
        let ok = match page {
            Page::Ask => {
                let what = fileops::describe(&self.sources.names);
                let note = if self.sources.incomplete {
                    INCOMPLETE
                } else {
                    ""
                };
                set_text(self.control(ID_LABEL), &format!("{verb} {what}{note}\nto:"));
                verb
            }
            Page::Review => "Continue",
            _ => "Close",
        };
        set_text(self.control(ID_OK), ok);
        let stop = page == Page::Question;
        set_text(
            self.control(ID_CANCEL),
            if stop { "Stop" } else { "Cancel" },
        );
        if page == Page::Progress {
            for id in [ID_DETAIL, ID_FROM, ID_TO, ID_SHARE, ID_RATE, ID_FILES] {
                set_text(self.control(id), "");
            }
            set_text(self.control(ID_BYTES), "");
            let paused = matches!(&*self.phase.borrow(), Phase::Running(job) if job.paused());
            self.name_pause(paused);
            enable(self.control(ID_PAUSE), true);
        }
        enable(self.control(ID_CANCEL), true);
        self.layout(page);
        // Where the user put it, it stays.
        if !visible || self.placed.get() == self.corner() {
            self.center();
        }
        let first = match page {
            Page::Ask => ID_TARGET,
            Page::Review if self.send(ID_LIST, LVM_GETITEMCOUNT, 0, 0) == 0 => ID_OK,
            Page::Review => ID_LIST,
            Page::Question => ID_RETRY,
            Page::Report => ID_OK,
            Page::Progress | Page::None => ID_CANCEL,
        };
        let first = self.control(first);
        self.last_focus.set(Some(first));
        // Progress must not take the keyboard from whoever has it.
        let take = page != Page::Progress && (front == self.owner || front == self.hwnd);
        // SAFETY: shows, raises and focuses this thread's live windows.
        unsafe {
            if take || page == Page::Ask {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(first));
            } else {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
                if front == self.hwnd {
                    let _ = SetFocus(Some(first));
                } else if page != Page::Progress {
                    // Working elsewhere: ask for attention instead.
                    let _ = FlashWindowEx(&FLASHWINFO {
                        cbSize: size_of::<FLASHWINFO>() as u32,
                        hwnd: self.owner,
                        dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
                        uCount: 3,
                        dwTimeout: 0,
                    });
                }
            }
        }
        if page == Page::Ask {
            self.send(ID_TARGET, CB_SETEDITSEL, 0, 0xFFFF_0000);
        }
    }

    fn control(&self, id: u16) -> HWND {
        self.controls
            .iter()
            .find(|(i, _)| *i == id)
            .map_or(HWND::default(), |(_, control)| *control)
    }

    fn send(&self, id: u16, msg: u32, wparam: usize, lparam: isize) -> isize {
        // SAFETY: sends to a live control; messages used here carry plain
        // values, or pointers that are valid for the call.
        unsafe {
            SendMessageW(
                self.control(id),
                msg,
                Some(WPARAM(wparam)),
                Some(LPARAM(lparam)),
            )
        }
        .0
    }

    fn checked(&self, id: u16) -> bool {
        self.send(id, BM_GETCHECK, 0, 0) == 1
    }

    fn scale(&self, value: i32) -> i32 {
        // SAFETY: reads the DPI of this live window.
        value * unsafe { GetDpiForWindow(self.hwnd) }.max(96) as i32 / 96
    }

    fn fill_columns(&self) {
        let extended = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as usize;
        self.send(
            ID_LIST,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            extended,
            extended as isize,
        );
        for (index, (title, width)) in COLUMNS.iter().enumerate() {
            let mut title: Vec<u16> = title.encode_utf16().chain([0]).collect();
            let column = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                fmt: LVCFMT_LEFT,
                cx: self.scale(*width),
                pszText: windows::core::PWSTR(title.as_mut_ptr()),
                iSubItem: index as i32,
                ..Default::default()
            };
            self.send(
                ID_LIST,
                LVM_INSERTCOLUMNW,
                index,
                (&raw const column) as isize,
            );
        }
        self.send(ID_BAR, PBM_SETRANGE32, 0, BAR as isize);
    }

    fn fill_row(&self, info: &mut NMLVDISPINFOW) {
        if (info.item.mask & LVIF_TEXT).0 == 0 || info.item.cchTextMax <= 0 {
            return;
        }
        let Ok(phase) = self.phase.try_borrow() else {
            return;
        };
        let Phase::Review(review) = &*phase else {
            return;
        };
        let row = usize::try_from(info.item.iItem).unwrap_or(usize::MAX);
        let Some(conflict) = review.conflicts.get(row) else {
            return;
        };
        let text = match info.item.iSubItem {
            0 => conflict
                .target
                .strip_prefix(review.plan.target())
                .unwrap_or(&conflict.target)
                .shown()
                .to_string(),
            1 => describe(conflict.incoming.0, conflict.incoming.1),
            2 => describe(conflict.existing.0, conflict.existing.1),
            _ => match review.choices[row] {
                Some(Choice::Overwrite) => "Overwrite",
                Some(Choice::OverwriteOlder) => "Overwrite older",
                Some(Choice::OverwriteSmaller) => "Overwrite smaller",
                Some(Choice::OverwriteLarger) => "Overwrite larger",
                Some(Choice::Skip) => "Skip",
                Some(Choice::KeepBoth) => "Keep both",
                None => "?",
            }
            .to_owned(),
        };
        let room = info.item.cchTextMax as usize - 1;
        let wide: Vec<u16> = text.encode_utf16().take(room).chain([0]).collect();
        // SAFETY: the list supplies a buffer of `cchTextMax` characters and
        // at most that many are written.
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), info.item.pszText.0, wide.len());
        }
    }

    fn update_font(&self) {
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
                GetDpiForWindow(self.hwnd).max(96),
            );
            let font = CreateFontIndirectW(&metrics.lfMessageFont);
            for (id, _) in &self.controls {
                self.send(*id, WM_SETFONT, font.0 as usize, 1);
            }
            let old = self.font.replace(font);
            if !old.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(old.0));
            }
        }
    }

    /// The height the label needs for its text at `width`.
    fn label_height(&self, width: i32) -> i32 {
        let text = crate::app::panel_view::window_text(self.control(ID_LABEL));
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT {
            right: width,
            ..Default::default()
        };
        // SAFETY: measures with this window's DC, which is released again
        // with its old font selected.
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let old = SelectObject(dc, HGDIOBJ(self.font.get().0));
            DrawTextW(
                dc,
                &mut wide,
                &mut rect,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
            );
            SelectObject(dc, old);
            ReleaseDC(Some(self.hwnd), dc);
        }
        rect.bottom
    }

    /// Places the page's controls, hides the others and fits the window.
    fn layout(&self, page: Page) {
        let s = |v| self.scale(v);
        let brief = page == Page::Report && self.brief.get();
        let width = s(match page {
            Page::Review => 740,
            _ if brief => 380,
            _ => 540,
        });
        let (margin, gap, row) = (s(12), s(8), s(25));
        let inner = width - 2 * margin;
        let mut placed: Vec<(u16, [i32; 4])> = Vec::new();
        let mut y = margin;
        let mut full = |id: u16, height: i32, y: &mut i32| {
            placed.push((id, [margin, *y, inner, height]));
            *y += height + gap;
        };
        if brief || !matches!(page, Page::Report | Page::Progress) {
            let height = self.label_height(inner).clamp(s(16), s(360));
            full(ID_LABEL, height, &mut y);
        }
        match page {
            Page::Ask => self.place_question(margin, width, &mut placed, &mut y),
            Page::Review if self.send(ID_LIST, LVM_GETITEMCOUNT, 0, 0) > 0 => {
                full(ID_LIST, s(260), &mut y);
                let mut x = margin;
                for id in [ID_OVERWRITE, ID_OVERWRITE_ALL, ID_OLDER, ID_SKIP, ID_BOTH] {
                    placed.push((id, [x, y, s(120), row]));
                    x += s(120) + gap;
                }
                y += row + gap;
            }
            Page::Progress => {
                let (line, side) = (s(17), s(84));
                full(ID_DETAIL, line, &mut y);
                full(ID_FROM, line, &mut y);
                y -= gap / 2;
                full(ID_TO, line, &mut y);
                let right = width - margin - side;
                placed.push((ID_BAR, [margin, y, inner - side - gap, s(42)]));
                placed.push((ID_SHARE, [right, y + s(3), side, line]));
                placed.push((ID_RATE, [right, y + s(22), side, line]));
                y += s(42) + gap / 2;
                let bytes = inner - side - gap - s(120);
                placed.push((ID_FILES, [margin, y, s(120), line]));
                placed.push((ID_BYTES, [margin + s(120), y, bytes, line]));
                y += line;
            }
            Page::Report if !brief => {
                // As high as its text, within limits; with room for the edges
                // and the scroll bar.
                let height = self.label_height(inner - s(30)) + s(16);
                full(ID_REPORT, height.clamp(s(80), s(240)), &mut y);
            }
            _ => {}
        }
        if page != Page::Ask {
            y += gap;
        }
        let buttons: &[u16] = match page {
            Page::Review => match (self.same_names.get(), self.odd_names.get()) {
                (true, true) => &[ID_CANCEL, ID_OK, ID_USE_PATHS, ID_NEW_NAMES],
                (true, false) => &[ID_CANCEL, ID_OK, ID_USE_PATHS],
                (false, true) => &[ID_CANCEL, ID_OK, ID_NEW_NAMES],
                (false, false) => &[ID_CANCEL, ID_OK],
            },
            Page::Question => &[ID_CANCEL, ID_PASS_ALL, ID_PASS, ID_RETRY],
            Page::Progress => &[ID_BACKGROUND, ID_CANCEL, ID_PAUSE],
            Page::Report => &[ID_OK],
            // It has placed its own.
            Page::Ask | Page::None => &[],
        };
        let mut x = width - margin;
        for &id in buttons {
            x -= s(90);
            placed.push((id, [x, y, s(90), row]));
            x -= gap;
        }
        y += if page == Page::Ask {
            margin - gap
        } else {
            row + margin
        };
        // A combo box that is resized takes the first of its lines that begins
        // with its text.
        let typed = [ID_TARGET, ID_TYPE].map(|id| {
            let field = self.control(id);
            (field, crate::app::panel_view::window_text(field))
        });
        for &(id, control) in &self.controls {
            let place = placed.iter().find(|(i, _)| *i == id);
            // SAFETY: moves, shows or hides live children.
            unsafe {
                if let Some((_, [x, y, w, h])) = place {
                    let _ = MoveWindow(control, *x, *y, *w, *h, true);
                    // Text would keep the lines it had at another width.
                    let _ = InvalidateRect(Some(control), None, true);
                }
                let _ = ShowWindow(control, if place.is_some() { SW_SHOWNA } else { SW_HIDE });
            }
        }
        for (field, text) in typed {
            set_text(field, &text);
        }
        let mut frame = RECT {
            right: width,
            bottom: y,
            ..Default::default()
        };
        // SAFETY: sizes this live window for the client area above.
        unsafe {
            let old = WINDOW_STYLE(GetWindowLongPtrW(self.hwnd, GWL_STYLE) as u32);
            let style = if page == Page::Progress {
                old | WS_MINIMIZEBOX
            } else {
                old & !WS_MINIMIZEBOX
            };
            SetWindowLongPtrW(self.hwnd, GWL_STYLE, style.0 as isize);
            let _ = AdjustWindowRectExForDpi(
                &mut frame,
                style,
                false,
                WINDOW_EX_STYLE(GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32),
                GetDpiForWindow(self.hwnd).max(96),
            );
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                frame.right - frame.left,
                frame.bottom - frame.top,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    /// Places the fields that ask where to, with the buttons above the
    /// advanced options, which can be hidden.
    fn place_question(
        &self,
        margin: i32,
        width: i32,
        placed: &mut Vec<(u16, [i32; 4])>,
        y: &mut i32,
    ) {
        let s = |v| self.scale(v);
        let (gap, row, check, small) = (s(8), s(25), s(20), s(50));
        let inner = width - 2 * margin;
        let field = inner - small - gap;
        let beside = margin + field + gap;
        placed.push((ID_TARGET, [margin, *y, field, row]));
        placed.push((ID_NEW_FOLDER, [beside, *y - s(1), small, row]));
        *y += row + gap;
        placed.push((ID_TYPE_LABEL, [margin, *y, s(200), s(17)]));
        placed.push((ID_COUNT, [margin + s(200), *y, inner - s(200), s(17)]));
        *y += s(20);
        placed.push((ID_TYPE, [margin, *y, field, row]));
        placed.push((ID_TYPES, [beside, *y - s(1), small, row]));
        *y += row + gap;

        // An archive that is written is always checked, and has no
        // permissions, links and so on; neither has one that is read.
        let packs = self.sources.packs();
        let plain = !packs && self.sources.unpacking.is_none();
        let mut boxes = |list: &[(u16, bool)], y: &mut i32| {
            for &(id, _) in list.iter().filter(|(_, shown)| *shown) {
                placed.push((id, [margin, *y, inner, check]));
                *y += check + s(4);
            }
        };
        let whole = self.sources.whole();
        boxes(
            &[
                (ID_OWN_FOLDER, whole),
                (ID_PATHS, !whole && self.sources.has_paths()),
                (ID_PERMISSIONS, plain),
                (ID_VERIFY, !packs),
                (ID_MOVE_IN, packs),
                (ID_SEPARATE, packs),
            ],
            y,
        );
        if packs {
            let label = [margin, *y + s(5), s(110), s(17)];
            placed.push((ID_LEVEL_LABEL, label));
            placed.push((ID_LEVEL, [margin + s(114), *y + s(1), s(130), row]));
            *y += row + gap;
            placed.push((ID_PACKER_BOX, [margin, *y, inner, s(72)]));
            let wide = (inner - s(24)) / 3;
            for (index, id) in (0..).zip(ID_PACKERS) {
                let (x, line) = (index % 3 * wide, index / 3 * s(24));
                placed.push((id, [margin + s(12) + x, *y + s(18) + line, wide, check]));
            }
            *y += s(72);
        }
        *y += gap;
        let button = (inner - 2 * gap) / 3;
        let mut x = margin;
        for id in [ID_OK, ID_QUEUE, ID_CANCEL] {
            placed.push((id, [x, *y, button, row]));
            x += button + gap;
        }
        *y += row + s(12);
        placed.push((ID_ADVANCED, [margin, *y, s(130), row]));
        let line = margin + s(130) + gap;
        placed.push((ID_LINE, [line, *y + row / 2, width - margin - line, 2]));
        *y += row + gap;
        if !self.checked(ID_ADVANCED) {
            return;
        }
        let save = s(110);
        let rule = margin + s(180);
        placed.push((ID_RULE_LABEL, [margin, *y + s(4), s(180), s(17)]));
        placed.push((ID_RULE, [rule, *y, width - margin - save - gap - rule, row]));
        placed.push((ID_SAVE, [width - margin - save, *y - s(1), save, row]));
        *y += row + gap;
        let mut boxes = |list: &[(u16, bool)], y: &mut i32| {
            for &(id, _) in list.iter().filter(|(_, shown)| *shown) {
                placed.push((id, [margin, *y, inner, check]));
                *y += check + s(4);
            }
        };
        let copies = plain && self.sources.operation == Operation::Copy;
        boxes(
            &[
                (ID_UNREADABLE, self.sources.unpacking.is_none()),
                (ID_PROTECTED, !packs),
                (ID_ALL_FOLDERS, copies),
                (ID_LINKS, plain),
                (ID_STORAGE, plain),
                (ID_HARD_LINKS, plain),
            ],
            y,
        );
        *y += s(4);
    }

    /// In the middle of the screen; further ones beside each other.
    fn center(&self) {
        let others = each(|t| {
            // SAFETY: reads the state of a live window.
            let shown = unsafe { IsWindowVisible(t.hwnd) }.as_bool();
            shown && t.hwnd != self.hwnd
        });
        let step = others.into_iter().filter(|&shown| shown).count() as i32 * self.scale(28);
        let own = self.place();
        let (width, height) = (own.right - own.left, own.bottom - own.top);
        crate::ui::dialogs::center(self.hwnd, self.owner, width, height);
        if step > 0 {
            let own = self.place();
            self.move_to(own.left + step, own.top + step);
        }
        self.placed.set(self.corner());
    }

    fn place(&self) -> RECT {
        let mut own = RECT::default();
        // SAFETY: an out-parameter for a live window.
        let _ = unsafe { GetWindowRect(self.hwnd, &mut own) };
        own
    }

    fn corner(&self) -> (i32, i32) {
        let own = self.place();
        (own.left, own.top)
    }

    fn move_to(&self, x: i32, y: i32) {
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: moves this live window.
        let _ = unsafe { SetWindowPos(self.hwnd, None, x, y, 0, 0, flags) };
    }

    /// Moves it up when it has grown over the end of the screen.
    fn stay_on_screen(&self) {
        let (own, area) = (self.place(), crate::ui::dialogs::work_area(self.hwnd));
        if own.bottom > area.bottom {
            let up = (own.top + area.bottom - own.bottom).max(area.top);
            let moved = self.placed.get() != (own.left, own.top);
            self.move_to(own.left, up);
            if !moved {
                self.placed.set((own.left, up));
            }
        }
    }
}

/// Where F5 and F6 suggest to go: the other panel's folder, or a new name
/// when that is the same folder.
pub fn suggestion(sources: &Sources, other: Option<&Path>) -> String {
    let same = |other: &Path| {
        other.to_string_lossy().to_lowercase() == sources.folder.to_string_lossy().to_lowercase()
    };
    match (other, &sources.names[..]) {
        (Some(other), _) if !same(other) => into_folder(other),
        _ if sources.unpacking.is_some() => into_folder(&sources.base()),
        (_, [name]) => sources.folder.join(name).shown(),
        _ => into_folder(&sources.folder),
    }
}

/// The name for an archive of the sources: that of a single one, or of
/// their folder.
pub fn archive_name(folder: &Path, names: &[OsString]) -> String {
    let base = match names {
        [name] => {
            let name = Path::new(name);
            if folder.join(name).is_dir() {
                name.file_name()
            } else {
                name.file_stem()
            }
        }
        _ => folder.file_name(),
    };
    let base = base.unwrap_or_default().to_string_lossy();
    if base.is_empty() {
        "Archive.zip".to_owned()
    } else {
        format!("{base}.zip")
    }
}

/// The path with a trailing separator, which means "into this folder".
pub fn into_folder(folder: &Path) -> String {
    folder.join("").shown()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_the_other_panel_or_a_new_name() {
        let sources = |names: &[&str]| Sources {
            operation: Operation::Copy,
            folder: PathBuf::from(r"D:\a"),
            names: names.iter().map(OsString::from).collect(),
            incomplete: false,
            unpacking: None,
            packing: None,
            count: None,
            folders: Vec::new(),
        };
        let (one, two) = (sources(&["x.txt"]), sources(&["x.txt", "y.txt"]));
        let other = |path: &'static str| Some(Path::new(path));
        assert_eq!(suggestion(&two, other(r"D:\b")), r"D:\b\");
        assert_eq!(suggestion(&one, other(r"E:\")), r"E:\");
        assert_eq!(suggestion(&one, other(r"d:\A")), r"D:\a\x.txt");
        assert_eq!(suggestion(&two, other(r"D:\a")), r"D:\a\");
        assert_eq!(suggestion(&one, None), r"D:\a\x.txt");
    }
}
