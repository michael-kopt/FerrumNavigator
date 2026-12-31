//! Comparing two folder trees for synchronization: what differs, and what
//! would be done about it. Nothing here changes a file.
//!
//! Both trees are walked together, folder by folder. A folder that cannot
//! be read completely on either side becomes one row, and nothing is said
//! about what is in it: an item must never look missing, and so be deleted
//! on the other side, only because it could not be seen. Links are items
//! of their own and are not entered.
//!
//! What both sides had in common the last time (see [`crate::sync::sync_memory`])
//! tells a new item from one that was deleted on the other side, and which
//! side of a pair changed. If both did, that is a conflict.
//!
//! An archive can take the place of a folder. Then there is only something
//! to see: no archive is ever changed, and nothing is remembered.
//!
//! [`Rows::plan`] turns the reviewed rows into a [`Plan`] to carry out.

pub mod compare;
pub mod sync_memory;
pub mod sync_plan;

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::mem;
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::jobs::plan::{NodeKind, Stamp};
use crate::panel::branch::relative_to;
use crate::panel::entry::Entry;
use crate::panel::loader::{Enumerator, Waker};
use crate::panel::mask::Mask;
use crate::remote::device::{self, Shown as _};
use crate::remote::servers;
use crate::sync::compare::{Contents, Verdict, judge};
use crate::sync::sync_memory::{Common, Keeper, Memory};
use crate::sync::sync_plan::{Copied, Plan, kind, stamp};
use crate::text::{group_digits, human_bytes};

/// Rows are handed over when there are this many, or after this long.
const BATCH: usize = 512;
const HOLD: Duration = Duration::from_millis(100);

/// Whether `a` and `A` are two names in a folder.
pub type CaseSensitive = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// What to compare. Sides are left, right.
#[derive(Debug, Clone)]
pub struct Query {
    pub roots: [PathBuf; 2],
    /// Files to include, and after `|` files and folders to leave out.
    pub mask: Mask,
    pub subfolders: bool,
    /// Reads files of the same size, whatever their dates.
    pub contents: bool,
    /// Files of the same size are the same, and no file is newer.
    pub ignore_date: bool,
    /// Dates no further apart than this are the same.
    pub tolerance: Duration,
    /// Takes only the items with these names in the two folders, which are
    /// as [`Entry::sort_key`] has them.
    pub only: Option<HashSet<String>>,
    /// What a synchronization has just copied.
    pub copied: Copied,
}

impl Query {
    /// Whether one of the folders is on a server or in a container.
    fn on_server(&self) -> bool {
        self.roots
            .iter()
            .any(|root| device::abilities(root).like_unix)
    }

    /// Whether an item would have been found if it was there.
    fn sees(&self, path: &Path, kind: NodeKind) -> bool {
        // Then folders on one side have no row.
        if kind == NodeKind::Folder && self.mask.limits_files() {
            return false;
        }
        let first = path.iter().next().unwrap_or_default();
        if self
            .only
            .as_ref()
            .is_some_and(|o| !o.contains(&folded(first)))
        {
            return false;
        }
        let mut names: Vec<_> = path.iter().map(OsStr::to_string_lossy).collect();
        let last = names.pop().unwrap_or_default();
        // As in `Walker::wanted`; a link may be one to a folder.
        let folder = kind == NodeKind::Folder;
        let wanted = self.mask.keeps(&last, folder)
            && (kind != NodeKind::Link || self.mask.keeps(&last, true));
        let folders_wanted = names.iter().all(|name| self.mask.keeps(name, true));
        wanted
            && folders_wanted
            && (self.subfolders || (names.is_empty() && kind == NodeKind::File))
    }
}

/// An item on one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub is_folder: bool,
    pub is_link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// How the two sides compare. A number is the index of a side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Same,
    /// The same but for upper and lower case in the name.
    SameButCase,
    Only(usize),
    Newer(usize),
    /// Files that differ, and neither is newer.
    Different,
    /// A file, a folder or a link, against something else.
    OtherKind,
    /// Links that lead to different places.
    OtherLink,
    /// Only on one side, but the other side cannot take the name: something
    /// has it that is left out or differs in upper and lower case.
    NameTaken(usize),
    /// A link, or something that is neither a file nor a folder, where one of
    /// the folders is on a server.
    Link,
    /// Why nothing is known about it.
    Unreadable(String),
}

/// What is known about an item from the last synchronization.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Past {
    /// These folders were not synchronized before.
    #[default]
    Unknown,
    /// They were, but the item was not the same on both sides.
    New,
    /// It was the same on both sides; whether each side changed since.
    /// A side where it is missing now counts as changed.
    Common([bool; 2]),
    /// It was, but the side where it is missing now holds nothing at all.
    /// That may be another disk, or one that is not connected.
    Emptied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Below the left root, and below the right one where that is different.
    /// For an item that is missing: where it would be.
    path: PathBuf,
    right: Option<PathBuf>,
    pub sides: [Option<Meta>; 2],
    pub state: State,
    /// A folder with something in it that is left out or not readable, so
    /// it must stay.
    pub keep: bool,
    past: Past,
    /// What the user wants instead of the proposal.
    choice: Option<Action>,
    /// For a folder: what the actions in it require.
    forced: Option<Action>,
    /// A folder on one side with no file in it.
    empty: bool,
    /// Such a folder that is not to be copied.
    ignored: bool,
    /// Only on a server, and Windows cannot have the name here.
    unfit: bool,
}

impl Row {
    /// Below the root of a side.
    pub fn path(&self, side: usize) -> &Path {
        match &self.right {
            Some(right) if side == 1 => right,
            _ => &self.path,
        }
    }

    /// What is to be done about it.
    fn action(&self, mode: Mode) -> Action {
        self.forced
            .or(self.choice)
            .unwrap_or_else(|| match propose(self, mode) {
                Action::Copy(_) if self.ignored => Action::Skip,
                action => action,
            })
    }

    /// Left out for good, so there is nothing to say about it.
    fn is_hidden(&self, action: Action) -> bool {
        self.ignored && self.choice.is_none() && action == Action::Skip
    }

    /// The side of a folder that the other side does not have. The rows of
    /// what is in it come right after it.
    fn lone_folder(&self) -> Option<usize> {
        match self.state {
            State::Only(side) if self.sides[side].is_some_and(|m| m.is_folder && !m.is_link) => {
                Some(side)
            }
            _ => None,
        }
    }

    /// The action for a wish, unless it cannot be carried out.
    fn wished(&self, wish: Wish) -> Option<Action> {
        match (wish, &self.state) {
            (_, State::Same) => None,
            (Wish::Skip, _) => Some(Action::Skip),
            (Wish::Copy(_), _) if self.unfit => None,
            (Wish::Copy(to), State::Only(side)) if *side != to => Some(Action::Copy(to)),
            // Only a file may replace a file.
            (Wish::Copy(to), State::Newer(_) | State::Different) => Some(Action::Copy(to)),
            (Wish::Delete, State::Only(side)) if !self.keep => Some(Action::Delete(*side)),
            _ => None,
        }
    }

    /// The size of what would be copied from `side`.
    fn size(&self, side: usize) -> u64 {
        self.sides[side].map_or(0, |meta| meta.size)
    }

    /// The state in words.
    pub fn reason(&self) -> String {
        let on = |side: usize| ["left", "right"][side];
        match (&self.state, self.past) {
            (State::Only(side), _) if self.unfit => {
                return format!("Only on the {}, Windows cannot have this name", on(*side));
            }
            (State::Only(side), Past::Emptied) => {
                return format!("Missing on the {}, which is empty now", on(1 - side));
            }
            (State::Only(side), Past::Common(changed)) if !self.keep => {
                let other = on(1 - side);
                return if changed[*side] {
                    format!("Deleted on the {other}, changed on the {}", on(*side))
                } else {
                    format!("Deleted on the {other}")
                };
            }
            (State::Newer(_) | State::Different, Past::Common([true, true])) => {
                return "Changed on both sides".to_owned();
            }
            (State::Newer(_) | State::Different, Past::Common([left, right])) if left != right => {
                return format!("Changed on the {}", on(usize::from(right)));
            }
            (State::Newer(side), Past::New) => {
                return format!("Newer on the {}, not synchronized before", on(*side));
            }
            _ => {}
        }
        match &self.state {
            State::Same => "Same".to_owned(),
            State::SameButCase => "Same, but the name differs in case".to_owned(),
            State::Only(side) if self.keep => {
                format!("Only on the {}, holds items left out", on(*side))
            }
            State::Only(side) => format!("Only on the {}", on(*side)),
            State::Newer(side) => format!("Newer on the {}", on(*side)),
            State::Different => "Different, neither is newer".to_owned(),
            State::OtherKind => "Not the same kind of item".to_owned(),
            State::OtherLink => "Links to different places".to_owned(),
            State::NameTaken(side) => {
                format!("Name already taken on the {}", on(1 - *side))
            }
            State::Link => "Link or special item, left as it is".to_owned(),
            State::Unreadable(error) => format!("Not readable: {error}"),
        }
    }
}

/// What synchronizing is to achieve. A number is the side that changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Each side gets what is new or changed on the other one, and loses
    /// what was deleted there. The first time nothing counts as deleted.
    #[default]
    Both,
    /// Missing and newer files go to this side. Deletes nothing.
    Update(usize),
    /// This side becomes like the other one.
    Mirror(usize),
}

impl Mode {
    pub const ALL: [Mode; 5] = [
        Mode::Both,
        Mode::Update(1),
        Mode::Update(0),
        Mode::Mirror(1),
        Mode::Mirror(0),
    ];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Both => "Both ways: pass on what is new, changed or deleted",
            Mode::Update(0) => "Update left: copy missing and newer files to the left",
            Mode::Update(_) => "Update right: copy missing and newer files to the right",
            Mode::Mirror(0) => "Mirror to left: make the left like the right, also delete",
            Mode::Mirror(_) => "Mirror to right: make the right like the left, also delete",
        }
    }
}

/// What would be done. A number is the side that changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Nothing,
    Copy(usize),
    Delete(usize),
    Skip,
    /// For the user to decide.
    Conflict,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Nothing => "=",
            Action::Copy(0) => "Copy left",
            Action::Copy(_) => "Copy right",
            Action::Delete(0) => "Delete left",
            Action::Delete(_) => "Delete right",
            Action::Skip => "Skip",
            Action::Conflict => "Conflict",
        }
    }
}

/// What the user wants to do with a row, whatever the proposal is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wish {
    /// To this side.
    Copy(usize),
    /// Of an item that is only on one side.
    Delete,
    Skip,
    /// Back to the proposal.
    Proposed,
}

pub fn propose(row: &Row, mode: Mode) -> Action {
    match (&row.state, mode) {
        (State::Same, _) => Action::Nothing,
        (State::SameButCase | State::Link | State::Unreadable(_), _) => Action::Skip,
        (State::OtherKind | State::OtherLink | State::NameTaken(_), _) => Action::Conflict,
        (State::Only(side), Mode::Mirror(to)) if *side == to => {
            if row.keep {
                Action::Skip
            } else {
                Action::Delete(to)
            }
        }
        (State::Only(_), _) if row.unfit => Action::Skip,
        (State::Only(side) | State::Newer(side), Mode::Update(to)) if *side == to => Action::Skip,
        (_, Mode::Mirror(to)) => Action::Copy(to),
        (state, Mode::Both) if row.past != Past::Unknown => pass_on(state, row),
        (State::Only(side) | State::Newer(side), _) => Action::Copy(1 - side),
        (State::Different, _) => Action::Conflict,
    }
}

/// For folders that were synchronized before.
fn pass_on(state: &State, row: &Row) -> Action {
    match (state, row.past) {
        (State::Only(side), Past::New) => Action::Copy(1 - side),
        (State::Only(side), Past::Common(changed)) if !changed[*side] => {
            if row.keep {
                Action::Skip
            } else {
                Action::Delete(*side)
            }
        }
        (State::Newer(_) | State::Different, Past::Common([true, false])) => Action::Copy(1),
        (State::Newer(_) | State::Different, Past::Common([false, true])) => Action::Copy(0),
        _ => Action::Conflict,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    /// By the side that changes.
    pub copies: [usize; 2],
    pub bytes: [u64; 2],
    pub deletes: [usize; 2],
    pub conflicts: usize,
    pub skipped: usize,
    pub same: usize,
}

impl Totals {
    fn count(&mut self, row: &Row, action: Action, add: bool) {
        let change = |count: &mut usize| {
            if add {
                *count += 1;
            } else {
                *count -= 1;
            }
        };
        match action {
            Action::Nothing => change(&mut self.same),
            Action::Copy(to) => {
                change(&mut self.copies[to]);
                let size = row.size(1 - to);
                self.bytes[to] = if add {
                    self.bytes[to].saturating_add(size)
                } else {
                    self.bytes[to].saturating_sub(size)
                };
            }
            Action::Delete(to) => change(&mut self.deletes[to]),
            Action::Skip => change(&mut self.skipped),
            Action::Conflict => change(&mut self.conflicts),
        }
    }

    pub fn text(&self, separator: &str) -> String {
        let number = |count: usize| group_digits(count as u64, separator);
        let mut parts = Vec::new();
        for (to, name) in [(1, "right"), (0, "left")] {
            if self.copies[to] > 0 {
                parts.push(format!(
                    "copy {} {name} ({})",
                    number(self.copies[to]),
                    human_bytes(self.bytes[to])
                ));
            }
        }
        for (to, name) in [(1, "right"), (0, "left")] {
            if self.deletes[to] > 0 {
                parts.push(format!("delete {} {name}", number(self.deletes[to])));
            }
        }
        if self.conflicts > 0 {
            let word = if self.conflicts == 1 { "" } else { "s" };
            parts.push(format!("{} conflict{word}", number(self.conflicts)));
        }
        if self.skipped > 0 {
            parts.push(format!("{} skipped", number(self.skipped)));
        }
        if parts.is_empty() {
            parts.push("no differences".to_owned());
        }
        parts.push(format!("{} the same", number(self.same)));
        parts.join(", ")
    }
}

/// How two trees differ, where nothing is to be done about it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Differences {
    /// By side.
    pub only: [usize; 2],
    pub newer: [usize; 2],
    pub different: usize,
    pub unknown: usize,
    pub same: usize,
}

impl Differences {
    pub fn text(&self, separator: &str) -> String {
        let parts = [
            (self.only[0], "only on the left"),
            (self.only[1], "only on the right"),
            (self.newer[0], "newer on the left"),
            (self.newer[1], "newer on the right"),
            (self.different, "different"),
            (self.unknown, "not compared"),
        ];
        let mut texts: Vec<String> = parts
            .iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, what)| format!("{} {what}", group_digits(*count as u64, separator)))
            .collect();
        if texts.is_empty() {
            texts.push("no differences".to_owned());
        }
        texts.push(format!(
            "{} the same",
            group_digits(self.same as u64, separator)
        ));
        texts.join(", ")
    }
}

/// How many files were compared, and with what result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Found {
    pub identical: usize,
    pub different: usize,
    /// By side.
    pub unique: [usize; 2],
    pub unknown: usize,
}

impl Found {
    pub fn text(&self, separator: &str) -> String {
        let number = |count: usize| group_digits(count as u64, separator);
        let [left, right] = self.unique;
        let all = self.identical + self.different + left + right + self.unknown;
        let mut text = format!(
            "Files found: {} (Identical: {}, Different: {}, Unique left: {}, Unique right: {}",
            number(all),
            number(self.identical),
            number(self.different),
            number(left),
            number(right),
        );
        if self.unknown > 0 {
            text.push_str(&format!(", Not compared: {}", number(self.unknown)));
        }
        text.push(')');
        text
    }
}

/// Which rows are listed: by what is to be done, and by the sides that have
/// the item. A row must pass both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    /// Copied to the right, or only on the left and to be deleted.
    pub to_right: bool,
    pub equal: bool,
    /// Everything else, also what is skipped.
    pub different: bool,
    pub to_left: bool,
    /// On both sides.
    pub pairs: bool,
    /// On one side.
    pub singles: bool,
}

impl Default for Shown {
    fn default() -> Self {
        Self {
            to_right: true,
            equal: true,
            different: true,
            to_left: true,
            pairs: true,
            singles: true,
        }
    }
}

impl Shown {
    fn includes(&self, row: &Row, action: Action) -> bool {
        let direction = match action {
            Action::Nothing => self.equal,
            // A deletion belongs to the side that has the item.
            Action::Copy(1) | Action::Delete(0) => self.to_right,
            Action::Copy(_) | Action::Delete(_) => self.to_left,
            Action::Skip | Action::Conflict => self.different,
        };
        let sides = if row.sides.iter().all(Option::is_some) {
            self.pairs
        } else {
            self.singles
        };
        direction && sides && !row.is_hidden(action)
    }
}

/// The rows found so far, as they are shown.
#[derive(Debug)]
pub struct Rows {
    rows: Vec<Row>,
    mode: Mode,
    shown: Shown,
    /// Folders on one side are copied even if there is no file in them.
    empty_folders: bool,
    visible: Vec<u32>,
    totals: Totals,
    /// Folders that are on both sides; they have no rows.
    folders: Vec<[PathBuf; 2]>,
    memory: Option<Memory>,
    read_only: bool,
}

impl Default for Rows {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            mode: Mode::default(),
            shown: Shown::default(),
            empty_folders: true,
            visible: Vec::new(),
            totals: Totals::default(),
            folders: Vec::new(),
            memory: None,
            read_only: false,
        }
    }
}

impl Rows {
    pub fn clear(&mut self) {
        self.rows.clear();
        self.visible.clear();
        self.totals = Totals::default();
        self.folders.clear();
        self.memory = None;
        self.read_only = false;
    }

    /// Whether an archive is among the two, so that nothing can be done.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn found(&self) -> Found {
        let mut found = Found::default();
        for row in &self.rows {
            if row.sides.iter().flatten().all(|meta| meta.is_folder) {
                continue;
            }
            match (&row.state, &row.sides) {
                (State::Link | State::Unreadable(_), _) => found.unknown += 1,
                (State::Same | State::SameButCase, _) => found.identical += 1,
                (_, [Some(_), None]) => found.unique[0] += 1,
                (_, [None, Some(_)]) => found.unique[1] += 1,
                _ => found.different += 1,
            }
        }
        found
    }

    pub fn differences(&self) -> Differences {
        let mut found = Differences::default();
        for row in &self.rows {
            match row.state {
                State::Same | State::SameButCase => found.same += 1,
                State::Only(side) | State::NameTaken(side) => found.only[side] += 1,
                State::Newer(side) => found.newer[side] += 1,
                State::Different | State::OtherKind | State::OtherLink => found.different += 1,
                State::Link | State::Unreadable(_) => found.unknown += 1,
            }
        }
        found
    }

    pub fn absorb(&mut self, batch: Batch) {
        self.read_only |= batch.read_only;
        self.memory = batch.memory.or(self.memory.take());
        self.folders.extend(batch.folders);
        for mut row in batch.rows {
            row.past = self.past(&row);
            let action = propose(&row, self.mode);
            self.totals.count(&row, action, true);
            if self.shown.includes(&row, action) {
                self.visible.push(self.rows.len() as u32);
            }
            self.rows.push(row);
        }
        for index in batch.keep {
            let Some(row) = self.rows.get_mut(index) else {
                continue;
            };
            let before = row.action(self.mode);
            self.totals.count(row, before, false);
            row.keep = true;
            row.choice = None;
            let after = row.action(self.mode);
            self.totals.count(row, after, true);
        }
    }

    fn past(&self, row: &Row) -> Past {
        let Some(memory) = self.memory.as_ref().filter(|m| m.is_known()) else {
            return Past::Unknown;
        };
        let side = usize::from(row.sides[0].is_none());
        let Some(common) = memory.find(side, row.path(side)) else {
            return Past::New;
        };
        let now = row.sides.each_ref().map(Option::as_ref);
        let same_item = now.iter().flatten().all(|meta| kind(meta) == common.kind)
            && (now.contains(&None) || common.paths[1] == row.path(1));
        if !same_item {
            return Past::New;
        }
        Past::Common([0, 1].map(|side| match now[side] {
            Some(_) if common.kind == NodeKind::Folder => false,
            Some(meta) => stamp(meta) != common.stamps[side],
            None => true,
        }))
    }

    /// Call when all rows are there, before anything is chosen.
    pub fn finish(&mut self) {
        let used = [0, 1].map(|side| {
            !self.folders.is_empty() || self.rows.iter().any(|row| row.sides[side].is_some())
        });
        for row in &mut self.rows {
            if let (State::Only(side), Past::Common(_)) = (&row.state, row.past)
                && !used[1 - side]
            {
                row.past = Past::Emptied;
            }
        }
        // From the end, so that what is in a folder is known before it.
        for index in (0..self.rows.len()).rev() {
            let empty = self.rows[index].lone_folder().is_some()
                && self.rows[self.inside(index)]
                    .iter()
                    .all(|row| row.lone_folder().is_some());
            self.rows[index].empty = empty;
        }
        self.set_empty_folders(self.empty_folders);
    }

    /// Whether folders on one side without a file in them are copied, or
    /// else neither copied nor shown.
    pub fn set_empty_folders(&mut self, copy: bool) {
        self.empty_folders = copy;
        for row in &mut self.rows {
            row.ignored = row.empty && !copy;
        }
        self.settle();
        self.list();
    }

    /// Whether these folders were synchronized before.
    pub fn is_known(&self) -> bool {
        self.memory.as_ref().is_some_and(Memory::is_known)
    }

    /// What to remember of this comparison, which must be complete. Folders
    /// become known when they were just synchronized (`ran`), or when there
    /// is nothing to synchronize.
    pub fn memory(&self, query: &Query, ran: bool) -> Option<Memory> {
        let memory = self.memory.as_ref()?;
        let same = self.rows.iter().all(|row| row.state == State::Same);
        if !(ran || memory.is_known() || same) {
            return None;
        }
        let mut items: Vec<Common> = self
            .folders
            .iter()
            .map(|paths| Common {
                paths: paths.clone(),
                kind: NodeKind::Folder,
                stamps: [Stamp {
                    size: 0,
                    modified: None,
                }; 2],
            })
            .collect();
        // Old items that are not to be forgotten: those that differ now, and
        // whatever is in places that could not be looked into.
        let mut differing = HashSet::new();
        let mut unseen = HashSet::new();
        for row in &self.rows {
            match (&row.state, &row.sides) {
                (State::Same | State::SameButCase, [Some(left), Some(right)]) => {
                    items.push(Common {
                        paths: [row.path(0).to_owned(), row.path(1).to_owned()],
                        kind: kind(left),
                        stamps: [stamp(left), stamp(right)],
                    });
                }
                (State::Only(_) | State::Newer(_) | State::Different, _) => {
                    differing.extend([(0, row.path(0)), (1, row.path(1))]);
                }
                _ => unseen.extend([(0, row.path(0)), (1, row.path(1))]),
            }
        }
        let now: HashSet<PathBuf> = items.iter().map(|item| item.paths[0].clone()).collect();
        let kept = memory.items().iter().filter(|old| {
            let places = [0, 1].map(|side| (side, old.paths[side].as_path()));
            !now.contains(&old.paths[0])
                && (places.iter().any(|place| differing.contains(place))
                    || places.iter().any(|(side, path)| {
                        path.ancestors()
                            .any(|above| unseen.contains(&(*side, above)))
                    })
                    || !query.sees(&old.paths[0], old.kind))
        });
        items.extend(kept.cloned());
        Some(memory.with(items))
    }

    /// Proposes anew for all rows; what the user chose is dropped.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        for row in &mut self.rows {
            row.choice = None;
        }
        self.settle();
        self.list();
    }

    /// Changes what is done about the shown rows `indices`, and about
    /// everything in folders among them. Returns how many of these rows
    /// cannot be treated that way; they stay as they are.
    pub fn choose(&mut self, indices: &[usize], wish: Wish) -> usize {
        if self.read_only {
            return indices.len();
        }
        let mut refused = 0;
        for index in indices {
            let Some(index) = self.visible.get(*index).map(|&i| i as usize) else {
                continue;
            };
            refused += usize::from(!self.wish(index, wish));
            for inside in self.inside(index) {
                self.wish(inside, wish);
            }
        }
        self.settle();
        refused
    }

    fn wish(&mut self, index: usize, wish: Wish) -> bool {
        let row = &mut self.rows[index];
        if wish == Wish::Proposed {
            row.choice = None;
            return true;
        }
        let action = row.wished(wish);
        row.choice = action.or(row.choice);
        action.is_some()
    }

    /// The rows of what is in folder row `index`; none for other rows.
    fn inside(&self, index: usize) -> Range<usize> {
        let start = index + 1;
        let row = &self.rows[index];
        let Some(side) = row.lone_folder() else {
            return start..start;
        };
        let folder = row.path(side);
        let count = self.rows[start..]
            .iter()
            .take_while(|row| row.path(side).starts_with(folder))
            .count();
        start..start + count
    }

    /// Makes folders follow what is chosen for the items in them: a copy
    /// needs its folder, and a folder with something that stays must stay.
    fn settle(&mut self) {
        let mode = self.mode;
        self.totals = Totals::default();
        let mut open: Vec<(usize, usize)> = Vec::new();
        for index in 0..self.rows.len() {
            self.rows[index].forced = None;
            while let Some(&(folder, side)) = open.last()
                && !self.rows[index]
                    .path(side)
                    .starts_with(self.rows[folder].path(side))
            {
                open.pop();
            }
            let action = self.rows[index].action(mode);
            for &(folder, side) in &open {
                let folder = &mut self.rows[folder];
                match (action, folder.action(mode)) {
                    (Action::Copy(to), _) if to != side => folder.forced = Some(action),
                    (Action::Delete(_), _) => {}
                    (_, Action::Delete(_)) => folder.forced = Some(Action::Skip),
                    _ => {}
                }
            }
            if let Some(side) = self.rows[index].lone_folder() {
                open.push((index, side));
            }
        }
        for row in &self.rows {
            let action = row.action(mode);
            if !row.is_hidden(action) {
                self.totals.count(row, action, true);
            }
        }
    }

    /// Everything that is to be done, for folders `roots` that were
    /// compared.
    pub fn plan(&self, roots: [PathBuf; 2]) -> Plan {
        if self.read_only {
            return Plan::new(roots, Totals::default());
        }
        let mut plan = Plan::new(roots, self.totals);
        let mut next = 0;
        for (index, row) in self.rows.iter().enumerate() {
            let action = row.action(self.mode);
            match action {
                Action::Copy(to) => plan.copy(row, to),
                Action::Delete(side) if index >= next => {
                    let inside = self.inside(index);
                    let all = self.rows[inside.clone()]
                        .iter()
                        .all(|row| row.action(self.mode) == action);
                    // Otherwise what is in it is deleted one by one.
                    if all && !row.keep {
                        plan.delete(row, side, &self.rows[inside.clone()]);
                        next = inside.end;
                    }
                }
                _ => {}
            }
        }
        plan
    }

    pub fn show(&mut self, shown: Shown) {
        self.shown = shown;
        self.list();
    }

    /// A row stays listed when another action is chosen for it, until this
    /// is done again.
    fn list(&mut self) {
        let (mode, shown) = (self.mode, self.shown);
        let rows = self.rows.iter().zip(0u32..);
        self.visible = rows
            .filter(|(row, _)| shown.includes(row, row.action(mode)))
            .map(|(_, index)| index)
            .collect();
    }

    /// How many rows are shown.
    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<(&Row, Action)> {
        let row = self.rows.get(*self.visible.get(index)? as usize)?;
        Some((row, row.action(self.mode)))
    }

    pub fn totals(&self) -> Totals {
        self.totals
    }
}

/// What the scan found since the last time.
#[derive(Debug, Default)]
pub struct Batch {
    pub rows: Vec<Row>,
    /// Rows sent before (counted from the first one) to set `keep` on.
    pub keep: Vec<usize>,
    folders: Vec<[PathBuf; 2]>,
    /// Comes before the first row, like the next one.
    memory: Option<Memory>,
    read_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub folders: usize,
    pub files: usize,
    pub current: PathBuf,
    /// The index of an archive is being read, which has come this far in
    /// percent.
    pub reading: Option<u8>,
}

/// How a scan ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub folders: usize,
    pub files: usize,
    pub unreadable: usize,
    pub stopped: bool,
    /// What archives do not show, and why.
    pub notes: Vec<String>,
    /// Why there was nothing to compare.
    pub failed: Option<String>,
    pub elapsed: Duration,
}

#[derive(Debug, Default)]
struct Shared {
    batch: Mutex<Batch>,
    progress: Mutex<Progress>,
    done: Mutex<Option<Summary>>,
    cancel: AtomicBool,
    pending: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A running (or finished) scan. Dropping it stops the worker.
#[derive(Debug)]
pub struct Scan {
    shared: Arc<Shared>,
}

impl Scan {
    /// Starts on a new thread. `waker` is called from that thread when there
    /// is something to drain.
    pub fn start(
        query: Query,
        enumerator: Arc<dyn Enumerator>,
        case_sensitive: CaseSensitive,
        memory: Option<Keeper>,
        waker: Waker,
    ) -> Scan {
        let shared = Arc::new(Shared::default());
        let (inner, wake) = (shared.clone(), waker.clone());
        let spawned = thread::Builder::new()
            .name("sync-scan".to_owned())
            .spawn(move || {
                let mut walker =
                    Walker::new(&query, &*enumerator, &*case_sensitive, &inner, &*wake);
                walker.keeper = memory;
                walker.run();
            });
        if let Err(error) = spawned {
            *lock(&shared.done) = Some(Summary {
                failed: Some(format!("The comparison could not be started: {error}")),
                ..Summary::default()
            });
            waker();
        }
        Scan { shared }
    }

    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    pub fn progress(&self) -> Progress {
        lock(&self.shared.progress).clone()
    }

    /// Takes what was found since the last time, and the end if it came.
    pub fn drain(&self) -> (Batch, Option<Summary>) {
        // The flag first, so that what comes during the drain wakes again;
        // then the end, after which no more rows come.
        self.shared.pending.store(false, Ordering::SeqCst);
        let done = lock(&self.shared.done).take();
        (mem::take(&mut *lock(&self.shared.batch)), done)
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Whether two folders can be compared at all, and whether one is in an
/// archive.
fn check_roots(roots: &[PathBuf; 2], enumerator: &dyn Enumerator) -> Result<bool, String> {
    let mut real = Vec::new();
    let mut archives = false;
    let is_other = |root: &PathBuf| !device::abilities(root).synchronizes;
    if roots.iter().any(is_other) {
        return Err(
            "Folders on a phone or another connected device cannot be synchronized. Comparing \
             the panels works, and marks what to copy."
                .to_owned(),
        );
    }
    for root in roots {
        if device::abilities(root).far {
            let there = device::reach(root).and_then(|()| device::stat(root));
            match there {
                Ok(Some(entry)) if entry.is_dir() => {}
                Ok(_) => return Err(format!("This folder was not found:\n{}", root.shown())),
                Err(error) => return Err(format!("{} cannot be read:\n{error}", root.shown())),
            }
            real.push(device::as_root(root, false));
            continue;
        }
        let archive = enumerator.archive_of(root).filter(|_| root.is_absolute());
        if let Some(archive) = archive {
            archives = true;
            let inside = root.strip_prefix(&archive).unwrap_or(Path::new(""));
            let place = archive.canonicalize().unwrap_or_else(|_| archive.clone());
            real.push(place.join(inside));
            continue;
        }
        if !root.is_absolute() || !root.is_dir() {
            return Err(format!("This folder was not found:\n{}", root.display()));
        }
        // Links and other names for the same place.
        real.push(root.canonicalize().unwrap_or_else(|_| root.clone()));
    }
    for (a, b) in [(&real[0], &real[1]), (&real[1], &real[0])] {
        // There "a" and "A" are two folders.
        let below = match device::abilities(a).like_unix {
            true => b.strip_prefix(a).ok().map(Path::to_path_buf),
            false => relative_to(a, b),
        };
        match below {
            Some(rest) if rest.as_os_str().is_empty() => {
                return Err("Both sides are the same folder.".to_owned());
            }
            // Nothing is written, so an archive may be in the folder.
            Some(_) if archives => {}
            Some(_) => return Err("One folder is inside the other.".to_owned()),
            None => {}
        }
    }
    Ok(archives)
}

/// A folder to walk.
struct Place {
    paths: [PathBuf; 2],
    on: [bool; 2],
    metas: [Option<Meta>; 2],
    /// Rows of the folders it is in that are only on this side.
    owners: Vec<usize>,
    /// See [`Row`].
    unfit: bool,
}

type Listing = io::Result<Vec<Entry>>;

/// So many folders of a server are listed at a time. Each answer takes its
/// time to come, however little there is in the folder.
const AT_ONCE: usize = 3;

fn folded(name: &OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

fn name_of<'a>(pair: &[Option<&'a Entry>; 2]) -> &'a str {
    pair[0].or(pair[1]).map_or("", Entry::sort_key)
}

struct Walker<'a> {
    query: &'a Query,
    enumerator: &'a dyn Enumerator,
    case_sensitive: &'a (dyn Fn(&Path) -> bool + Send + Sync),
    shared: &'a Shared,
    wake: &'a (dyn Fn() + Send + Sync),
    keeper: Option<Keeper>,
    contents: Contents,
    summary: Summary,
    batch: Batch,
    sent: Instant,
    /// Rows made so far.
    count: usize,
    pending: Vec<Place>,
    /// Folders of servers that were listed in advance.
    listed: HashMap<(usize, PathBuf), Listing>,
    /// To tell a file that is the same but for a date the server made up.
    past: Option<Memory>,
}

impl<'a> Walker<'a> {
    fn new(
        query: &'a Query,
        enumerator: &'a dyn Enumerator,
        case_sensitive: &'a (dyn Fn(&Path) -> bool + Send + Sync),
        shared: &'a Shared,
        wake: &'a (dyn Fn() + Send + Sync),
    ) -> Self {
        Self {
            query,
            enumerator,
            case_sensitive,
            shared,
            wake,
            keeper: None,
            contents: Contents::default(),
            summary: Summary::default(),
            batch: Batch::default(),
            sent: Instant::now(),
            count: 0,
            pending: Vec::new(),
            listed: HashMap::new(),
            past: None,
        }
    }

    fn stopped(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }

    fn run(mut self) {
        let started = Instant::now();
        match check_roots(&self.query.roots, self.enumerator) {
            Ok(read_only) => {
                self.batch.read_only = read_only;
                if read_only {
                    self.read_archives();
                }
                let keeper = self.keeper.take().filter(|_| !read_only);
                self.batch.memory = keeper.map(|k| Memory::load(&k, &self.query.roots));
                if self.query.on_server() {
                    self.past.clone_from(&self.batch.memory);
                }
                self.pending.push(Place {
                    paths: Default::default(),
                    on: [true, true],
                    metas: [None, None],
                    owners: Vec::new(),
                    unfit: false,
                });
            }
            Err(why) => self.summary.failed = Some(why),
        }
        while let Some(place) = self.pending.pop() {
            if self.stopped() {
                break;
            }
            self.enter(place);
            self.send(false);
        }
        self.summary.stopped = self.stopped();
        self.summary.elapsed = started.elapsed();
        self.send(true);
        *lock(&self.shared.done) = Some(self.summary.clone());
        self.signal();
    }

    /// Reads the indexes first, which can take long.
    fn read_archives(&mut self) {
        for root in &self.query.roots {
            let (shared, stopped) = (self.shared, || self.stopped());
            self.enumerator.prepare(root, &mut |percent| {
                *lock(&shared.progress) = Progress {
                    current: root.clone(),
                    reading: Some(percent),
                    ..Progress::default()
                };
                !stopped()
            });
            if stopped() {
                return;
            }
            let note = self.enumerator.inside_archive(root).and_then(|i| i.note);
            if let Some(note) = note {
                let name = root.file_name().unwrap_or_default().to_string_lossy();
                self.summary.notes.push(format!("{name}: {note}"));
            }
        }
    }

    fn signal(&self) {
        if !self.shared.pending.swap(true, Ordering::SeqCst) {
            (self.wake)();
        }
    }

    fn send(&mut self, all: bool) {
        if !all && self.batch.rows.len() < BATCH && self.sent.elapsed() < HOLD {
            return;
        }
        self.sent = Instant::now();
        let batch = &self.batch;
        if batch.rows.is_empty()
            && batch.keep.is_empty()
            && batch.folders.is_empty()
            && batch.memory.is_none()
            && !batch.read_only
        {
            return;
        }
        let batch = mem::take(&mut self.batch);
        {
            let mut shared = lock(&self.shared.batch);
            shared.rows.extend(batch.rows);
            shared.keep.extend(batch.keep);
            shared.folders.extend(batch.folders);
            shared.read_only |= batch.read_only;
            shared.memory = batch.memory.or(shared.memory.take());
        }
        self.signal();
    }

    /// Returns the row's index.
    fn row(&mut self, paths: [PathBuf; 2], sides: [Option<Meta>; 2], state: State) -> usize {
        let [path, right] = paths;
        self.batch.rows.push(Row {
            right: (right != path).then_some(right),
            path,
            sides,
            state,
            keep: false,
            past: Past::Unknown,
            choice: None,
            forced: None,
            empty: false,
            ignored: false,
            unfit: false,
        });
        self.count += 1;
        self.count - 1
    }

    /// Lists this folder of a server, and some that come after it.
    fn list_there(&mut self, side: usize, path: &Path) -> Listing {
        let wanted = (side, path.to_path_buf());
        if let Some(listed) = self.listed.remove(&wanted) {
            return listed;
        }
        let mut next = vec![wanted.clone()];
        for place in self.pending.iter().rev() {
            for side in [0, 1] {
                let key = (side, place.paths[side].clone());
                let there = place.on[side] && device::abilities(&self.query.roots[side]).far;
                if there && next.len() < AT_ONCE && !self.listed.contains_key(&key) {
                    next.push(key);
                }
            }
            if next.len() == AT_ONCE {
                break;
            }
        }
        let list = |(side, path): &(usize, PathBuf)| self.list(&self.query.roots[*side].join(path));
        let found: Vec<Listing> = thread::scope(|scope| {
            let others: Vec<_> = next[1..]
                .iter()
                .map(|key| scope.spawn(move || list(key)))
                .collect();
            let first = list(&next[0]);
            let others = others.into_iter().map(|thread| {
                let lost = || io::Error::other("The folder could not be listed.");
                thread.join().unwrap_or_else(|_| Err(lost()))
            });
            std::iter::once(first).chain(others).collect()
        });
        self.listed.extend(next.into_iter().zip(found));
        self.listed
            .remove(&wanted)
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    fn list(&self, dir: &Path) -> Listing {
        let mut entries = Vec::new();
        self.enumerator.enumerate(dir, &mut |entry| {
            entries.push(entry);
            if self.stopped() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })?;
        entries.sort_by(|a, b| a.sort_key().cmp(b.sort_key()));
        Ok(entries)
    }

    fn enter(&mut self, mut place: Place) {
        *lock(&self.shared.progress) = Progress {
            folders: self.summary.folders,
            files: self.summary.files,
            current: place.paths[usize::from(!place.on[0])].clone(),
            reading: None,
        };
        let is_root = place.paths[0].as_os_str().is_empty();
        let mut listed = [Vec::new(), Vec::new()];
        for side in [0, 1] {
            if !place.on[side] {
                continue;
            }
            let listing = match device::abilities(&self.query.roots[side]).far {
                true => self.list_there(side, &place.paths[side]),
                false => self.list(&self.query.roots[side].join(&place.paths[side])),
            };
            match listing {
                Ok(entries) => listed[side] = entries,
                Err(error) if is_root => {
                    let root = self.query.roots[side].shown();
                    self.summary.failed = Some(format!("{root} cannot be read:\n{error}"));
                    return;
                }
                Err(error) => {
                    self.summary.unreadable += 1;
                    self.batch.keep.extend(&place.owners);
                    self.row(
                        place.paths,
                        place.metas,
                        State::Unreadable(error.to_string()),
                    );
                    return;
                }
            }
        }
        if self.stopped() {
            // The lists may be cut short.
            return;
        }
        self.summary.folders += 1;
        if place.on == [true, true] && !is_root {
            self.batch.folders.push(place.paths.clone());
        }
        if let ([true, false] | [false, true], false) = (place.on, self.query.mask.limits_files()) {
            let side = usize::from(!place.on[0]);
            let row = self.row(place.paths.clone(), place.metas, State::Only(side));
            self.mark_unfit(place.unfit);
            place.owners.push(row);
        }
        self.pair(&place, listed);
    }

    /// Says it of the last row.
    fn mark_unfit(&mut self, unfit: bool) {
        if let Some(row) = self.batch.rows.last_mut() {
            row.unfit = unfit;
        }
    }

    /// Whether an item takes part.
    fn wanted(&self, place: &Place, entry: &Entry) -> bool {
        let is_root = place.paths[0].as_os_str().is_empty();
        if let Some(only) = self.query.only.as_ref().filter(|_| is_root)
            && !only.contains(entry.sort_key())
        {
            return false;
        }
        self.query
            .mask
            .keeps(&entry.name().to_string_lossy(), entry.is_dir())
            && (self.query.subfolders || !entry.is_dir())
    }

    /// Whether each side tells upper from lower case, asked only when it
    /// makes a difference.
    fn sensitive(&self, place: &Place, listed: &[Vec<Entry>; 2]) -> [bool; 2] {
        let mut seen: HashMap<&str, &OsStr> = HashMap::new();
        let matters = listed
            .iter()
            .flatten()
            .any(|entry| *seen.entry(entry.sort_key()).or_insert(entry.name()) != entry.name());
        [0, 1].map(|side| {
            matters
                && place.on[side]
                && (device::abilities(&self.query.roots[side]).like_unix
                    || (self.case_sensitive)(&self.query.roots[side].join(&place.paths[side])))
        })
    }

    fn pair(&mut self, place: &Place, listed: [Vec<Entry>; 2]) {
        let sensitive = self.sensitive(place, &listed);
        // Every name in use, also those that are left out.
        let key = |side: usize, name: &OsStr| {
            if sensitive[side] {
                name.to_string_lossy().into_owned()
            } else {
                folded(name)
            }
        };
        let mut taken: [HashSet<String>; 2] =
            [0, 1].map(|side| listed[side].iter().map(|e| key(side, e.name())).collect());
        let all = listed.each_ref().map(Vec::len);
        let [left, right] = listed.map(|entries| -> Vec<Entry> {
            entries
                .into_iter()
                .filter(|e| self.wanted(place, e))
                .collect()
        });
        if left.len() < all[0] || right.len() < all[1] {
            self.batch.keep.extend(&place.owners);
        }

        let mut rest: Vec<Option<&Entry>> = right.iter().map(Some).collect();
        let exact: HashMap<&OsStr, usize> = right
            .iter()
            .enumerate()
            .map(|(i, e)| (e.name(), i))
            .collect();
        let mut found: Vec<Option<&Entry>> = left
            .iter()
            .map(|entry| exact.get(entry.name()).and_then(|&i| rest[i].take()))
            .collect();
        if sensitive != [true, true] {
            // Only real text: in lossy text different names could look the
            // same.
            let real = |entry: &Entry| entry.name().to_str().is_some();
            let mut others: HashMap<&str, usize> = HashMap::new();
            for (i, entry) in rest.iter().enumerate() {
                if let Some(entry) = entry.filter(|e| real(e)) {
                    others.entry(entry.sort_key()).or_insert(i);
                }
            }
            for (entry, found) in left.iter().zip(&mut found) {
                if found.is_none() && real(entry) {
                    *found = others.remove(entry.sort_key()).and_then(|i| rest[i].take());
                }
            }
        }

        // By name. What is in the folders comes after the files.
        let mut items: Vec<[Option<&Entry>; 2]> =
            left.iter().zip(found).map(|(l, r)| [Some(l), r]).collect();
        items.extend(rest.into_iter().flatten().map(|r| [None, Some(r)]));
        items.sort_by(|a, b| name_of(a).cmp(name_of(b)));
        let mut folders = Vec::new();
        for pair in items {
            if self.stopped() {
                return;
            }
            folders.extend(self.item(place, pair, &mut taken, &key));
            self.send(false);
        }
        // Reversed, so that the first is walked first.
        self.pending.extend(folders.into_iter().rev());
    }

    fn meta(&self, place: &Place, side: usize, entry: &Entry) -> Meta {
        let path = || {
            self.query.roots[side]
                .join(&place.paths[side])
                .join(entry.name())
        };
        Meta {
            is_folder: entry.is_dir(),
            // Cloud files are reparse points too, but not links.
            is_link: match device::abilities(&self.query.roots[side]).like_unix {
                // A link to a file is as good as the file.
                true => servers::odd(entry).is_some(),
                false => {
                    entry.attributes().reparse_point
                        && std::fs::symlink_metadata(path())
                            .map_or(true, |m| m.file_type().is_symlink())
                }
            },
            size: entry.size(),
            modified: entry.modified(),
        }
    }

    /// Compares one item. Returns it when it is a folder to walk.
    fn item(
        &mut self,
        place: &Place,
        pair: [Option<&Entry>; 2],
        taken: &mut [HashSet<String>; 2],
        key: &dyn Fn(usize, &OsStr) -> String,
    ) -> Option<Place> {
        let either = pair[0].or(pair[1])?;
        let paths = [0, 1].map(|side| {
            let name = pair[side].unwrap_or(either).name();
            place.paths[side].join(name)
        });
        let metas = [0, 1].map(|side| pair[side].map(|e| self.meta(place, side, e)));
        self.summary.files += metas.iter().flatten().filter(|m| !m.is_folder).count();
        if self.query.on_server() && metas.iter().flatten().any(|meta| meta.is_link) {
            self.batch.keep.extend(&place.owners);
            self.row(paths, metas, State::Link);
            return None;
        }
        let (left, right) = match metas {
            [Some(left), Some(right)] => (left, right),
            [only, _] => {
                let side = usize::from(only.is_none());
                let meta = metas[side]?;
                let there = |side: usize| device::abilities(&self.query.roots[side]).like_unix;
                let unfit = place.unfit
                    || there(side) && !there(1 - side) && !servers::fits_here(either.name());
                // Taken by something left out, or by another name in the
                // same letters that goes there as well.
                if !taken[1 - side].insert(key(1 - side, either.name())) {
                    self.batch.keep.extend(&place.owners);
                    self.row(paths, metas, State::NameTaken(side));
                } else if meta.is_folder && !meta.is_link {
                    return Some(Place {
                        paths,
                        on: [side == 0, side == 1],
                        metas,
                        owners: place.owners.clone(),
                        unfit,
                    });
                } else {
                    self.row(paths, metas, State::Only(side));
                    self.mark_unfit(unfit);
                }
                return None;
            }
        };
        let same_name = pair[0].map(Entry::name) == pair[1].map(Entry::name);
        let state = if left.is_link != right.is_link || left.is_folder != right.is_folder {
            State::OtherKind
        } else if left.is_link && self.in_archive() {
            State::Unreadable("links in archives are not compared".to_owned())
        } else if left.is_link {
            let target = |side: usize| std::fs::read_link(self.full(side, &paths[side]));
            match (target(0), target(1)) {
                (Ok(a), Ok(b)) if a == b => State::Same,
                (Ok(_), Ok(_)) => State::OtherLink,
                (Err(error), _) | (_, Err(error)) => self.unreadable(&error),
            }
        } else if left.is_folder {
            return Some(Place {
                paths,
                on: [true, true],
                metas,
                owners: Vec::new(),
                unfit: false,
            });
        } else {
            self.files([left, right], &paths)?
        };
        let state = match state {
            State::Same if !same_name => State::SameButCase,
            state => state,
        };
        self.row(paths, metas, state);
        None
    }

    fn in_archive(&self) -> bool {
        let mut roots = self.query.roots.iter();
        roots.any(|root| self.enumerator.archive_of(root).is_some())
    }

    fn full(&self, side: usize, path: &Path) -> PathBuf {
        self.query.roots[side].join(path)
    }

    fn unreadable(&mut self, error: &io::Error) -> State {
        self.summary.unreadable += 1;
        State::Unreadable(error.to_string())
    }

    /// Whether neither file changed since they were the same, whatever dates
    /// they have: a server may not take that of the file it gets.
    fn known_as_same(&self, metas: [Meta; 2], paths: &[PathBuf; 2]) -> bool {
        let stamps = metas.map(|meta| stamp(&meta));
        self.query.copied.has(paths, stamps)
            || self
                .past
                .as_ref()
                .and_then(|memory| memory.find(0, &paths[0]))
                .is_some_and(|common| common.paths == *paths && common.stamps == stamps)
    }

    /// `None` when it was stopped.
    fn files(&mut self, metas: [Meta; 2], paths: &[PathBuf; 2]) -> Option<State> {
        let [left, right] = metas.map(|m| (m.size, m.modified));
        let on_server = self.query.on_server();
        let tolerance = match on_server {
            // Most of them know whole seconds only.
            true => self.query.tolerance.max(Duration::from_secs(1)),
            false => self.query.tolerance,
        };
        let verdict = judge(left, right, tolerance);
        let mut state = match verdict {
            _ if self.query.ignore_date && left.0 == right.0 => State::Same,
            _ if self.query.ignore_date => State::Different,
            Verdict::Same => State::Same,
            Verdict::Newer(side) => State::Newer(side),
            Verdict::Different => State::Different,
        };
        if on_server && state != State::Same && left.0 == right.0 {
            let same = !self.query.contents && self.known_as_same(metas, paths);
            state = if same { State::Same } else { state };
        }
        if self.query.contents && left.0 == right.0 {
            let full = [self.full(0, &paths[0]), self.full(1, &paths[1])];
            let cancel = &self.shared.cancel;
            let same = left.0 == 0
                || match self.contents.same(
                    [&full[0], &full[1]],
                    self.enumerator,
                    cancel,
                    &mut |_| {},
                ) {
                    Ok(same) => same,
                    Err(_) if self.stopped() => return None,
                    Err(error) => return Some(self.unreadable(&error)),
                };
            if same {
                state = State::Same;
            } else if state == State::Same {
                state = State::Different;
            }
        }
        Some(state)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::panel::loader::StdEnumerator;
    use std::sync::mpsc;
    use std::time::UNIX_EPOCH;

    pub(crate) struct Temp(pub PathBuf);

    impl Temp {
        pub fn new(name: &str) -> Self {
            let id = std::process::id();
            let path = crate::testing::temp_root().join(format!("ferrum-sync-{name}-{id}"));
            for side in ["l", "r"] {
                std::fs::create_dir_all(path.join(side)).unwrap();
            }
            Self(path)
        }

        /// `name` below the temporary folder, with a date in seconds.
        pub fn put(&self, name: &str, text: &str, second: u64) {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000 + second))
                .unwrap();
        }

        pub fn query(&self) -> Query {
            Query {
                roots: [self.0.join("l"), self.0.join("r")],
                mask: Mask::parse(""),
                subfolders: true,
                contents: false,
                copied: Copied::default(),
                ignore_date: false,
                tolerance: Duration::from_secs(2),
                only: None,
            }
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scan_with(
        query: Query,
        enumerator: Arc<dyn Enumerator>,
        sensitive: CaseSensitive,
    ) -> (Rows, Summary) {
        scan_all(query, enumerator, sensitive, None)
    }

    pub(crate) fn scan_all(
        query: Query,
        enumerator: Arc<dyn Enumerator>,
        sensitive: CaseSensitive,
        memory: Option<Keeper>,
    ) -> (Rows, Summary) {
        let (tx, rx) = mpsc::channel();
        let waker: Waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let scan = Scan::start(query, enumerator, sensitive, memory, waker);
        let mut rows = Rows::default();
        loop {
            rx.recv_timeout(Duration::from_secs(20)).unwrap();
            let (batch, done) = scan.drain();
            rows.absorb(batch);
            if let Some(summary) = done {
                rows.finish();
                return (rows, summary);
            }
        }
    }

    pub(crate) const DIFFERENCES: Shown = Shown {
        to_right: true,
        equal: false,
        different: true,
        to_left: true,
        pairs: true,
        singles: true,
    };

    pub(crate) fn scan(query: Query) -> (Rows, Summary) {
        scan_with(query, Arc::new(StdEnumerator), Arc::new(|_| false))
    }

    /// `name action` for every row shown.
    fn lines(rows: &mut Rows, mode: Mode) -> Vec<String> {
        rows.set_mode(mode);
        shown(rows)
    }

    pub(crate) fn shown(rows: &Rows) -> Vec<String> {
        (0..rows.len())
            .map(|i| {
                let (row, action) = rows.get(i).unwrap();
                let path = row.path(0).to_string_lossy().replace('\\', "/");
                let action = match action {
                    Action::Nothing => "=",
                    Action::Copy(0) => "<",
                    Action::Copy(_) => ">",
                    Action::Delete(0) => "x<",
                    Action::Delete(_) => ">x",
                    Action::Skip => "-",
                    Action::Conflict => "!",
                };
                format!("{path} {action}")
            })
            .collect()
    }

    #[test]
    fn every_mode_proposes_what_it_says() {
        let temp = Temp::new("modes");
        temp.put("l/same", "a", 0);
        temp.put("r/same", "a", 1);
        temp.put("l/newer", "new", 9);
        temp.put("r/newer", "old", 0);
        temp.put("l/older", "old", 0);
        temp.put("r/older", "newest", 9);
        temp.put("l/size", "a", 0);
        temp.put("r/size", "ab", 0);
        temp.put("l/sub/one", "1", 0);
        temp.put("r/sub/two", "22", 0);
        temp.put("l/mine/deep/file", "1", 0);
        temp.put("r/theirs/file", "1", 0);
        temp.put("l/kind", "1", 0);
        temp.put("r/kind/file", "1", 0);
        let (mut rows, summary) = scan(temp.query());
        assert_eq!(summary.failed, None);
        assert_eq!((summary.folders, summary.unreadable), (5, 0));
        assert_eq!(
            lines(&mut rows, Mode::Both),
            [
                "kind !",
                "newer >",
                "older <",
                "same =",
                "size !",
                "mine >",
                "mine/deep >",
                "mine/deep/file >",
                "sub/one >",
                "sub/two <",
                "theirs <",
                "theirs/file <",
            ]
        );
        let totals = rows.totals();
        assert_eq!((totals.copies, totals.bytes), ([4, 5], [9, 5]));
        assert_eq!((totals.conflicts, totals.same), (2, 1));
        assert_eq!(
            totals.text(","),
            "copy 5 right (5 B), copy 4 left (9 B), 2 conflicts, 1 the same"
        );
        assert_eq!(
            lines(&mut rows, Mode::Update(1)),
            [
                "kind !",
                "newer >",
                "older -",
                "same =",
                "size !",
                "mine >",
                "mine/deep >",
                "mine/deep/file >",
                "sub/one >",
                "sub/two -",
                "theirs -",
                "theirs/file -",
            ]
        );
        assert_eq!(
            lines(&mut rows, Mode::Mirror(0)),
            [
                "kind !",
                "newer <",
                "older <",
                "same =",
                "size <",
                "mine x<",
                "mine/deep x<",
                "mine/deep/file x<",
                "sub/one x<",
                "sub/two <",
                "theirs <",
                "theirs/file <",
            ]
        );
        assert_eq!(rows.totals().deletes, [4, 0]);
        rows.show(DIFFERENCES);
        assert_eq!(rows.len(), 11);
    }

    #[test]
    fn the_list_can_be_limited_by_direction_and_sides() {
        let temp = Temp::new("shown");
        temp.put("l/both", "a", 0);
        temp.put("r/both", "a", 0);
        temp.put("l/new", "b", 60);
        temp.put("r/new", "a", 0);
        temp.put("l/left", "a", 0);
        temp.put("r/right", "a", 0);
        temp.put("l/size", "a", 0);
        temp.put("r/size", "ab", 0);
        let (mut rows, _) = scan(temp.query());
        assert_eq!(rows.len(), 5);
        assert_eq!(
            rows.found().text(","),
            "Files found: 5 (Identical: 1, Different: 2, Unique left: 1, Unique right: 1)"
        );
        type Change = fn(&mut Shown);
        let cases: [(Change, &[&str]); 6] = [
            (|s| s.to_right = false, &["both =", "right <", "size !"]),
            (
                |s| s.to_left = false,
                &["both =", "left >", "new >", "size !"],
            ),
            (
                |s| s.equal = false,
                &["left >", "new >", "right <", "size !"],
            ),
            (
                |s| s.different = false,
                &["both =", "left >", "new >", "right <"],
            ),
            (|s| s.pairs = false, &["left >", "right <"]),
            (|s| s.singles = false, &["both =", "new >", "size !"]),
        ];
        for (change, expected) in cases {
            let mut wanted = Shown::default();
            change(&mut wanted);
            rows.show(wanted);
            assert_eq!(shown(&rows), expected, "{wanted:?}");
        }
        // What is deleted is on the side of what is there.
        rows.show(Shown {
            to_right: false,
            ..Shown::default()
        });
        assert_eq!(lines(&mut rows, Mode::Mirror(1)), ["both =", "right >x"]);
    }

    #[test]
    fn dates_other_items_and_empty_folders_can_be_ignored() {
        let temp = Temp::new("ignored");
        temp.put("l/date", "a", 60);
        temp.put("r/date", "b", 0);
        temp.put("l/size", "abc", 60);
        temp.put("r/size", "b", 0);
        temp.put("l/Sub/date", "b", 0);
        temp.put("l/full/deep/x", "b", 0);
        for folder in ["l/full/none", "l/none/none", "r/void"] {
            std::fs::create_dir_all(temp.0.join(folder)).unwrap();
        }
        let query = Query {
            ignore_date: true,
            ..temp.query()
        };
        let (rows, _) = scan(query.clone());
        assert_eq!(shown(&rows)[..2], ["date =", "size !"]);
        let (rows, _) = scan(Query {
            contents: true,
            ..query.clone()
        });
        assert_eq!(shown(&rows)[0], "date !");

        let (mut rows, _) = scan(Query {
            only: Some(["sub".to_owned(), "size".to_owned()].into()),
            ..query.clone()
        });
        assert_eq!(shown(&rows), ["size !", "Sub >", "Sub/date >"]);
        rows.set_empty_folders(false);
        assert_eq!(rows.len(), 3, "it has a file");
        let only = Query {
            only: Some(["sub".to_owned()].into()),
            ..query.clone()
        };
        assert!(only.sees(Path::new("SUB/x"), NodeKind::File));
        assert!(!only.sees(Path::new("size"), NodeKind::File));

        let (mut rows, _) = scan(query);
        let all = rows.totals();
        rows.set_empty_folders(false);
        assert_eq!(
            shown(&rows)[2..],
            [
                "full >",
                "full/deep >",
                "full/deep/x >",
                "Sub >",
                "Sub/date >"
            ]
        );
        let less = rows.totals();
        assert_eq!((all.copies[0], less.copies[0]), (1, 0));
        assert_eq!((all.copies[1] - less.copies[1], less.skipped), (3, 0));
        // Deleting is another matter.
        rows.set_mode(Mode::Mirror(1));
        assert_eq!(rows.totals().deletes, [0, 1]);
        rows.set_empty_folders(true);
        rows.set_mode(Mode::Both);
        assert_eq!(rows.totals(), all);
    }

    #[test]
    fn what_is_left_out_is_neither_listed_nor_deleted_with_its_folder() {
        let temp = Temp::new("mask");
        temp.put("r/old/keep.bak", "1", 0);
        temp.put("r/old/file.txt", "1", 0);
        temp.put("r/gone/file.txt", "1", 0);
        temp.put("r/.git/file.txt", "1", 0);
        let mut query = temp.query();
        query.mask = Mask::parse("|*.bak;.git\\");
        let (mut rows, _) = scan(query);
        assert_eq!(
            lines(&mut rows, Mode::Mirror(1)),
            ["gone >x", "gone/file.txt >x", "old -", "old/file.txt >x"]
        );
        assert_eq!(rows.totals().skipped, 1);
        assert!(rows.get(2).unwrap().0.reason().contains("left out"));

        let mut query = temp.query();
        query.mask = Mask::parse("*.bak");
        let (mut rows, _) = scan(query);
        // No folders, which would be copied for one file in them.
        assert_eq!(lines(&mut rows, Mode::Both), ["old/keep.bak <"]);

        let mut query = temp.query();
        query.subfolders = false;
        assert_eq!(scan(query).0.len(), 0);
    }

    /// Cannot list folders called `closed`, one of them only partly.
    struct Closed;

    impl Enumerator for Closed {
        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            StdEnumerator.enumerate(dir, sink)?;
            if dir.ends_with("closed") {
                return Err(io::Error::other("access denied"));
            }
            Ok(())
        }

        fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
            StdEnumerator.stat(dir, name)
        }
    }

    #[test]
    fn what_cannot_be_read_never_counts_as_missing() {
        let temp = Temp::new("closed");
        temp.put("l/closed/a", "1", 0);
        temp.put("r/closed/b", "1", 0);
        temp.put("r/extra/closed/c", "1", 0);
        temp.put("r/extra/d", "1", 0);
        let (mut rows, summary) = scan_with(temp.query(), Arc::new(Closed), Arc::new(|_| false));
        assert_eq!(
            lines(&mut rows, Mode::Mirror(1)),
            ["closed -", "extra -", "extra/d >x", "extra/closed -"]
        );
        assert_eq!(summary.unreadable, 2);
        assert!(rows.get(0).unwrap().0.reason().contains("access denied"));
    }

    /// Lists a fixed set of names in every folder of a side.
    struct Names([&'static [&'static str]; 2]);

    impl Enumerator for Names {
        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            for name in self.0[usize::from(dir.ends_with("r"))] {
                let attributes = crate::panel::entry::Attributes::default();
                let kind = crate::panel::entry::EntryKind::File;
                let _ = sink(Entry::new(name.into(), kind, 1, None, attributes));
            }
            Ok(())
        }

        fn stat(&self, _: &Path, _: &OsStr) -> io::Result<Option<Entry>> {
            Ok(None)
        }
    }

    #[test]
    fn case_matters_only_where_both_folders_tell_it_apart() {
        let temp = Temp::new("case");
        let run = |names: [&'static [&'static str]; 2], left: bool, right: bool| {
            let sensitive = move |dir: &Path| if dir.ends_with("r") { right } else { left };
            let (rows, _) = scan_with(temp.query(), Arc::new(Names(names)), Arc::new(sensitive));
            (0..rows.len())
                .map(|i| {
                    let row = rows.get(i).unwrap().0;
                    let names = [0, 1].map(|side| row.path(side).display().to_string());
                    (names.concat(), row.state.clone())
                })
                .collect::<Vec<_>>()
        };
        let row = |names: &str, state| (names.to_owned(), state);
        let one: [&[&str]; 2] = [&["Read"], &["READ"]];
        assert_eq!(
            run(one, false, false),
            [row("ReadREAD", State::SameButCase)]
        );
        assert_eq!(
            run(one, true, true),
            [
                row("ReadRead", State::Only(0)),
                row("READREAD", State::Only(1))
            ]
        );
        // The right folder can hold only one of the two.
        assert_eq!(
            run([&["a", "A"], &["A"]], true, false),
            [row("aa", State::NameTaken(0)), row("AA", State::Same)]
        );
        assert_eq!(
            run([&["a", "A"], &[]], true, false),
            [row("aa", State::Only(0)), row("AA", State::NameTaken(0))]
        );
    }

    #[test]
    fn contents_find_what_dates_hide() {
        let temp = Temp::new("contents");
        temp.put("l/sly", "abc", 0);
        temp.put("r/sly", "abd", 0);
        temp.put("l/touched", "abc", 0);
        temp.put("r/touched", "abc", 99);
        temp.put("l/new", "abc", 99);
        temp.put("r/new", "abd", 0);
        let (mut rows, _) = scan(temp.query());
        assert_eq!(
            lines(&mut rows, Mode::Both),
            ["new >", "sly =", "touched <"]
        );
        let mut query = temp.query();
        query.contents = true;
        let (mut rows, _) = scan(query);
        assert_eq!(
            lines(&mut rows, Mode::Both),
            ["new >", "sly !", "touched ="]
        );
    }

    #[test]
    fn folders_that_overlap_or_are_missing_are_refused() {
        let temp = Temp::new("roots");
        temp.put("l/sub/a", "1", 0);
        let failed = |left: PathBuf, right: PathBuf| {
            let mut query = temp.query();
            query.roots = [left, right];
            scan(query).1.failed.unwrap_or_default()
        };
        let l = temp.0.join("l");
        assert!(failed(l.clone(), l.join("../l")).contains("same folder"));
        assert!(failed(l.join("sub"), l.clone()).contains("inside"));
        assert!(failed(l.clone(), temp.0.join("none")).contains("not found"));
        assert!(failed("l".into(), l).contains("not found"));
    }

    fn local(_: [u16; 6]) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_secs(1_000_000))
    }

    fn archives() -> Arc<crate::archive::Archives> {
        Arc::new(crate::archive::Archives::new(
            Arc::new(StdEnumerator),
            local,
        ))
    }

    fn reasons(rows: &Rows) -> Vec<String> {
        (0..rows.len())
            .map(|i| {
                let row = rows.get(i).unwrap().0;
                let path = row.path(usize::from(row.sides[0].is_none()));
                let path = path.to_string_lossy().replace('\\', "/");
                format!("{path}: {}", row.reason())
            })
            .collect()
    }

    #[test]
    fn an_archive_is_compared_but_never_changed() {
        let temp = Temp::new("archive");
        let mut zip = crate::archive::zip::build::Zip::default();
        for (name, data) in [
            ("docs/same", "same"),
            ("docs/sneaky", "abcd"),
            ("docs/dated", "dated"),
            ("docs/packed", "p"),
            ("../evil", "no"),
        ] {
            zip.add(&crate::archive::zip::build::spec(name, data.as_bytes()));
        }
        std::fs::write(temp.0.join("r/a.zip"), zip.finish()).unwrap();
        temp.put("r/docs/same", "same", 1);
        temp.put("r/docs/sneaky", "abce", 0);
        temp.put("r/docs/dated", "dated", 500);
        temp.put("r/loose", "l", 0);
        let keeper = Keeper {
            dir: temp.0.join("memory"),
            identify: Arc::new(|path| path.display().to_string()),
        };
        let run = |contents, roots| {
            let query = Query {
                roots,
                contents,
                ..temp.query()
            };
            let keeper = Some(keeper.clone());
            scan_all(query, archives(), Arc::new(|_| false), keeper)
        };
        // The archive is even in the folder it is compared with.
        let roots = || [temp.0.join("r/a.zip"), temp.0.join("r")];
        let (mut rows, summary) = run(false, roots());
        assert_eq!(summary.failed, None);
        assert_eq!(summary.notes, ["a.zip: NOT SHOWN: 1 with unsafe names"]);
        assert_eq!(
            reasons(&rows),
            [
                "a.zip: Only on the right",
                "loose: Only on the right",
                "docs/dated: Newer on the right",
                "docs/packed: Only on the left",
                "docs/same: Same",
                "docs/sneaky: Same",
            ]
        );
        assert_eq!(
            rows.differences().text(","),
            "1 only on the left, 2 only on the right, 1 newer on the right, 2 the same"
        );
        assert!(rows.is_read_only());
        assert_eq!(rows.choose(&[0, 1], Wish::Delete), 2);
        assert!(rows.plan(roots()).is_empty());
        assert!(rows.memory(&temp.query(), true).is_none());

        let (rows, _) = run(true, roots());
        let found = reasons(&rows);
        assert_eq!(found[2], "docs/dated: Same");
        assert_eq!(found[5], "docs/sneaky: Different, neither is newer");

        // A folder in it, on the other side.
        let (rows, _) = run(true, [temp.0.join("r/docs"), temp.0.join("r/a.zip/docs")]);
        assert_eq!(rows.differences().same, 2);

        let (rows, summary) = run(true, [roots()[0].clone(), roots()[0].clone()]);
        assert_eq!(summary.failed.unwrap(), "Both sides are the same folder.");
        assert!(rows.is_empty());
        std::fs::write(temp.0.join("r/bad.zip"), "nothing").unwrap();
        let (_, summary) = run(true, [temp.0.join("r/bad.zip"), temp.0.join("l")]);
        assert!(summary.failed.unwrap().contains("cannot be read"));
    }

    #[test]
    fn contents_in_every_format_are_compared() {
        let temp = Temp::new("formats");
        let long: String = (1..=12_000)
            .map(|i| format!("line {i} of the packed file\n"))
            .collect();
        temp.put("l/docs/hello.txt", "hellO", 0);
        temp.put("l/docs/long.txt", &long, 0);
        temp.put("l/docs/empty.txt", "", 0);
        temp.put("l/top.txt", "top", 0);
        std::fs::create_dir_all(temp.0.join("l/docs/none")).unwrap();
        let small = crate::archive::packed::tests::SMALL;
        for (name, bytes) in small {
            std::fs::write(temp.0.join(name), bytes).unwrap();
        }
        for (name, _) in small {
            for other in ["l", "small.7z", "small.tar.gz"] {
                if other == name {
                    continue;
                }
                let query = Query {
                    roots: [temp.0.join(name), temp.0.join(other)],
                    contents: true,
                    ..temp.query()
                };
                let (rows, summary) = scan_with(query, archives(), Arc::new(|_| false));
                assert_eq!((summary.failed, summary.unreadable), (None, 0), "{name}");
                let found = rows.differences();
                let expected = if other == "l" {
                    [0, 1, 0, 3]
                } else {
                    [0, 0, 0, 4]
                };
                let newer = found.newer[0] + found.newer[1];
                let only = found.only[0] + found.only[1];
                let counts = [only, found.different + newer, found.unknown, found.same];
                assert_eq!(counts, expected, "{name}, {other}: {:?}", reasons(&rows));
            }
        }
    }
}
