//! The two-panel presenter: maps commands to panel changes and routes
//! background results to the right panel.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::loader::{Enumerator, LoadEvent, Loader, Side, Waker, Watcher};
use crate::location;
use crate::mask::Mask;
use crate::panel::{OpenAction, Panel, TabState, ViewChange};
use crate::sort::SortKey;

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
    /// A file for the shell to open.
    pub launch: Option<PathBuf>,
}

impl Effects {
    fn panel(&mut self, side: Side) -> &mut ViewChange {
        &mut self.panels[side.index()]
    }
}

/// Places kept per panel in each direction.
const HISTORY_LIMIT: usize = 64;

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

/// A tab that is not shown: its view and its own history.
#[derive(Debug, Default)]
struct Tab {
    state: TabState,
    history: History,
}

/// A panel's tabs. The shown tab lives in the panel and the navigator's
/// history; its slot here is empty until another tab is shown.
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
        }
    }

    pub fn panel(&self, side: Side) -> &Panel {
        &self.panels[side.index()]
    }

    pub fn active(&self) -> Side {
        self.active
    }

    /// Where choosing drive `letter` takes a panel: its root when the panel
    /// is already on that drive, else the last location it showed there.
    pub fn drive_target(&self, side: Side, letter: char) -> PathBuf {
        let letter = letter.to_ascii_uppercase();
        let current = self.panel(side).location().and_then(location::drive_letter);
        if current == Some(letter) {
            return location::drive_root(letter);
        }
        self.drive_places[side.index()]
            .get(&letter)
            .cloned()
            .unwrap_or_else(|| location::drive_root(letter))
    }

    /// Tab labels of a panel (the folder name, or the drive for a root) and
    /// the index of the shown tab.
    pub fn tabs(&self, side: Side) -> (Vec<String>, usize) {
        let tabs = &self.tabs[side.index()];
        let labels = tabs
            .list
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                if i == tabs.active {
                    tab_label(self.panel(side).location())
                } else {
                    tab_label(tab.state.location.as_deref())
                }
            })
            .collect();
        (labels, tabs.active)
    }

    /// Every tab's state, the shown one taken live, for saving.
    pub fn tab_states(&self, side: Side) -> (Vec<TabState>, usize) {
        let tabs = &self.tabs[side.index()];
        let states = tabs
            .list
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                if i == tabs.active {
                    self.panel(side).snapshot()
                } else {
                    tab.state.clone()
                }
            })
            .collect();
        (states, tabs.active)
    }

    /// Replaces a panel's tabs (restoring a session) and shows `active`.
    pub fn open_tabs(&mut self, side: Side, states: Vec<TabState>, active: usize) -> Effects {
        if states.is_empty() {
            return Effects::default();
        }
        let active = active.min(states.len() - 1);
        let tabs = &mut self.tabs[side.index()];
        tabs.list = states
            .into_iter()
            .map(|state| Tab {
                state,
                history: History::default(),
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
        tabs.list[tabs.active] = Tab { state, history };
        tabs.active += 1;
        tabs.list.insert(tabs.active, Tab::default());
        let mut effects = Effects::default();
        effects.tabs[side.index()] = true;
        effects
    }

    fn close_tab(&mut self, side: Side) -> Effects {
        let tabs = &mut self.tabs[side.index()];
        if tabs.list.len() < 2 {
            return Effects::default();
        }
        tabs.list.remove(tabs.active);
        // The tab to the right takes its place, or the new last one.
        tabs.active = tabs.active.min(tabs.list.len() - 1);
        let tab = std::mem::take(&mut tabs.list[tabs.active]);
        self.history[side.index()] = tab.history;
        let mut effects = self.show_state(side, tab.state);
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
        tabs.list[tabs.active] = Tab { state, history };
        tabs.active = index;
        let tab = std::mem::take(&mut tabs.list[index]);
        self.history[side.index()] = tab.history;
        let mut effects = self.show_state(side, tab.state);
        effects.tabs[side.index()] = true;
        effects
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
        if let Some(letter) = location::drive_letter(&path) {
            self.drive_places[side.index()].insert(letter, path.clone());
        }
        self.loader.start(side, request, path);
    }

    pub fn history(&self, side: Side) -> &History {
        &self.history[side.index()]
    }

    /// Shows `path` in a panel, with the cursor on `focus` once it arrives.
    /// The place being left goes into the panel's history.
    pub fn navigate(&mut self, side: Side, path: PathBuf, focus: Option<OsString>) -> Effects {
        if let Some(current) = self.place(side)
            && current.path != path
        {
            let history = &mut self.history[side.index()];
            history.back.push(current);
            if history.back.len() > HISTORY_LIMIT {
                history.back.remove(0);
            }
            history.forward.clear();
        }
        self.load(side, path, focus, false)
    }

    fn place(&self, side: Side) -> Option<Place> {
        let panel = self.panel(side);
        Some(Place {
            path: panel.location()?.to_path_buf(),
            focus: panel.cursor_name(),
        })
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
            Some(place) => self.load(side, place.path, place.focus, false),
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

    /// Quick filter for the active panel; empty text removes it.
    pub fn set_filter(&mut self, text: &str) -> Effects {
        let side = self.active;
        let change = self.panels[side.index()].set_filter(text);
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        effects
    }

    /// Marks or unmarks the active panel's entries that match `mask`.
    pub fn mark_by_mask(&mut self, mask: &str, mark: bool) -> Effects {
        let side = self.active;
        let change = self.panels[side.index()].mark_by_mask(&Mask::parse(mask), mark);
        let mut effects = Effects::default();
        effects.panel(side).merge(change);
        effects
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
            Command::InvertMarks { include_folders } => panel.invert_marks(include_folders),
            Command::HistoryBack(steps) => return self.step_history(side, true, steps),
            Command::HistoryForward(steps) => return self.step_history(side, false, steps),
            Command::NewTab => return self.new_tab(side),
            Command::CloseTab => return self.close_tab(side),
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
                } => (side, self.panels[side.index()].finish_load(request, error)),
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
    use crate::entry::{Attributes, Entry, EntryKind};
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
        drop(rx);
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
        assert_eq!(left.filter(), Some("a"));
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
        let effects = other.open_tabs(Side::Right, states, 7);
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
