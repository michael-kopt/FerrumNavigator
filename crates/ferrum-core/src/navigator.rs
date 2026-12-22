//! The two-panel presenter: maps commands to panel changes and routes
//! background results to the right panel.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use crate::loader::{Enumerator, LoadEvent, Loader, Side, Waker, Watcher};
use crate::location;
use crate::mask::Mask;
use crate::panel::{OpenAction, Panel, ViewChange};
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
}

/// What the frontend must update after a command or a batch of results.
#[derive(Debug, Default)]
pub struct Effects {
    pub panels: [ViewChange; 2],
    pub active_changed: bool,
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
#[derive(Debug, Default)]
pub struct History {
    pub back: Vec<Place>,
    pub forward: Vec<Place>,
}

#[derive(Debug)]
pub struct Navigator {
    panels: [Panel; 2],
    history: [History; 2],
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
        if let Some(letter) = location::drive_letter(&path) {
            self.drive_places[side.index()].insert(letter, path.clone());
        }
        let panel = &mut self.panels[side.index()];
        let (request, change) = panel.begin_load(path.clone(), focus, keep_marks);
        self.loader.start(side, request, path);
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
