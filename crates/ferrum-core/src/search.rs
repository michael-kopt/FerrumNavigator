//! Find files (Alt+F7): walks folders on a background thread and streams
//! the entries that pass every filter.
//!
//! Filters:
//! - Names, as a [`Mask`]. A pattern without wildcards matches anywhere in
//!   the name, so `report` finds `Q3 report.pdf`. Folders match the file
//!   patterns too unless the mask has folder patterns of its own (`src\`).
//! - Text in the file, in UTF-8, UTF-16 LE and (for non-ASCII text)
//!   Windows-1252, read in one pass per file. Case folding covers ASCII.
//! - Size (files only) and modification time.
//!
//! Folders reached through junctions or symbolic links are reported but not
//! entered, so a link cycle cannot make the search run forever. A folder
//! that cannot be listed is counted and skipped.
//!
//! The worker publishes found entries into a shared buffer and wakes the UI
//! at most once until it drains; progress is read on demand.

use std::io;
use std::mem;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::panel::entry::Entry;
use crate::panel::loader::{Enumerator, Waker, online_only};
use crate::panel::mask::Mask;
use crate::source::{Encoding, FileSource, Needle, Source};

/// Bytes read at a time when looking for text.
const CHUNK: usize = 1 << 20;

/// Text to look for inside files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextQuery {
    text: String,
    match_case: bool,
    needles: Vec<Needle>,
}

impl TextQuery {
    /// `None` for empty text.
    pub fn new(text: &str, match_case: bool) -> Option<Self> {
        let mut needles: Vec<Needle> = [Encoding::Utf8, Encoding::Utf16Le]
            .into_iter()
            .filter_map(|encoding| Needle::new(text, encoding, match_case))
            .collect();
        // ASCII text has the same bytes in UTF-8 and Windows-1252.
        if !text.is_ascii()
            && let Some(needle) = Needle::new(text, Encoding::Windows1252, match_case)
        {
            needles.push(needle);
        }
        (!needles.is_empty()).then(|| Self {
            text: text.to_owned(),
            match_case,
            needles,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn match_case(&self) -> bool {
        self.match_case
    }

    /// Whether `source` contains the text in any of its encodings. Stops
    /// with `Ok(false)` when `cancel` is set.
    pub fn found_in(&self, source: &mut impl Source, cancel: &AtomicBool) -> io::Result<bool> {
        self.found_in_chunks(source, cancel, CHUNK)
    }

    fn found_in_chunks(
        &self,
        source: &mut impl Source,
        cancel: &AtomicBool,
        chunk: usize,
    ) -> io::Result<bool> {
        let len = source.len();
        // Even, so UTF-16 candidates stay on code-unit boundaries.
        let chunk = chunk.max(2) & !1;
        let overlap = self.needles.iter().map(Needle::byte_len).max().unwrap_or(1) as usize - 1;
        let mut buf = vec![0; chunk + overlap];
        let mut start = 0u64;
        while start < len {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let read = source.read_at(start, &mut buf)?;
            if read == 0 {
                break;
            }
            let bytes = &buf[..read];
            let span = (read.min(chunk)) as u64;
            let hit = self.needles.iter().any(|needle| {
                (0..span)
                    .step_by(needle.unit() as usize)
                    .any(|i| needle.matches_at(bytes, i as usize))
            });
            if hit {
                return Ok(true);
            }
            start += span;
        }
        Ok(false)
    }
}

/// What to look for, and where.
#[derive(Debug, Clone, Default)]
pub struct Query {
    pub roots: Vec<PathBuf>,
    pub names: Mask,
    pub subfolders: bool,
    pub text: Option<TextQuery>,
    /// Inclusive bounds; files only.
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Modified at or after this time.
    pub modified_after: Option<SystemTime>,
    /// Modified before this time.
    pub modified_before: Option<SystemTime>,
}

impl Query {
    /// Whether only files can match: text and size describe files.
    fn files_only(&self) -> bool {
        self.text.is_some() || self.min_size.is_some() || self.max_size.is_some()
    }

    /// The filters that need no file contents.
    fn matches_entry(&self, entry: &Entry) -> bool {
        let name = entry.sort_key();
        let named = if entry.is_dir() {
            !self.files_only()
                && (self.names.matches_name(name, true)
                    || (!self.names.has_folder_patterns() && self.names.matches_name(name, false)))
        } else {
            self.names.matches_name(name, false)
        };
        if !named {
            return false;
        }
        if !entry.is_dir() {
            let size = entry.size();
            if self.min_size.is_some_and(|min| size < min)
                || self.max_size.is_some_and(|max| size > max)
            {
                return false;
            }
        }
        if self.modified_after.is_some() || self.modified_before.is_some() {
            let Some(modified) = entry.modified() else {
                return false;
            };
            if self.modified_after.is_some_and(|after| modified < after)
                || self
                    .modified_before
                    .is_some_and(|before| modified >= before)
            {
                return false;
            }
        }
        true
    }
}

/// Builds the name mask from what the user typed: patterns without
/// wildcards match anywhere in the name, and an empty field means
/// everything.
pub fn name_mask(text: &str) -> Mask {
    let widen = |part: &str| -> Vec<String> {
        part.split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| {
                if p.contains(['*', '?']) {
                    p.to_owned()
                } else if let Some(body) = p.strip_suffix(['\\', '/']) {
                    if body.is_empty() {
                        p.to_owned()
                    } else {
                        format!("*{body}*\\")
                    }
                } else {
                    format!("*{p}*")
                }
            })
            .collect()
    };
    let (include, exclude) = text.split_once('|').unwrap_or((text, ""));
    let mut include = widen(include);
    if include.is_empty() {
        include.push("*".to_owned());
    }
    Mask::parse(&format!(
        "{}|{}",
        include.join(";"),
        widen(exclude).join(";")
    ))
}

/// One found entry and the folder it is in.
#[derive(Debug, Clone)]
pub struct Hit {
    pub folder: Arc<Path>,
    pub entry: Entry,
}

impl Hit {
    pub fn path(&self) -> PathBuf {
        self.folder.join(self.entry.name())
    }
}

/// How far a running search has got.
#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub folders: u64,
    pub files: u64,
    pub found: usize,
    pub current: PathBuf,
}

/// How a search ended.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub found: usize,
    pub folders: u64,
    pub files: u64,
    /// Folders that could not be listed and files that could not be read.
    pub unreadable: u64,
    /// The first such error, for the status line.
    pub first_error: Option<String>,
    pub cancelled: bool,
    pub elapsed: Duration,
}

/// What [`Search::drain`] returns.
#[derive(Debug, Default)]
pub struct Drained {
    pub hits: Vec<Hit>,
    /// Set once, after the last hit.
    pub done: Option<Summary>,
}

#[derive(Default)]
struct Shared {
    cancel: AtomicBool,
    pending: AtomicBool,
    hits: Mutex<Vec<Hit>>,
    progress: Mutex<Progress>,
    done: Mutex<Option<Summary>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A running (or finished) search. Dropping it stops the worker.
pub struct Search {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Search {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Search").finish_non_exhaustive()
    }
}

impl Search {
    /// Starts searching on a new thread. `waker` is called from that thread
    /// when there is something to drain.
    pub fn start(query: Query, enumerator: Arc<dyn Enumerator>, waker: Waker) -> Search {
        let shared = Arc::new(Shared::default());
        let worker = Walker {
            query,
            shared: shared.clone(),
            waker: waker.clone(),
            summary: Summary::default(),
        };
        let spawned = thread::Builder::new()
            .name("find-files".to_owned())
            .spawn(move || worker.run(&*enumerator));
        if let Err(error) = spawned {
            *lock(&shared.done) = Some(Summary {
                first_error: Some(format!("could not start the search: {error}")),
                ..Summary::default()
            });
            waker();
        }
        Search { shared }
    }

    /// Asks the worker to stop; it reports `cancelled` when it does.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    pub fn progress(&self) -> Progress {
        lock(&self.shared.progress).clone()
    }

    /// Takes what arrived since the last drain. Clears the wake flag first,
    /// so anything published during the drain wakes the UI again.
    pub fn drain(&self) -> Drained {
        self.shared.pending.store(false, Ordering::SeqCst);
        // `done` first: once it is set every hit is already in the buffer.
        let done = lock(&self.shared.done).take();
        let hits = mem::take(&mut *lock(&self.shared.hits));
        Drained { hits, done }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct Walker {
    query: Query,
    shared: Arc<Shared>,
    waker: Waker,
    summary: Summary,
}

impl Walker {
    fn cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }

    fn wake(&self) {
        if !self.shared.pending.swap(true, Ordering::SeqCst) {
            (self.waker)();
        }
    }

    fn failed(&mut self, what: &Path, error: &io::Error) {
        self.summary.unreadable += 1;
        if self.summary.first_error.is_none() {
            self.summary.first_error = Some(format!("{}: {error}", what.display()));
        }
    }

    fn run(mut self, enumerator: &dyn Enumerator) {
        let started = Instant::now();
        let mut pending: Vec<PathBuf> = self.query.roots.iter().rev().cloned().collect();
        while let Some(dir) = pending.pop() {
            if self.cancelled() {
                break;
            }
            self.summary.folders += 1;
            {
                let mut progress = lock(&self.shared.progress);
                progress.folders = self.summary.folders;
                progress.current = dir.clone();
            }
            let mut entries = Vec::new();
            let cancel = &self.shared.cancel;
            let listed = enumerator.enumerate(&dir, &mut |entry| {
                entries.push(entry);
                if cancel.load(Ordering::Relaxed) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            });
            if let Err(error) = listed {
                self.failed(&dir, &error);
                continue;
            }
            let folder: Arc<Path> = Arc::from(dir.as_path());
            let mut found = Vec::new();
            let mut subfolders = Vec::new();
            for entry in entries {
                if self.cancelled() {
                    break;
                }
                if entry.is_dir() {
                    if self.query.subfolders && !entry.attributes().reparse_point {
                        subfolders.push(dir.join(entry.name()));
                    }
                } else {
                    self.summary.files += 1;
                }
                if self.query.matches_entry(&entry) && self.contents_match(&folder, &entry) {
                    found.push(Hit {
                        folder: folder.clone(),
                        entry,
                    });
                }
            }
            lock(&self.shared.progress).files = self.summary.files;
            if !found.is_empty() {
                self.summary.found += found.len();
                lock(&self.shared.progress).found = self.summary.found;
                lock(&self.shared.hits).append(&mut found);
                self.wake();
            }
            // Reversed, so folders are entered in listing order.
            pending.extend(subfolders.into_iter().rev());
        }
        self.summary.cancelled = self.cancelled();
        self.summary.elapsed = started.elapsed();
        *lock(&self.shared.done) = Some(mem::take(&mut self.summary));
        self.wake();
    }

    fn contents_match(&mut self, folder: &Path, entry: &Entry) -> bool {
        let Some(text) = &self.query.text else {
            return true;
        };
        if entry.is_dir() {
            return false;
        }
        let path = folder.join(entry.name());
        if online_only(&path) {
            // A search must not download a whole cloud drive or phone.
            let why = "Only online; its contents were not searched.";
            self.failed(&path, &io::Error::other(why));
            return false;
        }
        let result = FileSource::open(&path)
            .and_then(|mut source| text.found_in(&mut source, &self.shared.cancel));
        match result {
            Ok(found) => found,
            Err(error) => {
                self.failed(&path, &error);
                false
            }
        }
    }
}

/// Parses a size such as `1500`, `10k`, `2.5 MB` or `1g` (binary units).
/// Empty text means no limit.
pub fn parse_size(text: &str) -> Result<Option<u64>, String> {
    let text = text.trim().to_ascii_lowercase();
    if text.is_empty() {
        return Ok(None);
    }
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let multiplier: u64 = match unit.trim() {
        "" | "b" | "bytes" => 1,
        "k" | "kb" => 1 << 10,
        "m" | "mb" => 1 << 20,
        "g" | "gb" => 1 << 30,
        "t" | "tb" => 1 << 40,
        _ => return Err(format!("'{}' is not a size, like 500, 10k or 2.5 MB", text)),
    };
    let value: f64 = number
        .parse()
        .map_err(|_| format!("'{text}' is not a size, like 500, 10k or 2.5 MB"))?;
    let bytes = value * multiplier as f64;
    if !bytes.is_finite() || bytes >= u64::MAX as f64 {
        return Err(format!("'{text}' is too large"));
    }
    Ok(Some(bytes.round() as u64))
}

/// A point in time as typed: a span back from now, or a calendar date (to
/// be read as local midnight by the frontend).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Ago(Duration),
    Date { year: i32, month: u32, day: u32 },
}

/// Parses `2026-01-31`, or a span back from now: `12h`, `7d` (or just `7`),
/// `2w`, `1y`. Empty text means no limit.
pub fn parse_when(text: &str) -> Result<Option<When>, String> {
    let text = text.trim().to_ascii_lowercase();
    if text.is_empty() {
        return Ok(None);
    }
    let bad = || format!("'{text}' is not a date (2026-01-31) or a time back (12h, 7d, 2w, 1y)");
    let parts: Vec<&str> = text.split('-').collect();
    if let [year, month, day] = parts[..] {
        let (Ok(year), Ok(month), Ok(day)) = (year.parse(), month.parse(), day.parse()) else {
            return Err(bad());
        };
        if !(1601..=9999).contains(&year)
            || !(1..=12).contains(&month)
            || day < 1
            || day > days_in_month(year, month)
        {
            return Err(bad());
        }
        return Ok(Some(When::Date { year, month, day }));
    }
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let count: u64 = number.parse().map_err(|_| bad())?;
    let hours: u64 = match unit.trim() {
        "h" | "hour" | "hours" => 1,
        "" | "d" | "day" | "days" => 24,
        "w" | "week" | "weeks" => 24 * 7,
        "y" | "year" | "years" => 24 * 365,
        _ => return Err(bad()),
    };
    let seconds = count
        .checked_mul(hours * 3600)
        .ok_or_else(|| format!("'{text}' is too far back"))?;
    Ok(Some(When::Ago(Duration::from_secs(seconds))))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::loader::StdEnumerator;
    use crate::source::Memory;
    use std::collections::BTreeSet;
    use std::fs;
    use std::sync::mpsc;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = crate::testing::temp_root()
            .join(format!("ferrum-search-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs a search to the end; returns found paths relative to `root`
    /// (folders with a trailing `\`) and the summary.
    fn run(root: &Path, query: Query) -> (BTreeSet<String>, Summary) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let search = Search::start(
            Query {
                roots: vec![root.to_path_buf()],
                ..query
            },
            Arc::new(StdEnumerator),
            Arc::new(move || {
                let _ = lock(&tx).send(());
            }),
        );
        let mut found = BTreeSet::new();
        loop {
            rx.recv_timeout(Duration::from_secs(10))
                .expect("search woke");
            let drained = search.drain();
            for hit in drained.hits {
                let relative = hit.path().strip_prefix(root).unwrap().display().to_string();
                let suffix = if hit.entry.is_dir() { "\\" } else { "" };
                found.insert(format!("{relative}{suffix}"));
            }
            if let Some(summary) = drained.done {
                assert_eq!(summary.found, found.len());
                return (found, summary);
            }
        }
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn tree(name: &str) -> PathBuf {
        let root = temp_dir(name);
        fs::create_dir_all(root.join("src").join("deep")).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("readme.md"), "Hello World").unwrap();
        fs::write(root.join("src").join("main.rs"), "fn main() { hello(); }").unwrap();
        fs::write(
            root.join("src").join("deep").join("lib.rs"),
            "x".repeat(5000),
        )
        .unwrap();
        fs::write(root.join("docs").join("Report Q3.txt"), "quarterly").unwrap();
        root
    }

    fn query(names: &str) -> Query {
        Query {
            names: name_mask(names),
            subfolders: true,
            ..Query::default()
        }
    }

    #[test]
    fn finds_by_name_in_subfolders_files_and_folders() {
        let root = tree("names");
        let (found, summary) = run(&root, query("*.rs"));
        assert_eq!(found, set(&["src\\deep\\lib.rs", "src\\main.rs"]));
        assert_eq!(summary.folders, 4);
        assert_eq!(summary.files, 4);
        assert!(!summary.cancelled);

        // No wildcards: anywhere in the name, folders included.
        let (found, _) = run(&root, query("rep"));
        assert_eq!(found, set(&["docs\\Report Q3.txt"]));
        let (found, _) = run(&root, query("e"));
        assert_eq!(
            found,
            set(&["readme.md", "docs\\Report Q3.txt", "src\\deep\\"])
        );
        // An explicit folder pattern finds folders only.
        let (found, _) = run(&root, query("*\\"));
        assert_eq!(found, set(&["docs\\", "src\\", "src\\deep\\"]));
        // Exclusions; and no subfolders.
        let (found, _) = run(&root, query("*.*|*.rs;d*"));
        assert_eq!(found, set(&["readme.md", "docs\\Report Q3.txt", "src\\"]));
        let (found, _) = run(
            &root,
            Query {
                subfolders: false,
                ..query("")
            },
        );
        assert_eq!(found, set(&["readme.md", "docs\\", "src\\"]));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn filters_by_size_and_date_files_only() {
        let root = tree("size");
        let (found, _) = run(
            &root,
            Query {
                min_size: Some(1000),
                ..query("")
            },
        );
        assert_eq!(found, set(&["src\\deep\\lib.rs"]));
        let (found, _) = run(
            &root,
            Query {
                max_size: Some(11),
                ..query("")
            },
        );
        assert_eq!(found, set(&["readme.md", "docs\\Report Q3.txt"]));

        let now = SystemTime::now();
        let hour = Duration::from_secs(3600);
        let (found, _) = run(
            &root,
            Query {
                modified_after: Some(now + hour),
                ..query("")
            },
        );
        assert!(found.is_empty());
        let (found, _) = run(
            &root,
            Query {
                modified_after: Some(now - hour),
                modified_before: Some(now + hour),
                ..query("*.md")
            },
        );
        assert_eq!(found, set(&["readme.md"]));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn finds_text_in_files_in_several_encodings() {
        let root = tree("text");
        let text = |t: &str, case: bool| Query {
            text: TextQuery::new(t, case),
            ..query("")
        };
        let (found, _) = run(&root, text("hello", false));
        assert_eq!(found, set(&["readme.md", "src\\main.rs"]));
        let (found, _) = run(&root, text("hello", true));
        assert_eq!(found, set(&["src\\main.rs"]));

        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend("x Grüße".encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(root.join("wide.txt"), utf16).unwrap();
        fs::write(root.join("ansi.txt"), b"Gr\xFC\xDFe").unwrap();
        fs::write(root.join("utf8.txt"), "Grüße").unwrap();
        let (found, _) = run(&root, text("grüße", false));
        assert_eq!(found, set(&["ansi.txt", "utf8.txt", "wide.txt"]));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn text_across_chunk_boundaries() {
        let cancel = AtomicBool::new(false);
        let query = TextQuery::new("needle", false).unwrap();
        let mut bytes = b"hay hay ".to_vec();
        bytes.extend(b"NEEDLE");
        for chunk in [2, 3, 7, 1 << 20] {
            let mut source = Memory(bytes.clone());
            assert!(query.found_in_chunks(&mut source, &cancel, chunk).unwrap());
        }
        let mut source = Memory(b"needl".to_vec());
        assert!(!query.found_in_chunks(&mut source, &cancel, 2).unwrap());
        cancel.store(true, Ordering::Relaxed);
        let mut source = Memory(bytes);
        assert!(!query.found_in(&mut source, &cancel).unwrap());
        assert!(TextQuery::new("", false).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn contents_that_are_only_online_are_not_fetched() {
        let root = temp_dir("online");
        for name in ["here.txt", "online.txt"] {
            std::fs::write(root.join(name), "a needle").unwrap();
        }
        let marked = std::process::Command::new("attrib")
            .arg("+O")
            .arg(root.join("online.txt"))
            .status();
        assert!(marked.unwrap().success());
        let text = TextQuery::new("needle", false);
        let (found, summary) = run(&root, Query { text, ..query("") });
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(summary.unreadable, 1);
        assert!(summary.first_error.unwrap().contains("Only online"));
        // By name it is found as ever.
        assert_eq!(run(&root, query("online")).0.len(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn missing_folders_are_counted_and_cancel_stops() {
        let root = temp_dir("missing");
        let (found, summary) = run(&root.join("nope"), query(""));
        assert!(found.is_empty());
        assert_eq!(summary.unreadable, 1);
        assert!(summary.first_error.is_some());

        let search = Search::start(
            Query {
                roots: vec![root.clone()],
                ..query("")
            },
            Arc::new(StdEnumerator),
            Arc::new(|| {}),
        );
        search.cancel();
        let deadline = Instant::now() + Duration::from_secs(5);
        let summary = loop {
            if let Some(summary) = search.drain().done {
                break summary;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        };
        assert!(summary.cancelled || summary.folders <= 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn parses_sizes_and_times() {
        assert_eq!(parse_size(""), Ok(None));
        assert_eq!(parse_size("1500"), Ok(Some(1500)));
        assert_eq!(parse_size("10k"), Ok(Some(10_240)));
        assert_eq!(parse_size("2.5 MB"), Ok(Some(2_621_440)));
        assert_eq!(parse_size("1G"), Ok(Some(1 << 30)));
        assert!(parse_size("ten").is_err());
        assert!(parse_size("5 parsecs").is_err());

        assert_eq!(parse_when(" "), Ok(None));
        assert_eq!(
            parse_when("7d"),
            Ok(Some(When::Ago(Duration::from_secs(7 * 86_400))))
        );
        assert_eq!(parse_when("7"), parse_when("7 days"));
        assert_eq!(
            parse_when("12h"),
            Ok(Some(When::Ago(Duration::from_secs(12 * 3600))))
        );
        assert_eq!(
            parse_when("2w"),
            Ok(Some(When::Ago(Duration::from_secs(14 * 86_400))))
        );
        assert_eq!(
            parse_when("2024-02-29"),
            Ok(Some(When::Date {
                year: 2024,
                month: 2,
                day: 29
            }))
        );
        assert!(parse_when("2023-02-29").is_err());
        assert!(parse_when("2026-13-01").is_err());
        assert!(parse_when("soon").is_err());
    }

    #[test]
    fn name_masks_widen_plain_words() {
        let mask = name_mask("rep; *.rs | old");
        assert!(mask.matches_name("q3 report.pdf", false));
        assert!(mask.matches_name("main.rs", false));
        assert!(!mask.matches_name("old report.pdf", false));
        assert!(name_mask("").matches_name("anything", false));
        assert!(name_mask("  ").matches_name("x.y", false));
        let folders = name_mask("src\\");
        assert!(folders.has_folder_patterns());
        assert!(folders.matches_name("my-src-tree", true));
        assert!(!folders.matches_name("src", false));
    }
}
