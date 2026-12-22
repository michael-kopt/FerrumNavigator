//! State of one file panel: location, snapshot, view order, cursor and marks.
//!
//! Rows are view positions. When the location has a parent, row 0 is the
//! `..` entry. The cursor, marks and the focus row are kept separate: marks
//! belong to entries (so they survive reordering), the cursor is a row that
//! is re-resolved by entry identity whenever the order changes.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::entry::Entry;
use crate::metrics;
use crate::sort::{Sort, SortKey};

/// Identifies one directory load. Results tagged with an older request are
/// dropped.
pub type RequestId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadState {
    Idle,
    Loading,
    Complete,
    Failed(String),
}

/// One displayed row.
#[derive(Debug, Clone, Copy)]
pub enum Row<'a> {
    Parent,
    Entry { entry: &'a Entry, marked: bool },
}

/// What the frontend must update after a model change.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ViewChange {
    /// Row count or order changed: refresh every row and re-mirror marks.
    pub layout: bool,
    /// The location (path field) changed.
    pub location: bool,
    /// Status line text changed.
    pub status: bool,
    /// The cursor moved; it was on this row before.
    pub cursor_from: Option<usize>,
    /// Rows whose mark state changed.
    pub marks: Vec<usize>,
}

impl ViewChange {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn merge(&mut self, other: ViewChange) {
        self.layout |= other.layout;
        self.location |= other.location;
        self.status |= other.status;
        if self.cursor_from.is_none() {
            self.cursor_from = other.cursor_from;
        }
        self.marks.extend(other.marks);
    }
}

/// Result of opening the cursor item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenAction {
    None,
    /// Load this directory, placing the cursor on `focus` when it arrives.
    Navigate {
        path: PathBuf,
        focus: Option<OsString>,
    },
    /// Hand this file to the shell.
    Launch(PathBuf),
}

/// Counts shown in the status line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
    pub marked_files: usize,
    pub marked_dirs: usize,
    pub marked_bytes: u64,
}

#[derive(Debug)]
struct LoadTiming {
    started: Instant,
    first_rows: Option<Duration>,
    ordering: Duration,
}

#[derive(Debug)]
pub struct Panel {
    location: Option<PathBuf>,
    entries: Vec<Entry>,
    marked: Vec<bool>,
    /// Entry indices in view order (excluding the parent row).
    order: Vec<u32>,
    cursor: usize,
    /// True until the user moves the cursor during a fresh load: arrivals
    /// then keep the cursor on the top row instead of following an entry.
    cursor_at_top: bool,
    /// Sort key of the entry to focus when it arrives.
    pending_focus: Option<String>,
    /// Sort keys of entries to mark when they arrive (refresh).
    pending_marks: HashSet<String>,
    sort: Sort,
    request: RequestId,
    state: LoadState,
    totals: Totals,
    timing: Option<LoadTiming>,
}

impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

impl Panel {
    pub fn new() -> Self {
        Self {
            location: None,
            entries: Vec::new(),
            marked: Vec::new(),
            order: Vec::new(),
            cursor: 0,
            cursor_at_top: true,
            pending_focus: None,
            pending_marks: HashSet::new(),
            sort: Sort::default(),
            request: 0,
            state: LoadState::Idle,
            totals: Totals::default(),
            timing: None,
        }
    }

    // ----- Queries -------------------------------------------------------

    pub fn location(&self) -> Option<&Path> {
        self.location.as_deref()
    }

    pub fn state(&self) -> &LoadState {
        &self.state
    }

    pub fn sort(&self) -> Sort {
        self.sort
    }

    pub fn request(&self) -> RequestId {
        self.request
    }

    pub fn totals(&self) -> Totals {
        self.totals
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    fn has_parent_row(&self) -> bool {
        self.location.as_deref().and_then(Path::parent).is_some()
    }

    fn row_offset(&self) -> usize {
        usize::from(self.has_parent_row())
    }

    pub fn row_count(&self) -> usize {
        self.row_offset() + self.order.len()
    }

    pub fn row(&self, row: usize) -> Option<Row<'_>> {
        let offset = self.row_offset();
        if row < offset {
            return Some(Row::Parent);
        }
        let index = *self.order.get(row - offset)? as usize;
        Some(Row::Entry {
            entry: &self.entries[index],
            marked: self.marked[index],
        })
    }

    fn entry_index_at(&self, row: usize) -> Option<usize> {
        let offset = self.row_offset();
        row.checked_sub(offset)
            .and_then(|r| self.order.get(r))
            .map(|&i| i as usize)
    }

    fn row_of_entry(&self, index: usize) -> Option<usize> {
        self.order
            .iter()
            .position(|&i| i as usize == index)
            .map(|r| r + self.row_offset())
    }

    /// Rows that are currently marked, in view order.
    pub fn marked_rows(&self) -> impl Iterator<Item = usize> + '_ {
        let offset = self.row_offset();
        self.order
            .iter()
            .enumerate()
            .filter(|(_, i)| self.marked[**i as usize])
            .map(move |(r, _)| r + offset)
    }

    /// Entries an operation acts on: the marked entries, or the cursor entry
    /// when nothing is marked. Never includes the parent row.
    pub fn targets(&self) -> Vec<&Entry> {
        if self.totals.marked_files + self.totals.marked_dirs > 0 {
            self.order
                .iter()
                .map(|&i| i as usize)
                .filter(|&i| self.marked[i])
                .map(|i| &self.entries[i])
                .collect()
        } else {
            self.entry_index_at(self.cursor)
                .map(|i| vec![&self.entries[i]])
                .unwrap_or_default()
        }
    }

    // ----- Loading -------------------------------------------------------

    /// Starts showing `path`. Returns the request id that results must carry.
    /// `focus` names the entry to place the cursor on once it arrives.
    pub fn begin_load(
        &mut self,
        path: PathBuf,
        focus: Option<OsString>,
        keep_marks: bool,
    ) -> (RequestId, ViewChange) {
        self.pending_marks = if keep_marks {
            self.marked_rows()
                .filter_map(|row| match self.row(row) {
                    Some(Row::Entry { entry, .. }) => Some(entry.sort_key().to_owned()),
                    _ => None,
                })
                .collect()
        } else {
            HashSet::new()
        };
        self.request += 1;
        self.location = Some(path);
        self.entries.clear();
        self.marked.clear();
        self.order.clear();
        self.cursor = 0;
        self.cursor_at_top = true;
        self.pending_focus = focus.map(|name| name.to_string_lossy().to_lowercase());
        self.state = LoadState::Loading;
        self.totals = Totals::default();
        self.timing = Some(LoadTiming {
            started: Instant::now(),
            first_rows: None,
            ordering: Duration::ZERO,
        });
        let change = ViewChange {
            layout: true,
            location: true,
            status: true,
            cursor_from: Some(0),
            marks: Vec::new(),
        };
        (self.request, change)
    }

    /// Adds a batch of entries. Returns `None` when the batch belongs to an
    /// obsolete request.
    pub fn apply_batch(&mut self, request: RequestId, batch: Vec<Entry>) -> Option<ViewChange> {
        if request != self.request || self.state != LoadState::Loading || batch.is_empty() {
            return None;
        }
        let ordering_started = Instant::now();
        let cursor_entry = if self.cursor_at_top {
            None
        } else {
            self.entry_index_at(self.cursor)
        };

        let start = self.entries.len();
        for entry in batch {
            let marked = self.pending_marks.remove(entry.sort_key());
            if entry.is_dir() {
                self.totals.dirs += 1;
            } else {
                self.totals.files += 1;
                self.totals.bytes += entry.size();
            }
            if marked {
                adjust_mark_totals(&mut self.totals, &entry, true);
            }
            self.entries.push(entry);
            self.marked.push(marked);
        }
        let end = self.entries.len();
        self.merge_new(start, end);

        // Resolve the cursor: requested focus first, then identity, then top.
        let mut focused = None;
        if let Some(wanted) = &self.pending_focus
            && let Some(index) = (start..end).find(|&i| self.entries[i].sort_key() == wanted)
        {
            focused = Some(index);
        }
        let before = self.cursor;
        if let Some(index) = focused {
            self.pending_focus = None;
            self.cursor_at_top = false;
            self.cursor = self.row_of_entry(index).unwrap_or(0);
        } else if let Some(index) = cursor_entry {
            self.cursor = self.row_of_entry(index).unwrap_or(0);
        }

        if let Some(timing) = &mut self.timing {
            timing.ordering += ordering_started.elapsed();
            timing
                .first_rows
                .get_or_insert_with(|| timing.started.elapsed());
        }
        Some(ViewChange {
            layout: true,
            status: true,
            cursor_from: (before != self.cursor).then_some(before),
            ..ViewChange::default()
        })
    }

    /// Ends a load. `error` describes why enumeration stopped early.
    pub fn finish_load(&mut self, request: RequestId, error: Option<String>) -> Option<ViewChange> {
        if request != self.request || self.state != LoadState::Loading {
            return None;
        }
        self.state = match error {
            Some(message) => LoadState::Failed(message),
            None => LoadState::Complete,
        };
        self.pending_focus = None;
        self.pending_marks.clear();
        if let (Some(timing), Some(path)) = (self.timing.take(), &self.location) {
            metrics::log(format_args!(
                "load {}: first rows {}, complete {:.1} ms, ordering {:.1} ms, {} entries",
                path.display(),
                timing
                    .first_rows
                    .map_or_else(|| "-".to_owned(), |d| format!("{:.1} ms", ms(d))),
                ms(timing.started.elapsed()),
                ms(timing.ordering),
                self.entries.len(),
            ));
        }
        Some(ViewChange {
            status: true,
            ..ViewChange::default()
        })
    }

    /// Sorts `entries[start..end]` and merges them into `order`. Linear in the
    /// panel size, so streaming batches never trigger a full re-sort.
    fn merge_new(&mut self, start: usize, end: usize) {
        let sort = self.sort;
        let entries = &self.entries;
        let mut fresh: Vec<u32> = (start as u32..end as u32).collect();
        fresh.sort_by(|&a, &b| sort.compare(&entries[a as usize], &entries[b as usize]));

        let mut merged = Vec::with_capacity(self.order.len() + fresh.len());
        let (mut i, mut j) = (0, 0);
        while i < self.order.len() && j < fresh.len() {
            let (a, b) = (self.order[i], fresh[j]);
            if sort
                .compare(&entries[a as usize], &entries[b as usize])
                .is_le()
            {
                merged.push(a);
                i += 1;
            } else {
                merged.push(b);
                j += 1;
            }
        }
        merged.extend_from_slice(&self.order[i..]);
        merged.extend_from_slice(&fresh[j..]);
        self.order = merged;
    }

    // ----- Commands ------------------------------------------------------

    fn move_cursor_to(&mut self, row: usize) -> ViewChange {
        let last = self.row_count().saturating_sub(1);
        let row = row.min(last);
        self.cursor_at_top = false;
        self.pending_focus = None;
        if row == self.cursor {
            return ViewChange::default();
        }
        let before = self.cursor;
        self.cursor = row;
        ViewChange {
            cursor_from: Some(before),
            ..ViewChange::default()
        }
    }

    pub fn cursor_up(&mut self, rows: usize) -> ViewChange {
        self.move_cursor_to(self.cursor.saturating_sub(rows))
    }

    pub fn cursor_down(&mut self, rows: usize) -> ViewChange {
        self.move_cursor_to(self.cursor.saturating_add(rows))
    }

    pub fn cursor_home(&mut self) -> ViewChange {
        self.move_cursor_to(0)
    }

    pub fn cursor_end(&mut self) -> ViewChange {
        self.move_cursor_to(usize::MAX)
    }

    pub fn set_cursor(&mut self, row: usize) -> ViewChange {
        self.move_cursor_to(row)
    }

    /// Insert: toggles the mark on the cursor entry and moves down one row.
    /// On the parent row it only moves.
    pub fn toggle_mark_and_advance(&mut self) -> ViewChange {
        let row = self.cursor;
        let mut change = ViewChange::default();
        if let Some(index) = self.entry_index_at(row) {
            let now_marked = !self.marked[index];
            self.marked[index] = now_marked;
            adjust_mark_totals(&mut self.totals, &self.entries[index], now_marked);
            change.marks.push(row);
            change.status = true;
        }
        change.merge(self.cursor_down(1));
        change
    }

    pub fn set_sort(&mut self, key: SortKey) -> ViewChange {
        let started = Instant::now();
        let cursor_entry = self.entry_index_at(self.cursor);
        self.sort = self.sort.toggled(key);
        let sort = self.sort;
        let entries = &self.entries;
        self.order
            .sort_by(|&a, &b| sort.compare(&entries[a as usize], &entries[b as usize]));
        let before = self.cursor;
        if let Some(index) = cursor_entry {
            self.cursor = self.row_of_entry(index).unwrap_or(0);
        }
        metrics::log(format_args!(
            "sort {:?}: {:.1} ms, {} entries",
            self.sort,
            ms(started.elapsed()),
            self.entries.len()
        ));
        ViewChange {
            layout: true,
            cursor_from: (before != self.cursor).then_some(before),
            ..ViewChange::default()
        }
    }

    /// What Enter does on the cursor row.
    pub fn open_cursor(&self) -> OpenAction {
        let Some(location) = &self.location else {
            return OpenAction::None;
        };
        match self.row(self.cursor) {
            Some(Row::Parent) => self.parent_action(),
            Some(Row::Entry { entry, .. }) if entry.is_dir() => OpenAction::Navigate {
                path: location.join(entry.name()),
                focus: None,
            },
            Some(Row::Entry { entry, .. }) => OpenAction::Launch(location.join(entry.name())),
            None => OpenAction::None,
        }
    }

    /// What Backspace does: go to the parent and focus the folder we left.
    pub fn parent_action(&self) -> OpenAction {
        let Some(location) = &self.location else {
            return OpenAction::None;
        };
        match (location.parent(), location.file_name()) {
            (Some(parent), name) => OpenAction::Navigate {
                path: parent.to_path_buf(),
                focus: name.map(OsString::from),
            },
            (None, _) => OpenAction::None,
        }
    }

    /// Reload the same location, keeping the cursor entry and marks.
    pub fn refresh_action(&self) -> Option<(PathBuf, Option<OsString>)> {
        let location = self.location.clone()?;
        let focus = self
            .entry_index_at(self.cursor)
            .map(|i| self.entries[i].name().to_os_string());
        Some((location, focus))
    }
}

fn adjust_mark_totals(totals: &mut Totals, entry: &Entry, marked: bool) {
    match (entry.is_dir(), marked) {
        (true, true) => totals.marked_dirs += 1,
        (true, false) => totals.marked_dirs -= 1,
        (false, true) => {
            totals.marked_files += 1;
            totals.marked_bytes += entry.size();
        }
        (false, false) => {
            totals.marked_files -= 1;
            totals.marked_bytes -= entry.size();
        }
    }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{Attributes, EntryKind};

    fn file(name: &str, size: u64) -> Entry {
        Entry::new(
            name.into(),
            EntryKind::File,
            size,
            None,
            Attributes::default(),
        )
    }

    fn dir(name: &str) -> Entry {
        Entry::new(
            name.into(),
            EntryKind::Directory,
            0,
            None,
            Attributes::default(),
        )
    }

    fn names(panel: &Panel) -> Vec<String> {
        (0..panel.row_count())
            .map(|r| match panel.row(r).unwrap() {
                Row::Parent => "..".to_owned(),
                Row::Entry { entry, .. } => entry.name().to_string_lossy().into_owned(),
            })
            .collect()
    }

    fn cursor_name(panel: &Panel) -> String {
        names(panel)[panel.cursor()].clone()
    }

    fn loaded(path: &str, entries: Vec<Entry>) -> Panel {
        let mut panel = Panel::new();
        let (request, _) = panel.begin_load(path.into(), None, false);
        if !entries.is_empty() {
            panel.apply_batch(request, entries).unwrap();
        }
        panel.finish_load(request, None).unwrap();
        panel
    }

    #[test]
    fn root_has_no_parent_row() {
        let panel = loaded("/", vec![file("a", 1)]);
        assert_eq!(names(&panel), ["a"]);
        let nested = loaded("/data", vec![file("a", 1)]);
        assert_eq!(names(&nested), ["..", "a"]);
    }

    #[test]
    fn batches_merge_in_sorted_order() {
        let mut panel = Panel::new();
        let (request, _) = panel.begin_load("/data".into(), None, false);
        panel.apply_batch(request, vec![file("d", 1), file("b", 1)]);
        panel.apply_batch(request, vec![file("c", 1), dir("z"), file("a", 1)]);
        assert_eq!(names(&panel), ["..", "z", "a", "b", "c", "d"]);
    }

    #[test]
    fn stale_batches_are_dropped() {
        let mut panel = Panel::new();
        let (old, _) = panel.begin_load("/one".into(), None, false);
        let (new, _) = panel.begin_load("/two".into(), None, false);
        assert!(panel.apply_batch(old, vec![file("late", 1)]).is_none());
        assert!(panel.finish_load(old, None).is_none());
        panel.apply_batch(new, vec![file("current", 1)]).unwrap();
        assert_eq!(names(&panel), ["..", "current"]);
        assert_eq!(panel.location(), Some(Path::new("/two")));
    }

    #[test]
    fn cursor_follows_its_entry_while_batches_arrive() {
        let mut panel = Panel::new();
        let (request, _) = panel.begin_load("/data".into(), None, false);
        panel.apply_batch(request, vec![file("m", 1), file("x", 1)]);
        panel.cursor_down(1); // on "m"
        assert_eq!(cursor_name(&panel), "m");
        panel.apply_batch(request, vec![file("a", 1), file("b", 1)]);
        assert_eq!(cursor_name(&panel), "m");
    }

    #[test]
    fn untouched_cursor_stays_on_top_row() {
        let mut panel = Panel::new();
        let (request, _) = panel.begin_load("/".into(), None, false);
        panel.apply_batch(request, vec![file("m", 1)]);
        panel.apply_batch(request, vec![file("a", 1)]);
        assert_eq!(panel.cursor(), 0);
        assert_eq!(cursor_name(&panel), "a");
    }

    #[test]
    fn returning_to_parent_focuses_the_folder_we_left() {
        let panel = loaded("/data/photos", vec![]);
        let OpenAction::Navigate { path, focus } = panel.parent_action() else {
            panic!("expected navigation");
        };
        assert_eq!(path, Path::new("/data"));

        let mut parent = Panel::new();
        let (request, _) = parent.begin_load(path, focus, false);
        parent.apply_batch(request, vec![dir("music")]);
        assert_eq!(cursor_name(&parent), "..", "waits for the focus entry");
        // Case differs from the path component: focus still matches.
        parent.apply_batch(request, vec![dir("Photos"), dir("archive")]);
        assert_eq!(cursor_name(&parent), "Photos");
    }

    #[test]
    fn marks_survive_sorting_and_count_bytes() {
        let mut panel = loaded("/", vec![file("a", 10), file("b", 300), file("c", 20)]);
        panel.toggle_mark_and_advance(); // a
        panel.toggle_mark_and_advance(); // b
        assert_eq!(cursor_name(&panel), "c");
        assert_eq!(panel.totals().marked_files, 2);
        assert_eq!(panel.totals().marked_bytes, 310);

        panel.set_sort(SortKey::Size);
        panel.set_sort(SortKey::Size); // descending
        assert_eq!(names(&panel), ["b", "c", "a"]);
        assert_eq!(cursor_name(&panel), "c");
        let marked: Vec<_> = panel.marked_rows().collect();
        assert_eq!(marked, [0, 2]);
        let targets: Vec<_> = panel
            .targets()
            .iter()
            .map(|e| e.name().to_owned())
            .collect();
        assert_eq!(targets, ["b", "a"]);
    }

    #[test]
    fn targets_fall_back_to_cursor_and_skip_parent_row() {
        let mut panel = loaded("/data", vec![file("a", 1)]);
        assert!(panel.targets().is_empty());
        panel.cursor_down(1);
        assert_eq!(panel.targets()[0].name(), "a");
        panel.toggle_mark_and_advance();
        panel.cursor_home();
        panel.toggle_mark_and_advance(); // on "..": moves only
        assert_eq!(panel.totals().marked_files, 1);
    }

    #[test]
    fn refresh_keeps_marks_and_cursor() {
        let mut panel = loaded("/", vec![file("a", 1), file("b", 2), file("c", 3)]);
        panel.toggle_mark_and_advance(); // mark a, cursor b
        let (path, focus) = panel.refresh_action().unwrap();
        let (request, _) = panel.begin_load(path, focus, true);
        panel.apply_batch(request, vec![file("c", 3), file("b", 2), file("a", 1)]);
        assert_eq!(cursor_name(&panel), "b");
        assert_eq!(panel.marked_rows().collect::<Vec<_>>(), [0]);
        assert_eq!(panel.totals().marked_bytes, 1);
    }

    #[test]
    fn cursor_moves_are_clamped() {
        let mut panel = loaded("/data", vec![file("a", 1), file("b", 1)]);
        panel.cursor_down(100);
        assert_eq!(panel.cursor(), 2);
        panel.cursor_up(100);
        assert_eq!(panel.cursor(), 0);
        assert!(panel.cursor_up(1).is_empty());
    }
}
