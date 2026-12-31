//! State of one file panel: location, snapshot, view order, cursor and marks.
//!
//! Rows are view positions. When the location has a parent, row 0 is the
//! `..` entry. The cursor, marks and the focus row are kept separate: marks
//! belong to entries (so they survive reordering), the cursor is a row that
//! is re-resolved by entry identity whenever the order changes.

pub mod branch;
pub mod entry;
pub mod icon_kind;
pub mod loader;
pub mod location;
pub mod mask;
pub mod navigator;
pub mod requests;
pub mod sort;

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::archive::{Inside, is_archive_name, may_be_inside};
use crate::jobs::rename;
use crate::metrics;
use crate::panel::branch::{BranchOptions, Found, Listing, Scan};
use crate::panel::entry::Entry;
use crate::panel::entry::key_of;
use crate::panel::mask::{Filter, Mask};
use crate::panel::sort::{Sort, SortKey};
use crate::picture;
use crate::remote::device;
use crate::sync::compare;

/// A tab's view of a panel, kept while another tab is shown and saved
/// between sessions. Marks are sort keys (lower-case names).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabState {
    pub location: Option<PathBuf>,
    pub focus: Option<OsString>,
    pub marks: HashSet<String>,
    pub filter: Option<Filter>,
    pub sort: Sort,
    /// Set while the panel shows a branch view or search results.
    pub branch: Option<Branch>,
}

impl TabState {
    /// The state without a branch view: the one it was opened from.
    pub fn settled(self) -> TabState {
        match self.branch {
            Some(branch) => *branch.origin,
            None => self,
        }
    }
}

/// An open branch view, or search results shown like one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub listing: Listing,
    /// The panel as it was before, to return to.
    origin: Box<TabState>,
}

/// Identifies one directory load. Results tagged with an older request are
/// dropped.
pub type RequestId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadState {
    Idle,
    Loading,
    Complete,
    /// A branch view's scan that the user stopped.
    Stopped,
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
    /// Go back from the branch view.
    LeaveBranch,
    /// Hand this file to the shell.
    Launch(PathBuf),
    /// Show this file, which is in an archive.
    View(PathBuf),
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

/// Changes to a location reported after (or while) it was listed.
#[derive(Debug, Default)]
pub struct Update {
    /// `upserts` is the complete content: anything else is gone.
    pub full: bool,
    /// New or changed entries, matched to existing ones by name.
    pub upserts: Vec<Entry>,
    /// Names that no longer exist.
    pub removes: Vec<OsString>,
    /// Puts the cursor on this entry instead of where it was.
    pub focus: Option<OsString>,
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
    /// Updates that arrived while the listing was still streaming.
    deferred: Vec<Update>,
    /// Quick filter: only matching entries are in `order`, counted in the
    /// totals and offered as targets.
    filter: Option<Filter>,
    sort: Sort,
    /// Files that can be run come right after the folders.
    programs_first: bool,
    request: RequestId,
    state: LoadState,
    totals: Totals,
    timing: Option<LoadTiming>,
    branch: Option<Branch>,
    scan: Option<Scan>,
    /// Set while the location is in an archive, or may be: until the
    /// loader has looked, the name decides.
    archive: Option<Inside>,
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
            deferred: Vec::new(),
            filter: None,
            sort: Sort::default(),
            programs_first: false,
            request: 0,
            state: LoadState::Idle,
            totals: Totals::default(),
            timing: None,
            branch: None,
            scan: None,
            archive: None,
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

    pub fn filter(&self) -> Option<&Filter> {
        self.filter.as_ref()
    }

    /// Whether the entries are in an archive and not files that programs
    /// and file operations can reach.
    pub fn in_archive(&self) -> bool {
        self.archive.is_some()
    }

    /// Whether the location is on a device that is no drive.
    pub fn on_device(&self) -> bool {
        self.location.as_deref().is_some_and(device::is_on)
    }

    /// Whether no program can open the files where they are, so that they
    /// have to be read out first.
    pub fn needs_reading(&self) -> bool {
        self.in_archive() || self.on_device()
    }

    /// About what the archive holds but the panel does not show.
    pub fn archive_note(&self) -> Option<&str> {
        self.archive.as_ref()?.note.as_deref()
    }

    /// How much of the archive's index was read, in percent, while that
    /// takes long.
    pub fn archive_reading(&self) -> Option<u8> {
        self.archive
            .as_ref()?
            .reading
            .filter(|_| self.state == LoadState::Loading)
    }

    /// What the loader found out about the location.
    pub fn set_archive(
        &mut self,
        request: RequestId,
        inside: Option<Inside>,
    ) -> Option<ViewChange> {
        (request == self.request && self.archive != inside).then(|| {
            self.archive = inside;
            ViewChange {
                status: true,
                ..ViewChange::default()
            }
        })
    }

    /// A branch view that does not have every file (yet).
    pub fn incomplete(&self) -> bool {
        self.branch.is_some()
            && (matches!(self.state, LoadState::Loading | LoadState::Stopped)
                || self.scan.as_ref().is_some_and(|s| s.unreadable > 0)
                || matches!(self.branch(), Some(Listing::Found(found)) if found.incomplete()))
    }

    pub fn branch(&self) -> Option<&Listing> {
        self.branch.as_ref().map(|b| &b.listing)
    }

    /// The listed paths that are one of `paths` (case-folded) or below one.
    /// For search results also those that are not there now.
    pub(crate) fn listed_below(&self, paths: &HashSet<String>) -> Vec<PathBuf> {
        let exact = self
            .location()
            .is_some_and(|path| device::abilities(path).like_unix);
        let affected = |path: &Path| {
            let key = match path.to_string_lossy() {
                name if exact => name.into_owned(),
                name => name.to_lowercase(),
            };
            Path::new(&key)
                .ancestors()
                .any(|a| a.to_str().is_some_and(|a| paths.contains(a)))
        };
        match self.branch() {
            Some(Listing::Found(found)) => {
                let names = found.names().iter();
                names.filter(|name| affected(name)).cloned().collect()
            }
            _ => {
                let paths = self.entries.iter().map(Entry::path);
                paths.filter(|path| affected(path)).collect()
            }
        }
    }

    /// Search results keep listing items that got new names. `new_path`
    /// gives them; all change at once, since names may have been swapped.
    pub(crate) fn follow_renames(&mut self, new_path: &dyn Fn(&Path) -> Option<PathBuf>) {
        if let Some(Branch {
            listing: Listing::Found(found),
            ..
        }) = &mut self.branch
        {
            std::sync::Arc::make_mut(found).rename(new_path);
        }
        let location = self.location.as_deref();
        if let Some(filter) = &mut self.filter {
            let renamed = |key: &String| new_path(Path::new(key));
            filter.also_show(|keys| {
                let new = keys.iter().filter_map(renamed);
                new.map(|path| key_of(location, &path)).collect()
            });
        }
    }

    /// How the branch view's scan went, once it is complete.
    pub fn scan(&self) -> Option<&Scan> {
        self.scan.as_ref()
    }

    fn visible(&self, index: usize) -> bool {
        self.filter
            .as_ref()
            .is_none_or(|filter| filter.matches(&self.entries[index]))
    }

    fn has_parent_row(&self) -> bool {
        self.branch.is_some() || self.location.as_deref().and_then(Path::parent).is_some()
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
        // A refresh keeps marks (also of entries the filter hides) and the
        // filter; a new location starts clean.
        let marks = if keep_marks {
            self.marked_keys()
        } else {
            self.filter = None;
            self.branch = None;
            HashSet::new()
        };
        self.start_load(path, focus, marks)
    }

    /// Sort keys of every marked entry, including those the filter hides.
    pub fn marked_keys(&self) -> HashSet<String> {
        self.entries
            .iter()
            .zip(&self.marked)
            .filter(|(_, marked)| **marked)
            .map(|(entry, _)| entry.key().into_owned())
            .collect()
    }

    /// What a tab keeps while another tab of the same panel is shown.
    pub fn snapshot(&self) -> TabState {
        TabState {
            location: self.location.clone(),
            focus: self.cursor_name(),
            marks: self.marked_keys(),
            filter: self.filter.clone(),
            sort: self.sort,
            branch: self.branch.clone(),
        }
    }

    /// Shows every file below the location. In a branch view already, lists
    /// again with the new options.
    pub fn show_branch(&mut self, options: BranchOptions) -> Option<(RequestId, ViewChange)> {
        let listing = Listing::Tree(options);
        let mut location = self.location.clone()?;
        let mut focus = self.cursor_name();
        let mut marks = HashSet::new();
        match &mut self.branch {
            Some(branch) if matches!(branch.listing, Listing::Tree(_)) => {
                branch.listing = listing;
                marks = self.marked_keys();
            }
            // Of the folder the results were opened from.
            Some(branch) => {
                branch.listing = listing;
                location = branch.origin.location.clone()?;
                focus = branch.origin.focus.clone();
                self.filter = None;
            }
            None => {
                let origin = Box::new(self.snapshot());
                self.branch = Some(Branch { listing, origin });
                self.filter = None;
            }
        }
        Some(self.start_load(location, focus, marks))
    }

    /// Shows search results until [`Panel::leave_branch`].
    pub fn show_found(&mut self, found: Found) -> (RequestId, ViewChange) {
        let root = found.root().to_path_buf();
        let mut origin = Box::new(self.snapshot().settled());
        origin.location.get_or_insert_with(|| root.clone());
        self.branch = Some(Branch {
            listing: Listing::Found(std::sync::Arc::new(found)),
            origin,
        });
        self.filter = None;
        self.start_load(root, None, HashSet::new())
    }

    /// Returns to the folder as it was, with its cursor, marks and filter.
    pub fn leave_branch(&mut self) -> Option<(RequestId, ViewChange)> {
        let branch = self.branch.take()?;
        self.restore(*branch.origin)
    }

    /// The folder shown and the entry to come back to in it. For a branch
    /// view or search results, of the folder they were opened from.
    pub fn place(&self) -> Option<(PathBuf, Option<OsString>)> {
        match &self.branch {
            Some(branch) => Some((branch.origin.location.clone()?, branch.origin.focus.clone())),
            None => Some((self.location.clone()?, self.cursor_name())),
        }
    }

    /// Ends a branch view's scan where it is. `None` when none is running.
    pub fn stop_scan(&mut self) -> Option<ViewChange> {
        if self.branch.is_none() || self.state != LoadState::Loading {
            return None;
        }
        Some(self.end_load(LoadState::Stopped))
    }

    /// Shows a tab again: its sort and filter at once, its location re-listed
    /// with the cursor and marks placed as entries arrive. `None` for a tab
    /// that never had a location.
    pub fn restore(&mut self, state: TabState) -> Option<(RequestId, ViewChange)> {
        let location = state.location?;
        self.sort = state.sort;
        self.filter = state.filter;
        self.branch = state.branch;
        Some(self.start_load(location, state.focus, state.marks))
    }

    fn start_load(
        &mut self,
        path: PathBuf,
        focus: Option<OsString>,
        marks: HashSet<String>,
    ) -> (RequestId, ViewChange) {
        self.pending_marks = marks;
        self.request += 1;
        // Listing the same place again changes nothing about it.
        if self.location.as_ref() != Some(&path) {
            self.archive = may_be_inside(&path).then(Inside::default);
        }
        self.pending_focus = focus.map(|name| key_of(Some(&path), Path::new(&name)));
        self.location = Some(path);
        self.entries.clear();
        self.marked.clear();
        self.order.clear();
        self.cursor = 0;
        self.cursor_at_top = true;
        self.deferred.clear();
        self.scan = None;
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

    /// Whether a listing has begun and what it shall show first is not there
    /// yet: the entry to come back to, or anything at all.
    pub fn is_opening(&self) -> bool {
        self.state == LoadState::Loading
            && (self.pending_focus.is_some() || self.entries.is_empty())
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
            let marked = !self.pending_marks.is_empty() && self.pending_marks.remove(&*entry.key());
            if self.filter.as_ref().is_none_or(|f| f.matches(&entry)) {
                add_totals(&mut self.totals, &entry, marked);
            }
            self.entries.push(entry);
            self.marked.push(marked);
        }
        let end = self.entries.len();
        self.merge_new(start, end);

        // Resolve the cursor: requested focus first, then identity, then top.
        let mut focused = None;
        if let Some(wanted) = &self.pending_focus
            && let Some(index) = (start..end).find(|&i| self.entries[i].key() == *wanted)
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
    pub fn finish_load(
        &mut self,
        request: RequestId,
        error: Option<String>,
        scan: Option<Scan>,
    ) -> Option<ViewChange> {
        if request != self.request || self.state != LoadState::Loading {
            return None;
        }
        self.scan = scan;
        Some(self.end_load(match error {
            Some(message) => LoadState::Failed(message),
            None => LoadState::Complete,
        }))
    }

    fn end_load(&mut self, state: LoadState) -> ViewChange {
        self.state = state;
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
        let mut change = ViewChange {
            status: true,
            ..ViewChange::default()
        };
        for update in std::mem::take(&mut self.deferred) {
            change.merge(self.reconcile(update));
        }
        change
    }

    /// Applies changes reported for the current location. Updates that
    /// arrive while the listing is still streaming wait until it completes.
    pub fn apply_update(&mut self, request: RequestId, update: Update) -> Option<ViewChange> {
        if request != self.request {
            return None;
        }
        match self.state {
            LoadState::Loading => {
                self.deferred.push(update);
                None
            }
            LoadState::Complete | LoadState::Stopped | LoadState::Failed(_) => {
                if update.full {
                    // A complete re-listing succeeded: the location is readable again.
                    self.state = LoadState::Complete;
                }
                Some(self.reconcile(update))
            }
            LoadState::Idle => None,
        }
    }

    /// The location disappeared or became unreadable while shown.
    pub fn mark_lost(&mut self, request: RequestId, error: String) -> Option<ViewChange> {
        if request != self.request || self.state == LoadState::Loading {
            return None;
        }
        let mut change = self.reconcile(Update {
            full: true,
            ..Update::default()
        });
        self.state = LoadState::Failed(error);
        change.status = true;
        Some(change)
    }

    /// Merges an update into the snapshot by name. Marks stay with their
    /// entries; the cursor stays on its entry, or on the same row when its
    /// entry was removed.
    fn reconcile(&mut self, update: Update) -> ViewChange {
        let started = Instant::now();
        let before = self.cursor;
        let cursor_key = match self.row(self.cursor) {
            Some(Row::Entry { entry, .. }) => Some(entry.key().into_owned()),
            _ => None,
        };
        let cursor_key = match &update.focus {
            Some(focus) => Some(key_of(self.location(), Path::new(focus))),
            None => cursor_key,
        };

        let mut index_of: std::collections::HashMap<String, usize> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.key().into_owned(), i))
            .collect();
        let mut keep = vec![!update.full; self.entries.len()];
        for name in &update.removes {
            if let Some(&i) = index_of.get(&key_of(self.location(), Path::new(name))) {
                keep[i] = false;
            }
        }
        let (mut added, mut changed) = (0usize, 0usize);
        for entry in update.upserts {
            match index_of.get(&*entry.key()) {
                Some(&i) => {
                    // Present again (full update) or modified: keep its mark.
                    keep[i] = true;
                    let old = std::mem::replace(&mut self.entries[i], entry);
                    if old.is_dir() && old.has_size() && self.entries[i].is_dir() {
                        self.entries[i].set_folder_size(old.size());
                    }
                    if old.is_counting() && self.entries[i].is_dir() {
                        self.entries[i].set_counting();
                    }
                    changed += 1;
                }
                None => {
                    index_of.insert(entry.key().into_owned(), self.entries.len());
                    self.entries.push(entry);
                    self.marked.push(false);
                    keep.push(true);
                    added += 1;
                }
            }
        }
        let removed = keep.iter().filter(|&&k| !k).count();

        let mut entries = Vec::with_capacity(self.entries.len() - removed);
        let mut marked = Vec::with_capacity(entries.capacity());
        for ((entry, mark), keep) in std::mem::take(&mut self.entries)
            .into_iter()
            .zip(std::mem::take(&mut self.marked))
            .zip(keep)
        {
            if keep {
                entries.push(entry);
                marked.push(mark);
            }
        }
        self.entries = entries;
        self.marked = marked;

        self.rebuild_order();

        let last = self.row_count().saturating_sub(1);
        self.cursor = cursor_key
            .and_then(|key| self.entries.iter().position(|e| e.key() == *key))
            .and_then(|index| self.row_of_entry(index))
            .unwrap_or(before.min(last));

        metrics::log(format_args!(
            "update {}: +{added} ~{changed} -{removed}{} in {:.1} ms, {} entries",
            self.location
                .as_deref()
                .map(Path::display)
                .map(|d| d.to_string())
                .unwrap_or_default(),
            if update.full { " (full)" } else { "" },
            ms(started.elapsed()),
            self.entries.len()
        ));
        ViewChange {
            layout: true,
            status: true,
            cursor_from: (before != self.cursor).then_some(before),
            ..ViewChange::default()
        }
    }

    /// Rebuilds the view order from every visible entry and recounts.
    fn rebuild_order(&mut self) {
        let (sort, programs) = (self.sort, self.programs_first);
        let mut order: Vec<u32> = (0..self.entries.len())
            .filter(|&i| self.visible(i))
            .map(|i| i as u32)
            .collect();
        let entries = &self.entries;
        order.sort_by(|&a, &b| sort.compare_in(programs, entries, a, b));
        self.order = order;
        self.recount();
    }

    /// Totals of the visible entries.
    fn recount(&mut self) {
        let mut totals = Totals::default();
        for &i in &self.order {
            let i = i as usize;
            add_totals(&mut totals, &self.entries[i], self.marked[i]);
        }
        self.totals = totals;
    }

    /// Sorts `entries[start..end]` and merges them into `order`. Linear in the
    /// panel size, so streaming batches never trigger a full re-sort.
    fn merge_new(&mut self, start: usize, end: usize) {
        let (sort, programs) = (self.sort, self.programs_first);
        let entries = &self.entries;
        let mut fresh: Vec<u32> = (start..end)
            .filter(|&i| self.visible(i))
            .map(|i| i as u32)
            .collect();
        fresh.sort_by(|&a, &b| sort.compare_in(programs, entries, a, b));

        let mut merged = Vec::with_capacity(self.order.len() + fresh.len());
        let (mut i, mut j) = (0, 0);
        while i < self.order.len() && j < fresh.len() {
            let (a, b) = (self.order[i], fresh[j]);
            if sort.compare_in(programs, entries, a, b).is_le() {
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
        let mut change = self.toggle_mark(self.cursor);
        change.merge(self.cursor_down(1));
        change
    }

    /// Shows files that can be run right after the folders, or not.
    pub fn set_programs_first(&mut self, on: bool) -> ViewChange {
        if self.programs_first == on {
            return ViewChange::default();
        }
        self.programs_first = on;
        self.resort()
    }

    /// Toggles the mark of the entry in `row`; the cursor stays.
    pub fn toggle_mark(&mut self, row: usize) -> ViewChange {
        let mut change = ViewChange::default();
        if let Some(index) = self.entry_index_at(row) {
            let now_marked = !self.marked[index];
            self.marked[index] = now_marked;
            adjust_mark_totals(&mut self.totals, &self.entries[index], now_marked);
            change.marks.push(row);
            change.status = true;
        }
        change
    }

    pub fn set_sort(&mut self, key: SortKey) -> ViewChange {
        self.sort = self.sort.toggled(key);
        self.resort()
    }

    /// The same order the other way round.
    pub fn reverse_sort(&mut self) -> ViewChange {
        self.sort.descending = !self.sort.descending;
        self.resort()
    }

    fn resort(&mut self) -> ViewChange {
        let started = Instant::now();
        let cursor_entry = self.entry_index_at(self.cursor);
        let (sort, programs) = (self.sort, self.programs_first);
        let entries = &self.entries;
        self.order
            .sort_by(|&a, &b| sort.compare_in(programs, entries, a, b));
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

    /// Shows only entries matching `text` (see `mask::Filter`); empty text
    /// shows everything. The cursor stays on its entry while it is visible,
    /// otherwise it moves to the first entry.
    pub fn set_filter(&mut self, text: &str) -> ViewChange {
        self.show_only(Filter::new(text))
    }

    /// As [`Panel::set_filter`], with any filter.
    pub fn show_only(&mut self, filter: Option<Filter>) -> ViewChange {
        if filter == self.filter {
            return ViewChange::default();
        }
        let cursor_entry = self.entry_index_at(self.cursor);
        self.filter = filter;
        self.rebuild_order();
        let before = self.cursor;
        self.cursor = cursor_entry
            .and_then(|index| self.row_of_entry(index))
            .unwrap_or_else(|| {
                // First entry, or the parent row when nothing matches.
                self.row_offset().min(self.row_count().saturating_sub(1))
            });
        ViewChange {
            layout: true,
            status: true,
            cursor_from: (before != self.cursor).then_some(before),
            ..ViewChange::default()
        }
    }

    /// Marks (or unmarks) every visible entry the mask selects.
    pub fn mark_by_mask(&mut self, mask: &Mask, mark: bool) -> ViewChange {
        self.mark_where(|entry, marked| {
            if marked != mark && mask.matches(entry) {
                mark
            } else {
                marked
            }
        })
    }

    /// Marks the files with the extension of the one under the cursor. `None`
    /// when there is no file.
    pub fn mark_same_extension(&mut self) -> Option<ViewChange> {
        let index = self.entry_index_at(self.cursor)?;
        if self.entries[index].is_dir() {
            return None;
        }
        let extension = self.entries[index].sort_ext().to_owned();
        Some(self.mark_where(|entry, marked| {
            marked || (!entry.is_dir() && entry.sort_ext() == extension)
        }))
    }

    pub fn unmark_all(&mut self) -> ViewChange {
        self.mark_where(|_, _| false)
    }

    /// Marks exactly the visible entries with these keys, see
    /// [`Panel::marked_keys`].
    pub fn mark_keys(&mut self, keys: &HashSet<String>) -> ViewChange {
        self.mark_where(|entry, _| keys.contains(&*entry.key()))
    }

    /// Sets the mark of every visible entry to what `wanted` makes of it.
    fn mark_where(&mut self, wanted: impl Fn(&Entry, bool) -> bool) -> ViewChange {
        let mut changed = false;
        for &i in &self.order {
            let i = i as usize;
            let mark = wanted(&self.entries[i], self.marked[i]);
            if self.marked[i] != mark {
                self.marked[i] = mark;
                adjust_mark_totals(&mut self.totals, &self.entries[i], mark);
                changed = true;
            }
        }
        self.bulk_mark_change(changed)
    }

    /// Has a fixed list of items show this one, too.
    pub(crate) fn also_show(&mut self, name: &std::ffi::OsStr) {
        let key = key_of(self.location.as_deref(), Path::new(name));
        if let Some(filter) = &mut self.filter {
            filter.also_show(|_| vec![key.clone()]);
        }
    }

    /// Every entry, also those the filter hides.
    pub(crate) fn compare_items(&self) -> Vec<compare::Item> {
        self.entries.iter().map(compare::Item::from).collect()
    }

    /// Marks exactly the visible entries with these paths. Returns also how
    /// many of them the filter hides, which are not marked.
    pub(crate) fn mark_only(&mut self, paths: &HashSet<PathBuf>) -> (ViewChange, usize) {
        let mut hidden = 0;
        let mut changed = false;
        for i in 0..self.entries.len() {
            let mut mark = !paths.is_empty() && paths.contains(&self.entries[i].path());
            if mark && !self.visible(i) {
                hidden += 1;
                mark = false;
            }
            changed |= self.marked[i] != mark;
            self.marked[i] = mark;
        }
        self.recount();
        (self.bulk_mark_change(changed), hidden)
    }

    /// Takes the marks off the named entries and those listed below them.
    pub fn unmark(&mut self, names: &[OsString]) -> ViewChange {
        let names: HashSet<&Path> = names.iter().map(Path::new).collect();
        let mut changed = false;
        for (i, entry) in self.entries.iter().enumerate() {
            if self.marked[i] && entry.path().ancestors().any(|p| names.contains(p)) {
                self.marked[i] = false;
                adjust_mark_totals(&mut self.totals, entry, false);
                changed = true;
            }
        }
        self.bulk_mark_change(changed)
    }

    /// Inverts the marks of visible files, and of folders too when
    /// `include_folders` is set (unmarking folders otherwise left marked).
    pub fn invert_marks(&mut self, include_folders: bool) -> ViewChange {
        self.mark_where(|entry, marked| !marked && (include_folders || !entry.is_dir()))
    }

    /// Marks everything shown, folders too.
    pub fn mark_all(&mut self) -> ViewChange {
        self.mark_where(|_, _| true)
    }

    /// The folder under the cursor, if its size should be added up now that
    /// it gets a mark: what to give [`Panel::set_folder_size`], and its path.
    pub fn folder_to_size(&self) -> Option<(String, PathBuf)> {
        match self.row(self.cursor)? {
            Row::Entry {
                entry,
                marked: false,
            } if entry.is_dir() && !entry.attributes().reparse_point => Some((
                entry.key().into_owned(),
                self.location()?.join(entry.path()),
            )),
            _ => None,
        }
    }

    /// The size of a folder is being added up.
    pub fn count_folder(&mut self, key: &str) -> ViewChange {
        let found = self.entries.iter().position(|e| e.key() == key);
        if let Some(index) = found {
            self.entries[index].set_counting();
        }
        self.bulk_mark_change(found.is_some())
    }

    /// The size of what is in a folder of the listing `request`.
    pub fn set_folder_size(&mut self, request: RequestId, key: &str, size: u64) -> ViewChange {
        let found = self.entries.iter().position(|e| e.key() == key);
        let Some(index) = found.filter(|_| request == self.request) else {
            return ViewChange::default();
        };
        self.entries[index].set_folder_size(size);
        self.recount();
        self.bulk_mark_change(true)
    }

    fn bulk_mark_change(&self, changed: bool) -> ViewChange {
        // Many rows may have changed: re-mirror every mark at once.
        ViewChange {
            layout: changed,
            status: changed,
            ..ViewChange::default()
        }
    }

    /// Type-ahead: moves the cursor to the first entry whose name starts
    /// with `prefix`, searching from the cursor row (or the row after it
    /// when `next`) and wrapping around. Leaves the cursor alone when no
    /// name matches.
    pub fn jump_to_prefix(&mut self, prefix: &str, next: bool) -> ViewChange {
        let prefix = prefix.to_lowercase();
        let rows = self.row_count();
        if prefix.is_empty() || rows == 0 {
            return ViewChange::default();
        }
        let start = self.cursor + usize::from(next);
        let found = (0..rows).map(|step| (start + step) % rows).find(|&row| {
            self.entry_index_at(row)
                .is_some_and(|i| self.entries[i].sort_key().starts_with(&prefix))
        });
        match found {
            Some(row) => self.move_cursor_to(row),
            None => ViewChange::default(),
        }
    }

    /// The cursor entry's name (its path in a branch view), used to come back to it later.
    pub fn cursor_name(&self) -> Option<OsString> {
        self.entry_index_at(self.cursor)
            .map(|i| self.entries[i].path().into_os_string())
    }

    /// Names of the action targets (see [`Panel::targets`]), or their paths
    /// below the location in a branch view. Search results may list a
    /// folder and items inside it; those go along with the folder and are
    /// left out here, so that nothing is acted on twice.
    pub fn target_names(&self) -> Vec<OsString> {
        let entries = self.target_entries().into_iter();
        entries.map(|e| e.path().into_os_string()).collect()
    }

    /// How many files and folders those are, and the size of the files.
    pub fn target_count(&self) -> (u64, u64, u64) {
        let mut count = (0, 0, 0);
        for entry in self.target_entries() {
            if entry.is_dir() {
                count.1 += 1;
            } else {
                count.0 += 1;
                count.2 += entry.size();
            }
        }
        count
    }

    /// The marked folders, as full paths; not the one under the cursor.
    pub fn marked_folders(&self) -> Vec<PathBuf> {
        let Some(location) = self.location().filter(|_| self.totals().marked_dirs > 0) else {
            return Vec::new();
        };
        let entries = self.target_entries().into_iter().filter(|e| e.is_dir());
        entries.map(|e| location.join(e.path())).collect()
    }

    /// The entries behind [`Panel::target_names`].
    pub fn target_entries(&self) -> Vec<&Entry> {
        let mut targets = self.targets();
        let folders: HashSet<PathBuf> = match self.branch {
            Some(_) => targets
                .iter()
                .filter(|e| e.is_dir())
                .map(|e| e.path())
                .collect(),
            None => HashSet::new(),
        };
        if !folders.is_empty() {
            targets.retain(|e| !e.path().ancestors().skip(1).any(|p| folders.contains(p)));
        }
        targets
    }

    /// The action targets for multi-rename, in the order shown.
    pub fn rename_items(&self) -> Vec<rename::Item> {
        let Some(location) = &self.location else {
            return Vec::new();
        };
        let entries = self.target_entries().into_iter();
        entries
            .map(|e| rename::Item {
                path: location.join(e.path()),
                is_folder: e.is_dir(),
                size: e.size(),
                modified: e.modified(),
            })
            .collect()
    }

    /// The names of the marked items right in the folder, as
    /// [`Entry::sort_key`] has them.
    pub fn marked_in_folder(&self) -> impl Iterator<Item = String> {
        let rows = (0..self.row_count()).filter_map(|row| self.row(row));
        rows.filter_map(|row| match row {
            Row::Entry { entry, marked } if marked && entry.path() == Path::new(entry.name()) => {
                Some(entry.sort_key().to_owned())
            }
            _ => None,
        })
    }

    /// What dragging `row` carries: the targets when the row is marked,
    /// otherwise that row alone. Nothing for the parent row.
    pub fn drag_names(&self, row: usize) -> Vec<OsString> {
        match self.row(row) {
            Some(Row::Entry { marked: true, .. }) => self.target_names(),
            Some(Row::Entry { entry, .. }) => vec![entry.path().into_os_string()],
            _ => Vec::new(),
        }
    }

    /// The file under the cursor, if it is a file (not a folder or `..`).
    pub fn cursor_file(&self) -> Option<PathBuf> {
        let location = self.location.as_ref()?;
        match self.row(self.cursor) {
            Some(Row::Entry { entry, .. }) if !entry.is_dir() => Some(location.join(entry.path())),
            _ => None,
        }
    }

    /// The pictures in it, in their order, by their names.
    pub fn pictures(&self) -> Vec<PathBuf> {
        let Some(location) = &self.location else {
            return Vec::new();
        };
        let entries = self.order.iter().map(|&at| &self.entries[at as usize]);
        entries
            .filter(|entry| !entry.is_dir() && picture::is_named(Path::new(entry.name())))
            .map(|entry| location.join(entry.path()))
            .collect()
    }

    /// What Enter does on the cursor row.
    pub fn open_cursor(&self) -> OpenAction {
        let Some(location) = &self.location else {
            return OpenAction::None;
        };
        match self.row(self.cursor) {
            Some(Row::Parent) => self.parent_action(),
            Some(Row::Entry { entry, .. }) if entry.is_dir() => OpenAction::Navigate {
                path: location.join(entry.path()),
                focus: None,
            },
            Some(Row::Entry { entry, .. }) => {
                let path = location.join(entry.path());
                if self.in_archive() {
                    OpenAction::View(path)
                } else if is_archive_name(entry.name()) && !self.on_device() {
                    OpenAction::Navigate { path, focus: None }
                } else {
                    OpenAction::Launch(path)
                }
            }
            None => OpenAction::None,
        }
    }

    /// What Backspace does: go to the parent and focus the folder we left.
    /// A branch view goes back to its folder first.
    pub fn parent_action(&self) -> OpenAction {
        if self.branch.is_some() {
            return OpenAction::LeaveBranch;
        }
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
        Some((location, self.cursor_name()))
    }
}

fn add_totals(totals: &mut Totals, entry: &Entry, marked: bool) {
    if entry.is_dir() {
        totals.dirs += 1;
    } else {
        totals.files += 1;
    }
    // Of folders only those whose contents were added up.
    totals.bytes = totals.bytes.saturating_add(entry.size());
    if marked {
        adjust_mark_totals(totals, entry, true);
    }
}

fn adjust_mark_totals(totals: &mut Totals, entry: &Entry, marked: bool) {
    match (entry.is_dir(), marked) {
        // Without a size they count as empty.
        (true, true) => {
            totals.marked_dirs += 1;
            totals.marked_bytes = totals.marked_bytes.saturating_add(entry.size());
        }
        (true, false) => {
            totals.marked_dirs -= 1;
            totals.marked_bytes -= entry.size();
        }
        (false, true) => {
            totals.marked_files += 1;
            totals.marked_bytes = totals.marked_bytes.saturating_add(entry.size());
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
    use crate::panel::entry::{Attributes, EntryKind};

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
        panel.finish_load(request, None, None).unwrap();
        panel
    }

    fn sample() -> Panel {
        loaded(
            "/p",
            vec![
                dir("src"),
                dir("docs"),
                file("main.rs", 10),
                file("lib.rs", 20),
                file("Cargo.toml", 30),
                file("readme.md", 40),
            ],
        )
    }

    #[test]
    fn filter_hides_rows_and_totals_but_keeps_hidden_marks() {
        let mut panel = sample();
        // .., docs, src, Cargo.toml, lib.rs, main.rs, readme.md
        panel.set_cursor(4); // lib.rs
        panel.toggle_mark_and_advance(); // marks lib.rs
        panel.set_cursor(6); // readme.md
        panel.toggle_mark_and_advance();

        let change = panel.set_filter(".rs");
        assert!(change.layout && change.status);
        assert_eq!(names(&panel), ["..", "lib.rs", "main.rs"]);
        assert_eq!(panel.filter().map(Filter::text), Some(".rs"));
        let totals = panel.totals();
        assert_eq!((totals.files, totals.dirs, totals.bytes), (2, 0, 30));
        assert_eq!((totals.marked_files, totals.marked_bytes), (1, 20));
        assert_eq!(panel.targets().len(), 1, "hidden marks are not targets");
        assert_eq!(
            cursor_name(&panel),
            "lib.rs",
            "cursor moved to the first entry"
        );

        panel.set_filter("");
        assert_eq!(panel.row_count(), 7);
        assert_eq!(panel.totals().marked_files, 2, "hidden mark is back");
    }

    #[test]
    fn filter_with_wildcards_is_a_mask_and_keeps_the_cursor_entry() {
        let mut panel = sample();
        panel.set_cursor(5); // main.rs
        panel.set_filter("m*");
        assert_eq!(names(&panel), ["..", "main.rs"]);
        assert_eq!(cursor_name(&panel), "main.rs");
        panel.set_filter("nothing-matches");
        assert_eq!(names(&panel), [".."]);
        assert_eq!(panel.cursor(), 0);
    }

    #[test]
    fn filter_survives_refresh_and_updates_but_not_navigation() {
        let mut panel = sample();
        panel.set_filter("*.md");
        let (path, focus) = panel.refresh_action().unwrap();
        let (request, _) = panel.begin_load(path, focus, true);
        panel
            .apply_batch(request, vec![file("readme.md", 1), file("main.rs", 1)])
            .unwrap();
        panel.finish_load(request, None, None).unwrap();
        assert_eq!(names(&panel), ["..", "readme.md"]);
        assert_eq!(panel.totals().files, 1);

        panel.apply_update(request, update(vec![file("notes.md", 5)], &[]));
        assert_eq!(names(&panel), ["..", "notes.md", "readme.md"]);

        panel.begin_load("/elsewhere".into(), None, false);
        assert_eq!(panel.filter(), None);
    }

    #[test]
    fn masks_mark_and_unmark_files_only_unless_asked() {
        let mut panel = sample();
        let change = panel.mark_by_mask(&Mask::parse("*.rs"), true);
        assert!(change.layout && change.status);
        assert_eq!(panel.totals().marked_files, 2);

        panel.mark_by_mask(&Mask::parse("*.*"), true);
        let totals = panel.totals();
        assert_eq!((totals.marked_files, totals.marked_dirs), (4, 0));

        panel.mark_by_mask(&Mask::parse("*\\"), true);
        assert_eq!(panel.totals().marked_dirs, 2);

        panel.mark_by_mask(&Mask::parse("main.*"), false);
        assert_eq!(panel.totals().marked_files, 3);
        assert!(panel.mark_by_mask(&Mask::parse("nothing"), true).is_empty());
    }

    #[test]
    fn invert_marks_files_and_optionally_folders() {
        let mut panel = sample();
        panel.mark_by_mask(&Mask::parse("*.rs;*\\"), true);
        panel.invert_marks(false);
        let totals = panel.totals();
        assert_eq!((totals.marked_files, totals.marked_dirs), (2, 0));
        assert_eq!(totals.marked_bytes, 70, "Cargo.toml and readme.md");
        panel.invert_marks(true);
        let totals = panel.totals();
        assert_eq!((totals.marked_files, totals.marked_dirs), (2, 2));
    }

    #[test]
    fn everything_can_be_marked_and_folders_get_a_size() {
        let mut panel = sample();
        panel.set_cursor(1);
        let (key, path) = panel.folder_to_size().unwrap();
        assert_eq!(
            (key.as_str(), path.file_name().unwrap()),
            ("docs", "docs".as_ref())
        );
        panel.toggle_mark_and_advance();
        assert_eq!(panel.totals().marked_bytes, 0);
        assert!(
            panel
                .set_folder_size(panel.request() + 1, "docs", 5)
                .is_empty()
        );
        let counting = |panel: &Panel| panel.entries.iter().any(Entry::is_counting);
        assert!(!panel.count_folder("docs").is_empty() && counting(&panel));
        panel.set_folder_size(panel.request(), "docs", 5000);
        assert!(!counting(&panel));
        assert_eq!(panel.totals().marked_bytes, 5000);
        panel.set_cursor(1);
        assert!(panel.folder_to_size().is_none(), "it loses its mark");
        panel.toggle_mark(1);
        assert_eq!(panel.totals().marked_bytes, 0);
        panel.mark_all();
        let totals = panel.totals();
        assert_eq!((totals.marked_files, totals.marked_dirs), (totals.files, 2));
        assert_eq!(totals.marked_bytes, totals.bytes);
        assert!(panel.mark_all().is_empty());
    }

    #[test]
    fn type_ahead_jumps_by_prefix_and_cycles() {
        let mut panel = sample();
        // .., docs, src, Cargo.toml, lib.rs, main.rs, readme.md
        panel.jump_to_prefix("M", false);
        assert_eq!(cursor_name(&panel), "main.rs");
        panel.jump_to_prefix("ma", false);
        assert_eq!(cursor_name(&panel), "main.rs", "still matches: stays");
        panel.jump_to_prefix("s", false);
        assert_eq!(cursor_name(&panel), "src", "wraps around");
        panel.jump_to_prefix("r", true);
        assert_eq!(cursor_name(&panel), "readme.md");
        panel.jump_to_prefix("r", true);
        assert_eq!(cursor_name(&panel), "readme.md", "only match: stays");
        assert!(panel.jump_to_prefix("zzz", false).is_empty());
        assert_eq!(cursor_name(&panel), "readme.md");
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
        assert!(panel.finish_load(old, None, None).is_none());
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
    fn marks_by_extension_and_from_a_list() {
        let entries = vec![
            dir("d.txt"),
            file("A.txt", 1),
            file("b.TXT", 2),
            file("c", 3),
        ];
        let mut panel = loaded("/data", entries);
        panel.cursor_down(1); // the folder
        assert!(panel.mark_same_extension().is_none());
        panel.cursor_down(1);
        assert!(panel.mark_same_extension().is_some());
        assert_eq!(
            panel.marked_keys(),
            HashSet::from(["a.txt".into(), "b.txt".into()])
        );
        let saved = panel.marked_keys();
        assert!(panel.unmark_all().layout && !panel.unmark_all().layout);
        panel.mark_all();
        panel.mark_keys(&saved);
        assert_eq!(
            (panel.totals().marked_files, panel.totals().marked_dirs),
            (2, 0)
        );
        panel.show_only(Some(Filter::only(saved)));
        assert_eq!(names(&panel), ["..", "A.txt", "b.TXT"]);
        assert_eq!(panel.totals().marked_files, 2);
    }

    #[test]
    fn unsorted_keeps_the_order_read_and_reverses() {
        let entries = vec![file("b", 1), dir("z"), file("a", 2), dir("y")];
        let mut panel = loaded("/data", entries);
        panel.set_sort(SortKey::Unsorted);
        assert_eq!(names(&panel), ["..", "z", "y", "b", "a"]);
        panel.reverse_sort();
        assert_eq!(names(&panel), ["..", "y", "z", "a", "b"]);
        panel.set_sort(SortKey::Name);
        panel.reverse_sort();
        assert_eq!(names(&panel), ["..", "z", "y", "b", "a"]);
    }

    #[test]
    fn dragging_a_marked_row_carries_all_marks_otherwise_just_the_row() {
        let mut panel = loaded("/data", vec![file("a", 1), file("b", 2), file("c", 3)]);
        assert!(panel.drag_names(0).is_empty()); // ".."
        panel.cursor_down(1);
        panel.toggle_mark_and_advance(); // a
        panel.toggle_mark_and_advance(); // b
        assert_eq!(panel.drag_names(1), ["a", "b"]);
        assert_eq!(panel.drag_names(3), ["c"]);
        assert_eq!(panel.target_names(), ["a", "b"]);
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

    fn update(upserts: Vec<Entry>, removes: &[&str]) -> Update {
        Update {
            full: false,
            upserts,
            removes: removes.iter().map(OsString::from).collect(),
            ..Update::default()
        }
    }

    #[test]
    fn files_with_one_name_stay_apart_while_sorting_during_a_scan() {
        use crate::panel::entry::Folder;
        let within = |folder: &str, name: &str, size| {
            file(name, size).in_folder(std::sync::Arc::new(Folder::new(folder.into())))
        };
        let mut panel = loaded("/", vec![file("x", 1)]);
        let (request, _) = panel.show_branch(BranchOptions::default()).unwrap();
        panel.apply_batch(
            request,
            vec![within("B", "same", 5), within("a", "same", 9)],
        );
        panel.cursor_down(1);
        panel.toggle_mark_and_advance(); // a/same: folders decide a tie
        let first = panel.target_names();
        assert_eq!(first, [Path::new("a").join("same").into_os_string()]);
        panel.set_sort(SortKey::Size);
        panel.apply_batch(request, vec![within("c", "same", 1), file("x", 1)]);
        assert_eq!(panel.target_names(), first, "arrivals do not join");
        panel.set_sort(SortKey::Folder);
        assert_eq!(names(&panel), ["..", "x", "same", "same", "same"]);
        panel.finish_load(request, None, Some(Scan::default()));
        // A refresh finds the marked one of the three again.
        let (path, focus) = panel.refresh_action().unwrap();
        let (request, _) = panel.begin_load(path, focus, true);
        panel.apply_batch(
            request,
            vec![within("B", "same", 5), within("a", "same", 9)],
        );
        assert_eq!(panel.target_names(), first);
        panel.apply_update(request, Update::default());
        panel.finish_load(request, None, None);
        let gone = update(vec![], &[&first[0].to_string_lossy()]);
        panel.apply_update(request, gone).unwrap();
        assert_eq!(panel.totals().files, 1);
        assert_eq!(
            panel.target_names(),
            [Path::new("B").join("same").into_os_string()]
        );
    }

    #[test]
    fn updates_add_change_and_remove_by_name() {
        let mut panel = loaded("/data", vec![file("a", 1), file("c", 3), file("d", 4)]);
        let request = panel.request();
        panel
            .apply_update(request, update(vec![file("b", 2), file("C", 30)], &["d"]))
            .unwrap();
        assert_eq!(names(&panel), ["..", "a", "b", "C"]);
        assert_eq!(panel.totals().files, 3);
        assert_eq!(panel.totals().bytes, 33);
    }

    #[test]
    fn updates_keep_cursor_and_marks_on_their_entries() {
        let mut panel = loaded("/", vec![file("m", 1), file("x", 2)]);
        panel.toggle_mark_and_advance(); // mark m, cursor on x
        let request = panel.request();
        let change = panel
            .apply_update(request, update(vec![file("a", 1), file("m", 5)], &[]))
            .unwrap();
        assert_eq!(names(&panel), ["a", "m", "x"]);
        assert_eq!(cursor_name(&panel), "x");
        assert_eq!(change.cursor_from, Some(1));
        assert_eq!(panel.marked_rows().collect::<Vec<_>>(), [1]);
        assert_eq!(panel.totals().marked_bytes, 5, "mark follows the new size");
    }

    #[test]
    fn removing_the_cursor_entry_keeps_the_row() {
        let mut panel = loaded("/", vec![file("a", 1), file("b", 1), file("c", 1)]);
        panel.cursor_down(1); // b
        let request = panel.request();
        panel.apply_update(request, update(vec![], &["b"])).unwrap();
        assert_eq!(cursor_name(&panel), "c");
        panel.cursor_end();
        panel.apply_update(request, update(vec![], &["c"])).unwrap();
        assert_eq!(cursor_name(&panel), "a", "clamped to the last row");
    }

    #[test]
    fn full_update_replaces_content_and_keeps_marks_of_survivors() {
        let mut panel = loaded("/", vec![file("a", 1), file("b", 1), file("c", 1)]);
        panel.toggle_mark_and_advance(); // a
        panel.toggle_mark_and_advance(); // b
        let request = panel.request();
        let full = Update {
            full: true,
            upserts: vec![file("b", 1), file("z", 1)],
            removes: vec![],
            ..Update::default()
        };
        panel.apply_update(request, full).unwrap();
        assert_eq!(names(&panel), ["b", "z"]);
        assert_eq!(panel.marked_rows().collect::<Vec<_>>(), [0]);
        assert_eq!(panel.totals().marked_files, 1);
    }

    #[test]
    fn updates_during_loading_wait_for_completion() {
        let mut panel = Panel::new();
        let (request, _) = panel.begin_load("/".into(), None, false);
        panel.apply_batch(request, vec![file("a", 1)]);
        assert!(
            panel
                .apply_update(request, update(vec![file("b", 1)], &["a"]))
                .is_none()
        );
        assert_eq!(names(&panel), ["a"]);
        let change = panel.finish_load(request, None, None).unwrap();
        assert!(change.layout);
        assert_eq!(names(&panel), ["b"]);
    }

    #[test]
    fn stale_updates_are_ignored() {
        let mut panel = loaded("/", vec![file("a", 1)]);
        let old = panel.request();
        let (_, _) = panel.begin_load("/other".into(), None, false);
        assert!(
            panel
                .apply_update(old, update(vec![file("x", 1)], &[]))
                .is_none()
        );
        assert!(panel.mark_lost(old, "gone".into()).is_none());
    }

    #[test]
    fn lost_location_empties_the_panel_and_reports_failure() {
        let mut panel = loaded("/data", vec![file("a", 1)]);
        let request = panel.request();
        panel
            .mark_lost(request, "The folder was deleted".into())
            .unwrap();
        assert_eq!(names(&panel), [".."]);
        assert!(matches!(panel.state(), LoadState::Failed(_)));
        // It comes back when a full listing succeeds again.
        let full = Update {
            full: true,
            upserts: vec![file("a", 1)],
            removes: vec![],
            ..Update::default()
        };
        panel.apply_update(request, full).unwrap();
        assert_eq!(*panel.state(), LoadState::Complete);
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

    #[test]
    fn names_on_servers_differ_by_case() {
        let root = crate::remote::device::root_at(device::Kind::Ssh, "web");
        let named = |name: &str, size| file(name, size).exact();
        let mut panel = loaded(
            root.to_str().unwrap(),
            vec![named("File", 1), named("file", 2)],
        );
        let rows = 0..panel.row_count();
        let row = |panel: &Panel, name: &str| {
            let named = |&row: &usize| names(panel)[row] == name;
            rows.clone().find(named).unwrap()
        };
        let at = row(&panel, "file");
        panel.toggle_mark(at);
        assert_eq!(panel.target_names(), ["file"]);
        let update = Update {
            full: true,
            upserts: vec![named("file", 2), named("File", 1)],
            ..Update::default()
        };
        panel.reconcile(update);
        assert_eq!(panel.target_names(), ["file"]);
        assert_eq!(panel.row_count(), rows.len());
    }
}
