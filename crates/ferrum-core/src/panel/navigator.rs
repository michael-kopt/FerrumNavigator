//! The two-panel presenter: maps commands to panel changes and routes
//! background results to the right panel.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::panel::branch::{BranchOptions, Found, Listing, after_rename, relative_to};
use crate::panel::entry::key_of;
use crate::panel::loader::{Enumerator, LoadEvent, Loader, Side, Waker, Watcher};
use crate::panel::location;
use crate::panel::mask::{Filter, Mask};
use crate::panel::sort::SortKey;
use crate::panel::{LoadState, OpenAction, Panel, TabState, ViewChange};
use crate::remote::device;
use crate::sync::compare::{Comparison, Listed};
use crate::tuning;

/// A user intent, independent of the key or mouse action that produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    CursorUp,
    CursorDown,
    /// Moves by the number of rows visible in the panel.
    PageUp(usize),
    PageDown(usize),
    Home,
    End,
    /// Places the cursor on a row (mouse click).
    SetCursor(usize),
    ToggleMarkAndAdvance,
    /// Toggles the mark of a row of the active panel.
    ToggleMark(usize),
    Open,
    GoParent,
    SwitchPanel,
    /// Makes a panel active (focus moved by mouse).
    Activate(Side),
    SortBy(SortKey),
    Refresh,
    /// Goes back or forward this many places in the active panel's history.
    HistoryBack(usize),
    HistoryForward(usize),
    InvertMarks {
        include_folders: bool,
    },
    MarkAll,
    UnmarkAll,
    /// Keeps the marks of the active panel to have them back later, in
    /// either panel.
    SaveMarks,
    RestoreMarks,
    ReverseSort,
    /// Opens a copy of the active tab next to it.
    NewTab,
    /// Closes the active tab, unless it is the last one.
    CloseTab,
    NextTab,
    PreviousTab,
    SelectTab(usize),
}

/// What the frontend must update after a command or a batch of results.
#[derive(Debug, Default)]
pub struct Effects {
    pub panels: [ViewChange; 2],
    pub active_changed: bool,
    /// The tab strip of a panel changed: tabs added, removed or switched.
    pub tabs: [bool; 2],
    /// The folder of a panel could not be read.
    pub failed: [bool; 2],
    /// A file for the shell to open.
    pub launch: Option<PathBuf>,
    /// A file in an archive for the viewer.
    pub view: Option<PathBuf>,
}

impl Effects {
    /// Adds what a later command changed.
    pub fn merge(&mut self, later: Effects) {
        for (mine, theirs) in self.panels.iter_mut().zip(later.panels) {
            mine.merge(theirs);
        }
        for (mine, theirs) in self.tabs.iter_mut().zip(later.tabs) {
            *mine |= theirs;
        }
        self.active_changed |= later.active_changed;
        if later.view.is_some() {
            self.view = later.view;
        }
        if later.launch.is_some() {
            self.launch = later.launch;
        }
    }

    fn panel(&mut self, side: Side) -> &mut ViewChange {
        &mut self.panels[side.index()]
    }
}

/// A visited location and the entry the cursor was on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub path: PathBuf,
    pub focus: Option<OsString>,
}

/// Back and forward stacks; the most recent place is last.
#[derive(Debug, Clone, Default)]
pub struct History {
    pub back: Vec<Place>,
    pub forward: Vec<Place>,
}

/// Whether a tab may leave its folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum TabLock {
    #[default]
    Open,
    /// Other folders open in a new tab.
    Folder,
    /// It may, but keeps the title of the folder it belongs to, and is back
    /// there when it is shown again after another tab.
    Home(PathBuf),
}

/// What the user gave a tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabTag {
    /// Shown in place of the folder's name.
    pub name: Option<String>,
    pub lock: TabLock,
}

/// A tab. While it is shown, only its tag is here.
#[derive(Debug, Default)]
struct Tab {
    state: TabState,
    history: History,
    tag: TabTag,
}

impl Tab {
    /// For a tab that is not shown (any more): one that belongs to a folder
    /// is there again. The place it was at is a step back in its history.
    fn go_home(&mut self) {
        let TabLock::Home(home) = &self.tag.lock else {
            return;
        };
        let Some(at) = self.state.location.as_ref() else {
            return;
        };
        if same_place(at, home) {
            return;
        }
        self.history.back.push(Place {
            path: at.clone(),
            focus: None,
        });
        self.history.forward.clear();
        self.state = TabState {
            location: Some(home.clone()),
            ..TabState::default()
        };
    }
}

/// A panel's tabs. The shown tab lives in the panel and the navigator's
/// history; its slot here has only its tag until another tab is shown.
#[derive(Debug)]
struct Tabs {
    list: Vec<Tab>,
    active: usize,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            list: vec![Tab::default()],
            active: 0,
        }
    }
}

#[derive(Debug)]
pub struct Navigator {
    panels: [Panel; 2],
    history: [History; 2],
    tabs: [Tabs; 2],
    /// The last location each panel showed on each drive.
    drive_places: [HashMap<char, PathBuf>; 2],
    active: Side,
    loader: Loader,
    /// Marks to have back: saved by hand, or those that a job took off.
    saved_marks: HashSet<String>,
}

impl Navigator {
    /// With a watcher, shown locations refresh themselves when they change.
    pub fn new(
        enumerator: Arc<dyn Enumerator>,
        watcher: Option<Arc<dyn Watcher>>,
        waker: Waker,
    ) -> Self {
        Self {
            panels: [Panel::new(), Panel::new()],
            history: Default::default(),
            tabs: Default::default(),
            drive_places: Default::default(),
            active: Side::Left,
            loader: Loader::new(enumerator, watcher, waker),
            saved_marks: HashSet::new(),
        }
    }

    pub fn panel(&self, side: Side) -> &Panel {
        &self.panels[side.index()]
    }

    pub fn active(&self) -> Side {
        self.active
    }

    /// Where choosing drive `letter` takes a panel: to the folder of the
    /// other panel when that is on this drive. Otherwise, or when both show
    /// the same folder already, to its root when the panel is on that drive,
    /// else to the last location it showed there.
    pub fn drive_target(&self, side: Side, letter: char) -> PathBuf {
        let letter = letter.to_ascii_uppercase();
        let here = self.panel(side).location();
        let there = self.panel(side.other()).location();
        if let Some(there) = there.filter(|at| location::drive_letter(at) == Some(letter))
            && here.is_none_or(|at| !same_place(at, there))
        {
            return there.to_path_buf();
        }
        let current = here.and_then(location::drive_letter);
        if current == Some(letter) {
            return location::drive_root(letter);
        }
        self.drive_places[side.index()]
            .get(&letter)
            .cloned()
            .unwrap_or_else(|| location::drive_root(letter))
    }

    /// Tab labels of a panel and the index of the shown tab. A label is the
    /// given name, the folder name, or the drive for a root; `*` marks a
    /// locked tab, which has the name of the folder it belongs to.
    pub fn tabs(&self, side: Side) -> (Vec<String>, usize) {
        let tabs = &self.tabs[side.index()];
        let labels = tabs
            .list
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let location = match &tab.tag.lock {
                    TabLock::Home(home) => Some(home.as_path()),
                    _ => self.tab_location(side, i),
                };
                let label = match &tab.tag.name {
                    Some(name) => name.clone(),
                    None => tab_label(location),
                };
                match &tab.tag.lock {
                    TabLock::Open => label,
                    TabLock::Folder | TabLock::Home(_) => format!("*{label}"),
                }
            })
            .collect();
        (labels, tabs.active)
    }

    pub fn tab_location(&self, side: Side, index: usize) -> Option<&Path> {
        let tabs = &self.tabs[side.index()];
        if index == tabs.active {
            self.panel(side).location()
        } else {
            tabs.list.get(index)?.state.location.as_deref()
        }
    }

    pub fn tab_tag(&self, side: Side, index: usize) -> TabTag {
        let tab = self.tabs[side.index()].list.get(index);
        tab.map(|tab| tab.tag.clone()).unwrap_or_default()
    }

    pub fn set_tab_tag(&mut self, side: Side, index: usize, tag: TabTag) -> Effects {
        if let Some(tab) = self.tabs[side.index()].list.get_mut(index) {
            tab.tag = tag;
        }
        tabs_changed(side)
    }

    /// Every tab's state, the shown one taken live, for saving: a branch
    /// view counts as the folder it was opened from.
    pub fn tab_states(&self, side: Side) -> (Vec<TabState>, usize) {
        let tabs = &self.tabs[side.index()];
        let states = tabs
            .list
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                if i == tabs.active {
                    self.panel(side).snapshot().settled()
                } else {
                    tab.state.clone().settled()
                }
            })
            .collect();
        (states, tabs.active)
    }

    /// Replaces a panel's tabs (restoring a session) and shows `active`.
    pub fn open_tabs(
        &mut self,
        side: Side,
        states: Vec<(TabState, TabTag)>,
        active: usize,
    ) -> Effects {
        if states.is_empty() {
            return Effects::default();
        }
        let active = active.min(states.len() - 1);
        let tabs = &mut self.tabs[side.index()];
        tabs.list = states
            .into_iter()
            .enumerate()
            .map(|(i, (state, tag))| {
                let mut tab = Tab {
                    state,
                    tag,
                    ..Tab::default()
                };
                if i != active {
                    tab.go_home();
                }
                tab
            })
            .collect();
        tabs.active = active;
        self.history[side.index()] = History::default();
        let state = std::mem::take(&mut tabs.list[active].state);
        let mut effects = self.show_state(side, state);
        effects.tabs[side.index()] = true;
        effects
    }

    fn new_tab(&mut self, side: Side) -> Effects {
        // The copy is the panel as it is: nothing to load.
        let state = self.panel(side).snapshot();
        let history = self.history[side.index()].clone();
        let tabs = &mut self.tabs[side.index()];
        let shown = &mut tabs.list[tabs.active];
        (shown.state, shown.history) = (state, history);
        shown.go_home();
        tabs.active += 1;
        tabs.list.insert(tabs.active, Tab::default());
        tabs_changed(side)
    }

    /// Adds tabs behind the last one without showing them.
    pub fn add_tabs(&mut self, side: Side, added: Vec<(TabState, TabTag)>) -> Effects {
        let tabs = &mut self.tabs[side.index()];
        tabs.list.extend(added.into_iter().map(|(state, tag)| Tab {
            state,
            tag,
            ..Tab::default()
        }));
        tabs_changed(side)
    }

    /// A tab's view and history, whether it is shown or not.
    fn tab_copy(&self, side: Side, index: usize) -> Option<Tab> {
        let tabs = &self.tabs[side.index()];
        let tab = tabs.list.get(index)?;
        let (state, history) = if index == tabs.active {
            (
                self.panel(side).snapshot(),
                self.history[side.index()].clone(),
            )
        } else {
            (tab.state.clone(), tab.history.clone())
        };
        Some(Tab {
            state,
            history,
            tag: TabTag::default(),
        })
    }

    /// Puts a copy of a tab right behind it, without showing it.
    pub fn duplicate_tab(&mut self, side: Side, index: usize) -> Effects {
        let Some(copy) = self.tab_copy(side, index) else {
            return Effects::default();
        };
        let tabs = &mut self.tabs[side.index()];
        tabs.list.insert(index + 1, copy);
        if index < tabs.active {
            tabs.active += 1;
        }
        tabs_changed(side)
    }

    /// Puts a copy of a tab behind the other panel's shown one, name and
    /// lock included.
    pub fn copy_tab(&mut self, side: Side, index: usize) -> Effects {
        let Some(mut copy) = self.tab_copy(side, index) else {
            return Effects::default();
        };
        copy.tag = self.tab_tag(side, index);
        let other = side.other();
        let tabs = &mut self.tabs[other.index()];
        tabs.list.insert(tabs.active + 1, copy);
        tabs_changed(other)
    }

    /// Moves a tab to another place in the strip. The shown one stays shown.
    pub fn move_tab(&mut self, side: Side, from: usize, to: usize) -> Effects {
        let tabs = &mut self.tabs[side.index()];
        if from == to || from.max(to) >= tabs.list.len() {
            return Effects::default();
        }
        let tab = tabs.list.remove(from);
        tabs.list.insert(to, tab);
        tabs.active = match tabs.active {
            shown if shown == from => to,
            shown if from < shown && shown <= to => shown - 1,
            shown if to <= shown && shown < from => shown + 1,
            shown => shown,
        };
        tabs_changed(side)
    }

    /// Closes every tab but the shown one and the locked ones.
    pub fn close_all_tabs(&mut self, side: Side) -> Effects {
        self.retain_tabs(side, |_, tag| tag.lock != TabLock::Open)
    }

    /// Closes tabs whose folder another tab shows. The shown tab and the
    /// locked ones stay.
    pub fn close_duplicate_tabs(&mut self, side: Side) -> Effects {
        let key = |path: &Path| path.to_string_lossy().to_lowercase();
        let tabs = &self.tabs[side.index()];
        let mut seen: HashSet<Option<String>> = tabs
            .list
            .iter()
            .enumerate()
            .filter(|(i, tab)| *i == tabs.active || tab.tag.lock != TabLock::Open)
            .map(|(i, _)| self.tab_location(side, i).map(key))
            .collect();
        self.retain_tabs(side, |state, tag| {
            tag.lock != TabLock::Open || seen.insert(state.location.as_deref().map(key))
        })
    }

    /// Keeps the shown tab, and others as `keep` says.
    fn retain_tabs(
        &mut self,
        side: Side,
        mut keep: impl FnMut(&TabState, &TabTag) -> bool,
    ) -> Effects {
        let tabs = &mut self.tabs[side.index()];
        let (shown, mut index, mut before) = (tabs.active, 0, 0);
        tabs.list.retain(|tab| {
            let kept = index == shown || keep(&tab.state, &tab.tag);
            before += usize::from(kept && index < shown);
            index += 1;
            kept
        });
        tabs.active = before;
        tabs_changed(side)
    }

    /// Takes a tab back to the folder it is locked to.
    pub fn tab_home(&mut self, side: Side) -> Effects {
        let index = self.tabs[side.index()].active;
        match self.tab_tag(side, index).lock {
            TabLock::Home(home)
                if self
                    .tab_location(side, index)
                    .is_some_and(|at| !same_place(at, &home)) =>
            {
                self.navigate(side, home, None)
            }
            _ => Effects::default(),
        }
    }

    /// A tab locked to its folder stays there: `path` gets a new tab.
    /// Returns whether it did.
    fn spare_locked_tab(&mut self, side: Side, path: &Path) -> bool {
        let index = self.tabs[side.index()].active;
        let leaves = self.tab_tag(side, index).lock == TabLock::Folder
            && self
                .tab_location(side, index)
                .is_some_and(|at| !same_place(at, path));
        if leaves {
            self.new_tab(side);
        }
        leaves
    }

    fn close_shown_tab(&mut self, side: Side) -> Effects {
        self.close_tab(side, self.tabs[side.index()].active)
    }

    /// Closes a tab, unless it is the last one.
    pub fn close_tab(&mut self, side: Side, index: usize) -> Effects {
        let tabs = &mut self.tabs[side.index()];
        if tabs.list.len() < 2 || index >= tabs.list.len() {
            return Effects::default();
        }
        tabs.list.remove(index);
        if index != tabs.active {
            tabs.active -= usize::from(index < tabs.active);
            return tabs_changed(side);
        }
        // The tab to the right takes its place, or the new last one.
        tabs.active = tabs.active.min(tabs.list.len() - 1);
        self.show_tab(side)
    }

    /// Moves the active tab's view from its slot into the panel.
    fn show_tab(&mut self, side: Side) -> Effects {
        let tabs = &mut self.tabs[side.index()];
        let tab = &mut tabs.list[tabs.active];
        let state = std::mem::take(&mut tab.state);
        self.history[side.index()] = std::mem::take(&mut tab.history);
        let mut effects = self.show_state(side, state);
        effects.tabs[side.index()] = true;
        effects
    }

    fn select_tab(&mut self, side: Side, index: usize) -> Effects {
        let tabs = &self.tabs[side.index()];
        if index == tabs.active || index >= tabs.list.len() {
            return Effects::default();
        }
        let state = self.panel(side).snapshot();
        let history = std::mem::take(&mut self.history[side.index()]);
        let tabs = &mut self.tabs[side.index()];
        let shown = &mut tabs.list[tabs.active];
        (shown.state, shown.history) = (state, history);
        shown.go_home();
        tabs.active = index;
        self.show_tab(side)
    }

    fn step_tab(&mut self, side: Side, forward: bool) -> Effects {
        let tabs = &self.tabs[side.index()];
        let count = tabs.list.len();
        let index = if forward {
            (tabs.active + 1) % count
        } else {
            (tabs.active + count - 1) % count
        };
        self.select_tab(side, index)
    }

    /// Shows a tab's state in the panel and starts listing its location.
    fn show_state(&mut self, side: Side, state: TabState) -> Effects {
        let panel = &mut self.panels[side.index()];
        let mut effects = Effects::default();
        if let Some((request, change)) = panel.restore(state) {
            let path = panel.location().map(Path::to_path_buf);
            if let Some(path) = path {
                self.started(side, request, path);
            }
            effects.panel(side).merge(change);
        }
        effects
    }

    /// Bookkeeping for a load that was just begun.
    fn started(&mut self, side: Side, request: crate::panel::RequestId, path: PathBuf) {
        let listing = self.panel(side).branch().cloned();
        // The folder searched is not a place the user went to.
        if !matches!(listing, Some(Listing::Found(_)))
            && let Some(letter) = location::drive_letter(&path)
        {
            self.drive_places[side.index()].insert(letter, path.clone());
        }
        self.loader.start(side, request, path, listing);
    }

    pub fn history(&self, side: Side) -> &History {
        &self.history[side.index()]
    }

    /// Shows `path` in a panel, with the cursor on `focus` once it arrives.
    /// The place being left goes into the panel's history.
    /// A locked tab stays where it is, and a new one shows `path`.
    pub fn navigate(&mut self, side: Side, path: PathBuf, focus: Option<OsString>) -> Effects {
        let opened = self.spare_locked_tab(side, &path);
        if let Some(current) = self.place(side)
            && current.path != path
        {
            let history = &mut self.history[side.index()];
            history.back.push(current);
            if history.back.len() > tuning::numbers().history_length as usize {
                history.back.remove(0);
            }
            history.forward.clear();
        }
        let mut effects = self.load(side, path, focus, false);
        effects.tabs[side.index()] |= opened;
        effects
    }

    /// Takes all tabs out of places that are `gone`: the shown ones back to
    /// where they were before, the others to `home`. A tab locked to a folder
    /// that is still there goes to that and stays locked.
    pub fn leave(&mut self, gone: &dyn Fn(&Path) -> bool, home: &Path) -> Effects {
        let mut effects = Effects::default();
        for side in [Side::Left, Side::Right] {
            let at = side.index();
            for index in 0..self.tabs[at].list.len() {
                if !self.tab_location(side, index).is_some_and(gone) {
                    continue;
                }
                let shown = index == self.tabs[at].active;
                let tab = &mut self.tabs[at].list[index];
                let own = match &tab.tag.lock {
                    TabLock::Home(own) if !gone(own) => Some(own.clone()),
                    _ => None,
                };
                if own.is_none() {
                    tab.tag.lock = TabLock::Open;
                }
                effects.tabs[at] = true;
                if !shown {
                    tab.state = TabState {
                        location: Some(own.unwrap_or_else(|| home.to_path_buf())),
                        sort: tab.state.sort,
                        ..TabState::default()
                    };
                    continue;
                }
                let before = self.history[at].back.iter().rev();
                let before = before.map(|place| &place.path);
                let before = before.into_iter().find(|path| !device::is_on(path));
                let to = own.as_ref().or(before).map_or(home, PathBuf::as_path);
                let to = to.to_path_buf();
                let moved = self.navigate(side, to, None);
                effects.panels[at] = moved.panels[at].clone();
                effects.failed[at] = moved.failed[at];
            }
        }
        effects
    }

    fn place(&self, side: Side) -> Option<Place> {
        let (path, focus) = self.panel(side).place()?;
        Some(Place { path, focus })
    }

    /// Moves `steps` places back (or forward) in a panel's history.
    fn step_history(&mut self, side: Side, back: bool, steps: usize) -> Effects {
        let Some(current) = self.place(side) else {
            return Effects::default();
        };
        let history = &mut self.history[side.index()];
        let (source, target_stack) = if back {
            (&mut history.back, &mut history.forward)
        } else {
            (&mut history.forward, &mut history.back)
        };
        let mut target: Option<Place> = None;
        for _ in 0..steps.max(1) {
            let Some(place) = source.pop() else { break };
            // The place we leave, then every place we pass, go the other way.
            target_stack.push(target.replace(place).unwrap_or_else(|| current.clone()));
        }
        match target {
            Some(place) => {
                // The stacks have moved on, so the new tab takes them along
                // and the locked one keeps a copy.
                let opened = self.spare_locked_tab(side, &place.path);
                let mut effects = self.load(side, place.path, place.focus, false);
                effects.tabs[side.index()] |= opened;
                effects
            }
            None => Effects::default(),
        }
    }

    /// Re-lists a panel's location, keeping marks and filter, with the
    /// cursor on `focus` once it arrives (for example a folder just made).
    pub fn reload_with_focus(&mut self, side: Side, focus: OsString) -> Effects {
        match self.panel(side).location().map(Path::to_path_buf) {
            Some(path) => self.load(side, path, Some(focus), true),
            None => Effects::default(),
        }
    }

    /// After a job: re-lists each panel that shows `folder`. `done` items
    /// lose their marks; the cursor goes to `focus` when given.
    pub fn refresh_folder(
        &mut self,
        folder: &Path,
        done: &[OsString],
        focus: Option<&OsStr>,
    ) -> Effects {
        let mut effects = Effects::default();
        let wanted = folder.to_string_lossy().to_lowercase();
        for side in [Side::Left, Side::Right] {
            let panel = &mut self.panels[side.index()];
            let shown = panel
                .location()
                .is_some_and(|l| l.to_string_lossy().to_lowercase() == wanted);
            if !shown || panel.branch().is_some() {
                continue;
            }
            let before = panel.marked_keys();
            let mut change = panel.unmark(done);
            if !change.is_empty() {
                self.saved_marks = before;
            }
            if let Some(name) = focus {
                panel.also_show(name);
            }
            if let Some((path, cursor)) = panel.refresh_action() {
                let cursor = focus.map(OsStr::to_os_string).or(cursor);
                let (request, loading) = panel.begin_load(path.clone(), cursor, true);
                change.merge(loading);
                self.started(side, request, path);
            }
            effects.panel(side).merge(change);
        }
        effects
    }

    /// After a job or a delete: brings branch views up to date, which do
    /// not watch their folders. `names` in `folder` may be gone, `done` lose
    /// their marks, and files may have been `added` anywhere below that
    /// folder, which takes a new scan of a branch view; search results get
    /// nothing new. The cursor goes to `focus`, the new name of a renamed
    /// item.
    pub fn refresh_branches(
        &mut self,
        folder: &Path,
        names: &[OsString],
        done: &[OsString],
        added: Option<&Path>,
        focus: Option<&OsStr>,
    ) -> Effects {
        let mut effects = Effects::default();
        for side in [Side::Left, Side::Right] {
            let panel = &mut self.panels[side.index()];
            let (Some(root), true) = (
                panel.location().map(Path::to_path_buf),
                panel.branch().is_some(),
            ) else {
                continue;
            };
            let below = |names: &[OsString]| -> Vec<OsString> {
                names
                    .iter()
                    .filter_map(|name| relative_to(&root, &folder.join(name)))
                    .map(PathBuf::into_os_string)
                    .collect()
            };
            let mut focus = focus.and_then(|name| relative_to(&root, &folder.join(name)));
            let before = panel.marked_keys();
            let change = panel.unmark(&below(done));
            if !change.is_empty() {
                self.saved_marks = before;
            }
            effects.panel(side).merge(change);
            let found = matches!(panel.branch(), Some(Listing::Found(_)));
            let scan_again = !found
                && added.is_some_and(|added| {
                    relative_to(&root, added).is_some() || relative_to(added, &root).is_some()
                });
            if scan_again && let Some((path, cursor)) = panel.refresh_action() {
                let focus = focus.map(PathBuf::into_os_string).or(cursor);
                let (request, change) = panel.begin_load(path.clone(), focus, true);
                effects.panel(side).merge(change);
                self.started(side, request, path);
                continue;
            }
            // What is listed at or below the folders and files touched.
            // Those above the root touch everything.
            let touched: HashSet<String> = names
                .iter()
                .map(|name| folder.join(name))
                .chain(added.map(Path::to_path_buf))
                .filter_map(|path| {
                    relative_to(&root, &path)
                        .or_else(|| relative_to(&path, &root).map(|_| PathBuf::new()))
                })
                .map(|path| path.to_string_lossy().to_lowercase())
                .collect();
            let mut paths = panel.listed_below(&touched);
            if let (Some(to), [name]) = (&focus, names) {
                if paths.is_empty() {
                    // Renamed in the other panel, and not listed here.
                    focus = None;
                } else if let Some(from) = relative_to(&root, &folder.join(name)) {
                    panel.follow_renames(&|path| after_rename(path, &from, to));
                    paths.extend(
                        panel.listed_below(&HashSet::from([to.to_string_lossy().to_lowercase()])),
                    );
                    paths.push(to.clone());
                }
            }
            if !found && *panel.state() == LoadState::Loading {
                // The scan may still deliver what is gone by now.
                paths.extend(below(names).into_iter().map(PathBuf::from));
            }
            if !paths.is_empty() {
                let request = panel.request();
                let focus = focus.map(PathBuf::into_os_string);
                self.loader
                    .recheck(side, request, root, paths, found, focus);
            }
        }
        effects
    }

    /// After a multi-rename: shows the new names, given as old and new full
    /// paths, with the cursor still on its item. Renamed items lose their
    /// marks.
    pub fn items_renamed(&mut self, renamed: &[(PathBuf, PathBuf)]) -> Effects {
        let mut effects = Effects::default();
        for side in [Side::Left, Side::Right] {
            let panel = &mut self.panels[side.index()];
            let Some(root) = panel.location().map(Path::to_path_buf) else {
                continue;
            };
            let exact = device::abilities(&root).like_unix;
            let fold = |path: &Path| match path.to_string_lossy() {
                name if exact => name.into_owned(),
                name => name.to_lowercase(),
            };
            let below: HashMap<String, PathBuf> = renamed
                .iter()
                .filter_map(|(from, to)| {
                    Some((fold(&relative_to(&root, from)?), relative_to(&root, to)?))
                })
                // Not the folder shown itself.
                .filter(|(from, _)| !from.is_empty())
                .collect();
            // The new path of an item, or of one inside a renamed folder.
            let new_path = |path: &Path| {
                path.ancestors().find_map(|above| {
                    let new = below.get(&fold(above))?;
                    after_rename(path, above, new)
                })
            };
            let old: Vec<OsString> = below.keys().map(OsString::from).collect();
            let touched: HashSet<String> = below.keys().cloned().collect();
            let mut paths = panel.listed_below(&touched);
            if paths.is_empty() {
                continue;
            }
            let cursor = panel.cursor_name();
            let focus =
                cursor.map(|name| new_path(Path::new(&name)).map_or(name, PathBuf::into_os_string));
            effects.panel(side).merge(panel.unmark(&old));
            let scanning = *panel.state() == LoadState::Loading;
            let found = matches!(panel.branch(), Some(Listing::Found(_)));
            panel.follow_renames(&new_path);
            // Only a finished branch view is worth not listing again.
            if panel.branch().is_none() || scanning || found {
                let (request, change) = panel.begin_load(root.clone(), focus, true);
                effects.panel(side).merge(change);
                self.started(side, request, root);
                continue;
            }
            let new: Vec<PathBuf> = paths.iter().filter_map(|p| new_path(p)).collect();
            paths.extend(new);
            let request = panel.request();
            self.loader
                .recheck(side, request, root, paths, false, focus);
        }
        effects
    }

    /// Ctrl+B: every file below the active panel's folder, or back.
    pub fn toggle_branch(&mut self, options: BranchOptions) -> Effects {
        if self.panel(self.active).branch().is_some() {
            self.leave_branch()
        } else {
            self.show_branch(options)
        }
    }

    pub fn show_branch(&mut self, options: BranchOptions) -> Effects {
        let side = self.active;
        let shown = self.panels[side.index()].show_branch(options);
        self.reloading(side, shown)
    }

    /// Shows search results in the active panel; Ctrl+B, Backspace and
    /// `..` return to its folder.
    pub fn show_found(&mut self, found: Found) -> Effects {
        let side = self.active;
        let shown = self.panels[side.index()].show_found(found);
        self.reloading(side, Some(shown))
    }

    fn leave_branch(&mut self) -> Effects {
        let side = self.active;
        let left = self.panels[side.index()].leave_branch();
        self.reloading(side, left)
    }

    fn reloading(
        &mut self,
        side: Side,
        begun: Option<(crate::panel::RequestId, ViewChange)>,
    ) -> Effects {
        let mut effects = Effects::default();
        if let Some((request, change)) = begun
            && let Some(path) = self.panel(side).location().map(Path::to_path_buf)
        {
            self.started(side, request, path);
            effects.panel(side).merge(change);
        }
        effects
    }

    /// Stops the active panel's branch scan, keeping what was found, or
    /// leaves an archive that is still being read. `None` when there is
    /// nothing to stop.
    pub fn stop_scan(&mut self) -> Option<Effects> {
        let side = self.active;
        let panel = self.panel(side);
        if panel.archive_reading().is_some()
            && panel.branch().is_none()
            && let Some((archive, _)) = panel.location().and_then(crate::archive::locate)
        {
            let name = archive.file_name().map(Into::into);
            return Some(self.navigate(side, archive.parent()?.to_path_buf(), name));
        }
        let change = self.panels[side.index()].stop_scan()?;
        self.loader.stop(side);
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        Some(effects)
    }

    /// Shows files that can be run right after the folders, in both panels.
    pub fn set_programs_first(&mut self, on: bool) -> Effects {
        let mut effects = Effects::default();
        for side in [Side::Left, Side::Right] {
            *effects.panel(side) = self.panels[side.index()].set_programs_first(on);
        }
        effects
    }

    /// Quick filter for the active panel; empty text removes it.
    pub fn set_filter(&mut self, text: &str) -> Effects {
        let side = self.active;
        let change = self.panels[side.index()].set_filter(text);
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        effects
    }

    /// Any filter for the active panel, or none.
    pub fn show_only(&mut self, filter: Option<Filter>) -> Effects {
        let side = self.active;
        let change = self.panels[side.index()].show_only(filter);
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        effects
    }

    /// Drops the filter of the active panel; the one that hides the same
    /// files in both.
    pub fn drop_filter(&mut self) -> Effects {
        let hides_same = |panel: &Panel| panel.filter().is_some_and(Filter::hides_same);
        let both = hides_same(self.panel(self.active));
        let mut effects = Effects::default();
        for side in [Side::Left, Side::Right] {
            let panel = &mut self.panels[side.index()];
            if side == self.active || (both && hides_same(panel)) {
                effects.panel(side).merge(panel.show_only(None));
            }
        }
        effects
    }

    /// Whether marks are saved, see [`Command::RestoreMarks`].
    pub fn has_saved_marks(&self) -> bool {
        !self.saved_marks.is_empty()
    }

    /// Marks the files with the extension of the one under the cursor.
    /// `None` when there is no file.
    pub fn mark_same_extension(&mut self) -> Option<Effects> {
        let side = self.active;
        let change = self.panels[side.index()].mark_same_extension()?;
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        Some(effects)
    }

    /// Marks what a list names: names or paths below the location, or full
    /// paths. Anything else loses its mark. Returns also how many of them are
    /// not shown.
    pub fn mark_listed(&mut self, lines: &[String]) -> (Effects, usize) {
        let side = self.active;
        let panel = &mut self.panels[side.index()];
        let root = panel.location().map(|at| {
            let mut root = key_of(Some(at), at);
            if !root.ends_with(['\\', '/']) {
                root.push(std::path::MAIN_SEPARATOR);
            }
            root
        });
        let keys = lines.iter().map(|line| {
            let line = key_of(
                panel.location(),
                Path::new(line.trim_end_matches(['\\', '/'])),
            );
            let below = root.as_ref().and_then(|root| line.strip_prefix(root));
            below.map(str::to_owned).unwrap_or(line)
        });
        let keys: HashSet<String> = keys.filter(|key| !key.is_empty()).collect();
        let mut effects = Effects::default();
        let change = panel.mark_keys(&keys);
        effects.panel(side).merge(change);
        (effects, keys.len() - panel.marked_keys().len())
    }

    /// Marks or unmarks the active panel's entries that match `mask`.
    pub fn mark_by_mask(&mut self, mask: &str, mark: bool) -> Effects {
        let side = self.active;
        let change = self.panels[side.index()].mark_by_mask(&Mask::parse(mask), mark);
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        effects
    }

    /// What the two panels show, to compare it; or why it cannot be.
    pub fn compared(&self) -> Result<[Listed; 2], String> {
        let [left, right] = &self.panels;
        for panel in [left, right] {
            match panel.state() {
                LoadState::Complete => {}
                LoadState::Loading => {
                    return Err("A panel is still being read. Compare when it is done.".into());
                }
                LoadState::Stopped => {
                    return Err("A branch view was stopped before it was complete.".into());
                }
                LoadState::Idle | LoadState::Failed(_) => {
                    return Err("Both panels must show a folder.".into());
                }
            }
            if matches!(panel.branch(), Some(Listing::Found(_))) {
                return Err("Search results cannot be compared, only folders.".into());
            }
        }
        if left.branch() != right.branch() {
            return Err(
                "To compare branch views, open one with the same options in both panels.".into(),
            );
        }
        let (Some(l), Some(r)) = (left.location(), right.location()) else {
            return Err("Both panels must show a folder.".into());
        };
        if relative_to(l, r).is_some_and(|rest| rest.as_os_str().is_empty()) {
            return Err("Both panels show the same folder.".into());
        }
        Ok([(left, l), (right, r)].map(|(panel, root)| Listed {
            root: root.to_path_buf(),
            items: panel.compare_items(),
            in_archive: panel.in_archive(),
            gaps: panel.scan().is_some_and(|scan| scan.unreadable > 0),
        }))
    }

    /// Marks what a comparison of `sides` found. Returns also how many
    /// items the quick filters hide. With `hide_same` files that are the same
    /// are hidden instead of what the filters hid. `None` when the panels do
    /// not show the same any more.
    pub fn mark_compared(
        &mut self,
        sides: [Listed; 2],
        found: &Comparison,
        hide_same: bool,
    ) -> Option<(Effects, usize)> {
        let now = self.compared().ok()?;
        if !sides.into_iter().zip(now).all(|(a, b)| a.same_as(b)) {
            return None;
        }
        let mut effects = Effects::default();
        let mut hidden = 0;
        for side in [Side::Left, Side::Right] {
            let panel = &mut self.panels[side.index()];
            if hide_same {
                let same = found.same_paths[side.index()].iter();
                let same = same.map(|path| key_of(panel.location(), path));
                let filter = Filter::except_same(same.collect());
                effects.panel(side).merge(panel.show_only(Some(filter)));
            }
            let marks = &found.marks[side.index()];
            let (change, more) = self.panels[side.index()].mark_only(marks);
            effects.panel(side).merge(change);
            hidden += more;
        }
        Some((effects, hidden))
    }

    /// Type-ahead in the active panel (see `Panel::jump_to_prefix`).
    pub fn jump_to_prefix(&mut self, prefix: &str, next: bool) -> Effects {
        let side = self.active;
        let change = self.panels[side.index()].jump_to_prefix(prefix, next);
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        effects
    }

    fn load(
        &mut self,
        side: Side,
        path: PathBuf,
        focus: Option<OsString>,
        keep_marks: bool,
    ) -> Effects {
        let panel = &mut self.panels[side.index()];
        let (request, change) = panel.begin_load(path.clone(), focus, keep_marks);
        self.started(side, request, path);
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        effects
    }

    /// Shows the size of what is in a folder, see
    /// [`Panel::set_folder_size`].
    pub fn count_folder(&mut self, side: Side, key: &str) -> Effects {
        let mut effects = Effects::default();
        let change = self.panels[side.index()].count_folder(key);
        effects.panel(side).merge(change);
        effects
    }

    pub fn set_folder_size(&mut self, side: Side, request: u64, key: &str, size: u64) -> Effects {
        let mut effects = Effects::default();
        let change = self.panels[side.index()].set_folder_size(request, key, size);
        effects.panel(side).merge(change);
        effects
    }

    pub fn execute(&mut self, command: Command) -> Effects {
        let side = self.active;
        let panel = &mut self.panels[side.index()];
        let change = match command {
            Command::CursorUp => panel.cursor_up(1),
            Command::CursorDown => panel.cursor_down(1),
            Command::PageUp(rows) => panel.cursor_up(rows.max(1)),
            Command::PageDown(rows) => panel.cursor_down(rows.max(1)),
            Command::Home => panel.cursor_home(),
            Command::End => panel.cursor_end(),
            Command::SetCursor(row) => panel.set_cursor(row),
            Command::ToggleMarkAndAdvance => panel.toggle_mark_and_advance(),
            Command::ToggleMark(row) => panel.toggle_mark(row),
            Command::SortBy(key) => panel.set_sort(key),
            Command::Open => {
                let action = panel.open_cursor();
                return self.open(action);
            }
            Command::GoParent => {
                let action = panel.parent_action();
                return self.open(action);
            }
            Command::Refresh => {
                return match panel.refresh_action() {
                    Some((path, focus)) => self.load(side, path, focus, true),
                    None => Effects::default(),
                };
            }
            Command::MarkAll => panel.mark_all(),
            Command::UnmarkAll => panel.unmark_all(),
            Command::SaveMarks => {
                self.saved_marks = panel.marked_keys();
                ViewChange::default()
            }
            Command::RestoreMarks => panel.mark_keys(&self.saved_marks),
            Command::ReverseSort => panel.reverse_sort(),
            Command::InvertMarks { include_folders } => panel.invert_marks(include_folders),
            Command::HistoryBack(steps) => return self.step_history(side, true, steps),
            Command::HistoryForward(steps) => return self.step_history(side, false, steps),
            Command::NewTab => return self.new_tab(side),
            Command::CloseTab => return self.close_shown_tab(side),
            Command::NextTab => return self.step_tab(side, true),
            Command::PreviousTab => return self.step_tab(side, false),
            Command::SelectTab(index) => return self.select_tab(side, index),
            Command::SwitchPanel => return self.activate(side.other()),
            Command::Activate(target) => return self.activate(target),
        };
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        effects
    }

    fn activate(&mut self, side: Side) -> Effects {
        let mut effects = Effects::default();
        if self.active != side {
            self.active = side;
            effects.active_changed = true;
        }
        effects
    }

    fn open(&mut self, action: OpenAction) -> Effects {
        match action {
            OpenAction::None => Effects::default(),
            OpenAction::Navigate { path, focus } => self.navigate(self.active, path, focus),
            OpenAction::LeaveBranch => self.leave_branch(),
            OpenAction::View(path) => Effects {
                view: Some(path),
                ..Effects::default()
            },
            OpenAction::Launch(path) => Effects {
                launch: Some(path),
                ..Effects::default()
            },
        }
    }

    /// Applies every waiting background result. Call when the waker fires.
    pub fn drain_results(&mut self) -> Effects {
        let mut effects = Effects::default();
        for event in self.loader.drain() {
            let (side, change) = match event {
                LoadEvent::Archive {
                    side,
                    request,
                    inside,
                } => (side, self.panels[side.index()].set_archive(request, inside)),
                LoadEvent::Batch {
                    side,
                    request,
                    entries,
                } => (
                    side,
                    self.panels[side.index()].apply_batch(request, entries),
                ),
                LoadEvent::Done {
                    side,
                    request,
                    error,
                    scan,
                } => {
                    let failed = error.is_some();
                    let change = self.panels[side.index()].finish_load(request, error, scan);
                    effects.failed[side.index()] |= failed && change.is_some();
                    (side, change)
                }
                LoadEvent::Update {
                    side,
                    request,
                    update,
                } => (
                    side,
                    self.panels[side.index()].apply_update(request, update),
                ),
                LoadEvent::Lost {
                    side,
                    request,
                    error,
                } => (side, self.panels[side.index()].mark_lost(request, error)),
            };
            if let Some(change) = change {
                effects.panel(side).merge(change);
            }
        }
        effects
    }
}

fn tabs_changed(side: Side) -> Effects {
    let mut effects = Effects::default();
    effects.tabs[side.index()] = true;
    effects
}

fn same_place(a: &Path, b: &Path) -> bool {
    a == b
        || (!device::abilities(a).like_unix
            && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase())
}

/// A tab's label: the folder name, or the drive or share for a root.
fn tab_label(location: Option<&Path>) -> String {
    let Some(location) = location else {
        return String::new();
    };
    match location.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => {
            let text = location.to_string_lossy();
            match text.trim_end_matches(['\\', '/']) {
                "" => text.into_owned(),
                trimmed => trimmed.to_owned(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::entry::{Attributes, Entry, EntryKind};
    use std::io;
    use std::ops::ControlFlow;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, channel};

    /// Serves a fixed tree from memory: "/", "/docs", "/docs/old".
    struct Fixture;

    impl Enumerator for Fixture {
        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            let names: &[(&str, EntryKind)] = match dir.to_str().unwrap() {
                "/" => &[
                    ("docs", EntryKind::Directory),
                    ("readme.txt", EntryKind::File),
                ],
                "/docs" => &[("old", EntryKind::Directory), ("a.txt", EntryKind::File)],
                _ => &[],
            };
            for (name, kind) in names {
                let _ = sink(Entry::new(
                    (*name).into(),
                    *kind,
                    1,
                    None,
                    Attributes::default(),
                ));
            }
            Ok(())
        }

        fn stat(&self, _dir: &Path, _name: &std::ffi::OsStr) -> io::Result<Option<Entry>> {
            Ok(None)
        }
    }

    fn navigator() -> (Navigator, Receiver<()>) {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let waker: Waker = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        (Navigator::new(Arc::new(Fixture), None, waker), rx)
    }

    /// Drains results until both panels finish loading.
    fn settle(nav: &mut Navigator, rx: &Receiver<()>) {
        use crate::panel::LoadState;
        while [Side::Left, Side::Right]
            .iter()
            .any(|&s| *nav.panel(s).state() == LoadState::Loading)
        {
            rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            nav.drain_results();
        }
    }

    fn paths(nav: &Navigator) -> Vec<String> {
        let panel = nav.panel(Side::Left);
        (0..panel.row_count())
            .filter_map(|row| match panel.row(row)? {
                crate::panel::Row::Entry { entry, .. } => {
                    Some(entry.path().to_string_lossy().replace('\\', "/"))
                }
                crate::panel::Row::Parent => None,
            })
            .collect()
    }

    #[test]
    fn a_branch_view_returns_to_the_place_it_came_from() {
        use crate::panel::LoadState;
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::ToggleMarkAndAdvance); // docs; cursor on readme
        nav.set_filter("d");
        nav.toggle_branch(BranchOptions::default());
        settle(&mut nav, &rx);
        assert_eq!(paths(&nav), ["docs/a.txt", "readme.txt"]);
        let panel = nav.panel(Side::Left);
        assert_eq!(panel.filter(), None);
        assert_eq!(panel.scan().map(|s| s.folders), Some(3));
        // Saved tabs and history know the folder, not the view.
        assert_eq!(
            nav.tab_states(Side::Left).0[0]
                .filter
                .as_ref()
                .map(Filter::text),
            Some("d")
        );
        nav.execute(Command::Home);
        nav.execute(Command::Open); // ".." leaves the view
        settle(&mut nav, &rx);
        let panel = nav.panel(Side::Left);
        assert!(panel.branch().is_none());
        assert_eq!(panel.cursor_name(), Some("readme.txt".into()));
        assert_eq!(panel.filter().map(Filter::text), Some("d"));
        assert_eq!(panel.target_names(), ["docs"]);

        // A tab keeps its branch view; stopping labels it.
        nav.set_filter("");
        nav.toggle_branch(BranchOptions::parse("0").unwrap());
        assert!(nav.stop_scan().is_some());
        assert_eq!(*nav.panel(Side::Left).state(), LoadState::Stopped);
        assert!(nav.stop_scan().is_none());
        nav.execute(Command::NewTab);
        nav.toggle_branch(BranchOptions::default());
        nav.execute(Command::PreviousTab);
        settle(&mut nav, &rx);
        assert_eq!(paths(&nav), ["readme.txt"]);
    }

    #[test]
    fn found_items_are_listed_acted_on_once_and_followed() {
        let root = crate::testing::temp_root().join(format!("ferrum-found-{}", std::process::id()));
        let at = |path: &str| root.join(path);
        for file in ["home/h.txt", "in/dir/one.txt", "in/two.txt", "in/other.txt"] {
            std::fs::create_dir_all(at(file).parent().unwrap()).unwrap();
            std::fs::write(at(file), file).unwrap();
        }
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let waker: Waker = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let mut nav = Navigator::new(Arc::new(crate::panel::loader::StdEnumerator), None, waker);
        nav.navigate(Side::Left, at("home"), None);
        settle(&mut nav, &rx);
        nav.execute(Command::CursorDown);
        let hits = ["in/dir", "in/dir/one.txt", "in/two.txt"].map(at);
        let found = Found::new(&[at("in")], hits, "*".into(), false).unwrap();
        nav.show_found(found);
        settle(&mut nav, &rx);
        assert_eq!(paths(&nav), ["dir", "dir/one.txt", "two.txt"]);
        assert!(!nav.panel(Side::Left).incomplete());
        nav.execute(Command::InvertMarks {
            include_folders: true,
        });
        let done = nav.panel(Side::Left).target_names();
        assert_eq!(done, ["dir", "two.txt"], "one.txt goes with its folder");
        while rx.try_recv().is_ok() {}
        // Only one signal is sent until the results are taken.
        nav.drain_results();
        // A copy done: every mark goes, and nothing new joins.
        nav.refresh_branches(&at("in"), &done, &done, Some(&at("in")), None);
        assert_eq!(nav.panel(Side::Left).totals().marked_files, 0);
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        nav.drain_results();
        assert_eq!(paths(&nav), ["dir", "dir/one.txt", "two.txt"]);

        let until = |nav: &mut Navigator, expected: &[&str]| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while paths(nav) != expected && std::time::Instant::now() < end {
                let _ = rx.recv_timeout(std::time::Duration::from_millis(100));
                nav.drain_results();
            }
            assert_eq!(paths(nav), expected);
        };
        // A renamed folder takes its files along, also after a refresh.
        std::fs::rename(at("in/dir"), at("in/new")).unwrap();
        let names = [OsString::from("dir")];
        nav.refresh_branches(&at("in"), &names, &names, None, Some(OsStr::new("new")));
        until(&mut nav, &["new", "new/one.txt", "two.txt"]);
        assert_eq!(nav.panel(Side::Left).cursor_name(), Some("new".into()));
        nav.execute(Command::Refresh);
        until(&mut nav, &["new", "new/one.txt", "two.txt"]);
        // A deleted folder too.
        std::fs::remove_dir_all(at("in/new")).unwrap();
        nav.refresh_branches(&at("in"), &["new".into()], &[], None, None);
        until(&mut nav, &["two.txt"]);

        // History and Backspace know only the folder it was opened from.
        nav.navigate(Side::Left, at("in"), None);
        assert_eq!(
            nav.history(Side::Left).back.last().unwrap().path,
            at("home")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn panels_follow_swapped_names() {
        let root =
            crate::testing::temp_root().join(format!("ferrum-renamed-{}", std::process::id()));
        let at = |path: &str| root.join(path);
        for file in ["a.txt", "b.txt", "sub/c.txt"] {
            std::fs::create_dir_all(at(file).parent().unwrap()).unwrap();
            std::fs::write(at(file), file).unwrap();
        }
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let waker: Waker = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let mut nav = Navigator::new(Arc::new(crate::panel::loader::StdEnumerator), None, waker);
        nav.navigate(Side::Left, root.clone(), Some("a.txt".into()));
        nav.navigate(Side::Right, root.clone(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::Activate(Side::Right));
        let hits = ["a.txt", "sub/c.txt"].map(at);
        nav.show_found(Found::new(std::slice::from_ref(&root), hits, "*".into(), false).unwrap());
        settle(&mut nav, &rx);
        std::fs::rename(at("a.txt"), at("t")).unwrap();
        std::fs::rename(at("b.txt"), at("a.txt")).unwrap();
        std::fs::rename(at("t"), at("b.txt")).unwrap();
        std::fs::rename(at("sub/c.txt"), at("sub/d.txt")).unwrap();
        while rx.try_recv().is_ok() {}
        // Only one signal is sent until the results are taken.
        nav.drain_results();
        nav.items_renamed(&[
            (at("a.txt"), at("b.txt")),
            (at("b.txt"), at("a.txt")),
            (at("sub/c.txt"), at("sub/d.txt")),
        ]);
        settle(&mut nav, &rx);
        assert_eq!(nav.panel(Side::Left).cursor_name(), Some("b.txt".into()));
        let listed = |nav: &Navigator| {
            let panel = nav.panel(Side::Right);
            let mut names: Vec<String> = (0..panel.row_count())
                .filter_map(|row| match panel.row(row)? {
                    crate::panel::Row::Entry { entry, .. } => {
                        Some(entry.path().to_string_lossy().replace('\\', "/"))
                    }
                    crate::panel::Row::Parent => None,
                })
                .collect();
            names.sort();
            names
        };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while listed(&nav) != ["b.txt", "sub/d.txt"] && std::time::Instant::now() < end {
            let _ = rx.recv_timeout(std::time::Duration::from_millis(100));
            nav.drain_results();
        }
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(listed(&nav), ["b.txt", "sub/d.txt"]);
    }

    #[test]
    fn a_finished_job_updates_the_branch_view() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        nav.toggle_branch(BranchOptions::default());
        settle(&mut nav, &rx);
        nav.execute(Command::CursorDown);
        nav.execute(Command::ToggleMarkAndAdvance); // docs/a.txt
        let done: Vec<OsString> = nav.panel(Side::Left).target_names();
        // The fixture says that nothing exists any more.
        nav.refresh_branches(Path::new("/"), &done, &done, None, None);
        while paths(&nav).len() > 1 {
            rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            nav.drain_results();
        }
        assert_eq!(paths(&nav), ["readme.txt"]);
        assert_eq!(nav.panel(Side::Left).totals().marked_files, 0);
    }

    #[test]
    fn history_goes_back_and_forward_to_the_same_entries() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        nav.navigate(Side::Right, "/".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::Open); // "/" -> /docs (cursor on docs)
        settle(&mut nav, &rx);
        nav.execute(Command::CursorDown); // .., old
        nav.execute(Command::Open); // -> /docs/old
        settle(&mut nav, &rx);
        assert_eq!(nav.history(Side::Left).back.len(), 2);

        nav.execute(Command::HistoryBack(1));
        settle(&mut nav, &rx);
        let left = nav.panel(Side::Left);
        assert_eq!(left.location(), Some(Path::new("/docs")));
        assert_eq!(left.cursor_name(), Some("old".into()));

        nav.execute(Command::HistoryBack(1));
        settle(&mut nav, &rx);
        assert_eq!(nav.panel(Side::Left).location(), Some(Path::new("/")));
        assert_eq!(nav.panel(Side::Left).cursor_name(), Some("docs".into()));
        assert!(nav.history(Side::Left).back.is_empty());
        assert!(nav.execute(Command::HistoryBack(1)).panels[0].is_empty());

        nav.execute(Command::HistoryForward(2));
        settle(&mut nav, &rx);
        assert_eq!(
            nav.panel(Side::Left).location(),
            Some(Path::new("/docs/old"))
        );
        let history = nav.history(Side::Left);
        assert_eq!((history.back.len(), history.forward.len()), (2, 0));

        // A new navigation after going back drops the forward places.
        nav.execute(Command::HistoryBack(1));
        settle(&mut nav, &rx);
        nav.execute(Command::GoParent);
        settle(&mut nav, &rx);
        assert!(nav.history(Side::Left).forward.is_empty());
        assert_eq!(nav.history(Side::Right).back.len(), 0, "per panel");
    }

    #[test]
    fn refresh_and_reopening_the_same_place_add_no_history() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::Refresh);
        settle(&mut nav, &rx);
        nav.navigate(Side::Left, "/".into(), None);
        settle(&mut nav, &rx);
        assert!(nav.history(Side::Left).back.is_empty());
    }

    #[test]
    fn drive_selection_returns_to_the_last_place_on_each_drive() {
        let (mut nav, rx) = navigator();
        assert_eq!(nav.drive_target(Side::Left, 'd'), PathBuf::from(r"D:\"));
        nav.navigate(Side::Left, r"D:\work\src".into(), None);
        nav.navigate(Side::Left, r"C:\Windows".into(), None);
        assert_eq!(
            nav.drive_target(Side::Left, 'd'),
            PathBuf::from(r"D:\work\src")
        );
        assert_eq!(
            nav.drive_target(Side::Left, 'C'),
            PathBuf::from(r"C:\"),
            "same drive: root"
        );
        assert_eq!(
            nav.drive_target(Side::Right, 'd'),
            PathBuf::from(r"D:\"),
            "per panel"
        );
        assert_eq!(
            nav.drive_target(Side::Right, 'c'),
            PathBuf::from(r"C:\Windows"),
            "where the other panel is"
        );
        nav.navigate(Side::Right, r"c:\windows".into(), None);
        assert_eq!(
            nav.drive_target(Side::Right, 'c'),
            PathBuf::from(r"C:\"),
            "both there already"
        );
        drop(rx);
    }

    #[test]
    fn marks_come_back_and_are_taken_from_a_list() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/docs".into(), None);
        nav.navigate(Side::Right, "/".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::MarkAll);
        let all = nav.panel(Side::Left).marked_keys();
        assert!(all.len() > 1 && !nav.has_saved_marks());
        nav.refresh_folder(Path::new("/docs"), &["a.txt".into()], None);
        settle(&mut nav, &rx);
        assert_eq!(nav.panel(Side::Left).marked_keys().len(), all.len() - 1);
        nav.execute(Command::RestoreMarks); // as before the job
        assert_eq!(nav.panel(Side::Left).marked_keys(), all);

        let at = |name: &str| format!("/docs{}{name}", std::path::MAIN_SEPARATOR);
        let lines = [
            "A.txt".to_owned(),
            at("old") + "/",
            "gone".into(),
            String::new(),
        ];
        let (_, missing) = nav.mark_listed(&lines);
        assert_eq!(missing, 1);
        assert_eq!(
            nav.panel(Side::Left).marked_keys(),
            HashSet::from(["a.txt".into(), "old".into()])
        );
        nav.execute(Command::SaveMarks);
        nav.execute(Command::UnmarkAll);
        nav.execute(Command::RestoreMarks);
        assert_eq!(nav.panel(Side::Left).marked_keys().len(), 2);

        // What hides the same files goes in both panels together.
        let same = || Some(Filter::except_same(HashSet::from(["a.txt".into()])));
        nav.show_only(same());
        nav.execute(Command::SwitchPanel);
        nav.show_only(same());
        nav.drop_filter();
        assert!(
            [Side::Left, Side::Right]
                .iter()
                .all(|&side| nav.panel(side).filter().is_none())
        );
    }

    #[test]
    fn tabs_keep_location_cursor_marks_filter_and_history() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        nav.navigate(Side::Right, "/".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::Open); // -> /docs: .., old, a.txt
        settle(&mut nav, &rx);
        nav.execute(Command::End);
        nav.execute(Command::ToggleMarkAndAdvance); // marks a.txt
        nav.execute(Command::SortBy(SortKey::Size));
        nav.set_filter("a");

        let effects = nav.execute(Command::NewTab);
        assert!(
            effects.tabs[0] && effects.panels[0].is_empty(),
            "a copy needs no load"
        );
        assert_eq!(
            nav.tabs(Side::Left),
            (vec!["docs".into(), "docs".into()], 1)
        );
        assert_eq!(
            nav.history(Side::Left).back.len(),
            1,
            "the copy keeps the history"
        );

        nav.set_filter("");
        nav.execute(Command::GoParent);
        settle(&mut nav, &rx);
        assert_eq!(nav.tabs(Side::Left), (vec!["docs".into(), "/".into()], 1));

        let effects = nav.execute(Command::PreviousTab);
        assert!(effects.tabs[0] && effects.panels[0].location);
        settle(&mut nav, &rx);
        let left = nav.panel(Side::Left);
        assert_eq!(left.location(), Some(Path::new("/docs")));
        assert_eq!(left.filter().map(Filter::text), Some("a"));
        assert_eq!(left.cursor_name(), Some("a.txt".into()));
        assert_eq!(left.totals().marked_files, 1);
        assert!(left.sort().key == SortKey::Size);
        assert_eq!(nav.history(Side::Left).back.len(), 1);

        nav.execute(Command::NextTab);
        settle(&mut nav, &rx);
        let left = nav.panel(Side::Left);
        assert_eq!(left.location(), Some(Path::new("/")));
        assert_eq!(left.cursor_name(), Some("docs".into()));
        assert_eq!(left.filter(), None);
        assert_eq!(nav.history(Side::Left).back.len(), 2);
        assert_eq!(nav.tabs(Side::Right).0.len(), 1, "tabs are per panel");

        nav.execute(Command::NextTab); // wraps to the first
        settle(&mut nav, &rx);
        assert_eq!(nav.tabs(Side::Left).1, 0);

        nav.execute(Command::CloseTab);
        settle(&mut nav, &rx);
        assert_eq!(nav.tabs(Side::Left), (vec!["/".into()], 0));
        assert_eq!(nav.panel(Side::Left).location(), Some(Path::new("/")));
        assert!(
            !nav.execute(Command::CloseTab).tabs[0],
            "the last tab stays"
        );
    }

    fn labels(nav: &Navigator, side: Side) -> (Vec<String>, usize) {
        nav.tabs(side)
    }

    fn tag(name: Option<&str>, lock: TabLock) -> TabTag {
        TabTag {
            name: name.map(str::to_owned),
            lock,
        }
    }

    #[test]
    fn leaving_a_place_moves_its_tabs() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        nav.navigate(Side::Right, "/".into(), None);
        settle(&mut nav, &rx);
        nav.navigate(Side::Left, "/docs".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::NewTab);
        nav.set_tab_tag(Side::Left, 0, tag(None, TabLock::Folder));
        nav.set_tab_tag(Side::Left, 1, tag(None, TabLock::Folder));
        let gone = |path: &Path| path.starts_with("/docs");
        let effects = nav.leave(&gone, Path::new("/home"));
        assert!(effects.tabs[0] && !effects.tabs[1]);
        settle(&mut nav, &rx);
        assert_eq!(nav.tab_location(Side::Left, 0), Some(Path::new("/home")));
        // Back to where it was before, and in the same tab.
        assert_eq!(nav.tab_location(Side::Left, 1), Some(Path::new("/")));
        assert_eq!(nav.tab_location(Side::Right, 0), Some(Path::new("/")));
        assert_eq!(nav.tab_tag(Side::Left, 1).lock, TabLock::Open);
    }

    #[test]
    fn leaving_a_place_keeps_locks_to_other_folders() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        settle(&mut nav, &rx);
        nav.navigate(Side::Left, "/docs".into(), None);
        settle(&mut nav, &rx);
        for _ in 0..2 {
            nav.execute(Command::NewTab);
        }
        let to = |path: &str| TabLock::Home(path.into());
        nav.set_tab_tag(Side::Left, 0, tag(None, to("/a")));
        nav.set_tab_tag(Side::Left, 1, tag(None, to("/docs")));
        nav.set_tab_tag(Side::Left, 2, tag(Some("mine"), to("/a")));
        let gone = |path: &Path| path.starts_with("/docs");
        nav.leave(&gone, Path::new("/home"));
        settle(&mut nav, &rx);
        let there = |index| nav.tab_location(Side::Left, index).unwrap();
        let lock = |index| nav.tab_tag(Side::Left, index).lock.clone();
        assert_eq!((there(0), lock(0)), (Path::new("/a"), to("/a")));
        // This one belonged to what is gone.
        assert_eq!((there(1), lock(1)), (Path::new("/home"), TabLock::Open));
        assert_eq!((there(2), lock(2)), (Path::new("/a"), to("/a")));
        assert_eq!(nav.tab_tag(Side::Left, 2).name.as_deref(), Some("mine"));
    }

    #[test]
    fn a_locked_tab_opens_other_folders_in_a_new_one() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        settle(&mut nav, &rx);
        nav.set_tab_tag(Side::Left, 0, tag(Some("Home"), TabLock::Folder));
        let effects = nav.navigate(Side::Left, "/docs".into(), None);
        assert!(effects.tabs[0]);
        settle(&mut nav, &rx);
        assert_eq!(
            labels(&nav, Side::Left),
            (vec!["*Home".into(), "docs".into()], 1)
        );
        // Reading it again is no change of folder.
        nav.execute(Command::SelectTab(0));
        settle(&mut nav, &rx);
        nav.navigate(Side::Left, "/".into(), None);
        assert_eq!(labels(&nav, Side::Left).0.len(), 2);
    }

    #[test]
    fn a_loosely_locked_tab_goes_away_and_back() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/docs".into(), None);
        settle(&mut nav, &rx);
        nav.set_tab_tag(Side::Left, 0, tag(None, TabLock::Home("/docs".into())));
        assert_eq!(labels(&nav, Side::Left).0, ["*docs"]);
        nav.navigate(Side::Left, "/docs/old".into(), None);
        settle(&mut nav, &rx);
        assert_eq!(labels(&nav, Side::Left).0, ["*docs"], "the title stays");
        nav.tab_home(Side::Left);
        settle(&mut nav, &rx);
        assert_eq!(nav.panel(Side::Left).location(), Some(Path::new("/docs")));

        nav.navigate(Side::Left, "/docs/old".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::NewTab);
        nav.execute(Command::SelectTab(0));
        settle(&mut nav, &rx);
        assert_eq!(nav.panel(Side::Left).location(), Some(Path::new("/docs")));
        assert_eq!(labels(&nav, Side::Left).0, ["*docs", "old"]);
        nav.execute(Command::HistoryBack(1));
        settle(&mut nav, &rx);
        assert_eq!(
            nav.panel(Side::Left).location(),
            Some(Path::new("/docs/old"))
        );
    }

    #[test]
    fn tabs_are_copied_and_closed_around_the_shown_one() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::NewTab);
        nav.navigate(Side::Left, "/docs".into(), None);
        settle(&mut nav, &rx);
        nav.duplicate_tab(Side::Left, 0);
        nav.duplicate_tab(Side::Left, 2);
        assert_eq!(
            labels(&nav, Side::Left),
            (
                vec!["/".into(), "/".into(), "docs".into(), "docs".into()],
                2
            )
        );
        nav.set_tab_tag(Side::Left, 0, tag(Some("root"), TabLock::Folder));
        nav.copy_tab(Side::Left, 0);
        assert_eq!(labels(&nav, Side::Right).0[1], "*root");
        assert_eq!(labels(&nav, Side::Right).1, 0);

        nav.close_duplicate_tabs(Side::Left);
        assert_eq!(
            labels(&nav, Side::Left),
            (vec!["*root".into(), "docs".into()], 1)
        );
        nav.duplicate_tab(Side::Left, 1);
        nav.close_tab(Side::Left, 0);
        assert_eq!(
            labels(&nav, Side::Left),
            (vec!["docs".into(), "docs".into()], 0)
        );
        nav.set_tab_tag(Side::Left, 1, tag(None, TabLock::Folder));
        nav.add_tabs(Side::Left, vec![(TabState::default(), TabTag::default())]);
        nav.close_all_tabs(Side::Left);
        assert_eq!(
            labels(&nav, Side::Left),
            (vec!["docs".into(), "*docs".into()], 0)
        );
    }

    #[test]
    fn moving_tabs_keeps_the_shown_one() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::NewTab);
        nav.duplicate_tab(Side::Left, 1);
        for (index, name) in ["a", "b", "c"].into_iter().enumerate() {
            nav.set_tab_tag(Side::Left, index, tag(Some(name), TabLock::Open));
        }
        for (from, to) in [
            (0, 2),
            (2, 0),
            (1, 0),
            (0, 1),
            (1, 2),
            (2, 1),
            (0, 0),
            (0, 3),
            (5, 0),
        ] {
            let (before, shown) = nav.tabs(Side::Left);
            let mut expected = before.clone();
            if from.max(to) < expected.len() {
                let tab = expected.remove(from);
                expected.insert(to, tab);
            }
            nav.move_tab(Side::Left, from, to);
            let (after, now) = nav.tabs(Side::Left);
            assert_eq!(after, expected, "{from} to {to}");
            assert_eq!(after[now], before[shown], "{from} to {to}");
        }
    }

    #[test]
    fn tab_states_round_trip_through_open_tabs() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/docs".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::NewTab);
        nav.navigate(Side::Left, "/".into(), None);
        settle(&mut nav, &rx);
        let (states, active) = nav.tab_states(Side::Left);
        assert_eq!(active, 1);
        assert_eq!(states[0].location.as_deref(), Some(Path::new("/docs")));
        assert_eq!(states[1].location.as_deref(), Some(Path::new("/")));

        let (mut other, rx2) = navigator();
        let states = states.into_iter().map(|s| (s, TabTag::default()));
        let effects = other.open_tabs(Side::Right, states.collect(), 7);
        assert!(effects.tabs[1] && effects.panels[1].location);
        settle(&mut other, &rx2);
        assert_eq!(
            other.tabs(Side::Right),
            (vec!["docs".into(), "/".into()], 1),
            "index clamped"
        );
        assert_eq!(other.panel(Side::Right).location(), Some(Path::new("/")));
        other.execute(Command::Activate(Side::Right));
        other.execute(Command::SelectTab(0));
        settle(&mut other, &rx2);
        assert_eq!(
            other.panel(Side::Right).location(),
            Some(Path::new("/docs"))
        );
    }
    #[test]
    fn a_comparison_marks_both_panels_unless_they_changed() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        assert!(nav.compared().is_err(), "still loading");
        nav.navigate(Side::Right, "/".into(), None);
        settle(&mut nav, &rx);
        assert!(nav.compared().unwrap_err().contains("same folder"));
        nav.navigate(Side::Right, "/docs".into(), None);
        settle(&mut nav, &rx);

        let sides = nav.compared().unwrap();
        let options = crate::sync::compare::Options {
            tolerance: Default::default(),
            contents: false,
        };
        let go = Default::default();
        let found =
            crate::sync::compare::compare(&sides, options, &crate::StdEnumerator, &go, &mut |_| {})
                .unwrap();
        nav.set_filter("readme");
        let (effects, hidden) = nav.mark_compared(sides.clone(), &found, false).unwrap();
        assert!(effects.panels[0].layout && effects.panels[1].layout);
        assert_eq!(hidden, 1, "docs");
        assert_eq!(nav.panel(Side::Left).target_names(), ["readme.txt"]);
        assert_eq!(nav.panel(Side::Right).marked_rows().count(), 2);

        nav.set_filter("");
        assert_eq!(nav.panel(Side::Left).marked_rows().count(), 1);
        nav.navigate(Side::Left, "/docs".into(), None);
        settle(&mut nav, &rx);
        assert!(nav.mark_compared(sides, &found, false).is_none());
    }

    #[test]
    fn enter_and_backspace_restore_the_cursor() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        nav.navigate(Side::Right, "/".into(), None);
        settle(&mut nav, &rx);
        // "/" has no parent row: docs, readme.txt
        assert_eq!(nav.panel(Side::Left).cursor(), 0);
        nav.execute(Command::Open);
        settle(&mut nav, &rx);
        assert_eq!(nav.panel(Side::Left).location(), Some(Path::new("/docs")));

        nav.execute(Command::GoParent);
        settle(&mut nav, &rx);
        assert_eq!(nav.panel(Side::Left).location(), Some(Path::new("/")));
        assert_eq!(nav.panel(Side::Left).cursor(), 0, "cursor back on docs");
    }

    #[test]
    fn tab_switches_the_panel_commands_act_on() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        nav.navigate(Side::Right, "/".into(), None);
        settle(&mut nav, &rx);
        assert!(nav.execute(Command::SwitchPanel).active_changed);
        nav.execute(Command::CursorDown);
        assert_eq!(nav.panel(Side::Right).cursor(), 1);
        assert_eq!(nav.panel(Side::Left).cursor(), 0);
    }

    #[test]
    fn opening_a_file_asks_the_shell() {
        let (mut nav, rx) = navigator();
        nav.navigate(Side::Left, "/".into(), None);
        settle(&mut nav, &rx);
        nav.execute(Command::CursorDown);
        let effects = nav.execute(Command::Open);
        assert_eq!(effects.launch, Some(PathBuf::from("/readme.txt")));
    }
}
