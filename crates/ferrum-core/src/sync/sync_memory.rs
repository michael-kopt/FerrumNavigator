//! What two folder trees had in common after the last synchronization.
//!
//! Without it an item on one side only could be new there or deleted on the
//! other side. A [`Memory`] tells the two apart, and also which side of a
//! differing pair was changed. It is only ever used to propose; a memory
//! that is missing or damaged means that nothing is known, so that nothing
//! is taken for deleted.
//!
//! One text file per pair of folders: a header with what identifies the
//! folders, a line per item, and a last line with their number. Which of
//! the two is on the left does not matter.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::jobs::plan::{NodeKind, Stamp};

const FORMAT: &str = "ferrum-sync 1";

/// Where memories are kept, and how folders are told apart.
#[derive(Clone)]
pub struct Keeper {
    /// Made when missing.
    pub dir: PathBuf,
    /// The same for every name of a folder, and different when another disk
    /// takes the place of the one it was on.
    pub identify: Arc<dyn Fn(&Path) -> String + Send + Sync>,
}

impl std::fmt::Debug for Keeper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keeper").field("dir", &self.dir).finish()
    }
}

/// An item that was the same on both sides. Sides are left, right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Common {
    pub paths: [PathBuf; 2],
    pub kind: NodeKind,
    /// Each side's own: they may differ a little.
    pub stamps: [Stamp; 2],
}

#[derive(Debug, Clone)]
pub struct Memory {
    file: PathBuf,
    folders: [String; 2],
    known: bool,
    items: Vec<Common>,
    index: [HashMap<PathBuf, usize>; 2],
}

/// The same in every version of the program, unlike the standard hashes.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

impl Memory {
    /// Reads the disk.
    pub(crate) fn load(keeper: &Keeper, roots: &[PathBuf; 2]) -> Memory {
        let folders = roots
            .each_ref()
            .map(|root| (keeper.identify)(root).replace(['\n', '\r', '\t'], " "));
        let mut sorted = folders.each_ref();
        sorted.sort();
        let name = format!("{:016x}.sync", fnv(&sorted.map(String::as_str).join("\n")));
        let mut memory = Memory {
            file: keeper.dir.join(name),
            folders,
            known: false,
            items: Vec::new(),
            index: Default::default(),
        };
        let items = fs::read_to_string(&memory.file)
            .ok()
            .and_then(|text| memory.parse(&text));
        if let Some(items) = items {
            memory.known = true;
            memory.set(items);
        }
        memory
    }

    fn parse(&self, text: &str) -> Option<Vec<Common>> {
        let mut lines = text.lines();
        if lines.next()? != FORMAT {
            return None;
        }
        let stored = [lines.next()?, lines.next()?];
        let [left, right] = self.folders.each_ref().map(String::as_str);
        let swapped = if stored == [left, right] {
            false
        } else if stored == [right, left] {
            true
        } else {
            return None;
        };
        let mut items = Vec::new();
        for line in lines.by_ref() {
            if let Some(count) = line.strip_prefix("end ") {
                // Otherwise something is missing.
                return (count.parse() == Ok(items.len())).then_some(items);
            }
            let mut item = read_item(line)?;
            if swapped {
                item.paths.swap(0, 1);
                item.stamps.swap(0, 1);
            }
            items.push(item);
        }
        None
    }

    fn set(&mut self, items: Vec<Common>) {
        for side in [0, 1] {
            let paths = items.iter().enumerate();
            self.index[side] = paths.map(|(i, c)| (c.paths[side].clone(), i)).collect();
        }
        self.items = items;
    }

    /// The same folders with other items.
    pub(crate) fn with(&self, items: Vec<Common>) -> Memory {
        let mut memory = Memory {
            file: self.file.clone(),
            folders: self.folders.clone(),
            known: true,
            items: Vec::new(),
            index: Default::default(),
        };
        memory.set(items);
        memory
    }

    /// Whether these folders were synchronized before.
    pub fn is_known(&self) -> bool {
        self.known
    }

    pub(crate) fn items(&self) -> &[Common] {
        &self.items
    }

    /// The item with this path below the root of `side`.
    pub(crate) fn find(&self, side: usize, path: &Path) -> Option<&Common> {
        self.items.get(*self.index[side].get(path)?)
    }

    /// Writes it in place of the old one, which stays if that fails.
    pub fn save(&self) -> io::Result<()> {
        if let Some(dir) = self.file.parent() {
            fs::create_dir_all(dir)?;
        }
        let new = self
            .file
            .with_extension(format!("{:x}.new", std::process::id()));
        let written = self.write(&new).and_then(|()| fs::rename(&new, &self.file));
        if written.is_err() {
            let _ = fs::remove_file(&new);
        }
        written
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let mut out = BufWriter::new(File::create(path)?);
        let [left, right] = &self.folders;
        writeln!(out, "{FORMAT}\n{left}\n{right}")?;
        let mut count = 0;
        for item in &self.items {
            if let Some(line) = item_line(item) {
                writeln!(out, "{line}")?;
                count += 1;
            }
        }
        writeln!(out, "end {count}")?;
        out.into_inner()?.sync_all()
    }
}

/// `None` for names that text cannot hold; they are then not known.
fn item_line(item: &Common) -> Option<String> {
    let kind = match item.kind {
        NodeKind::File => 'f',
        NodeKind::Folder => 'd',
        NodeKind::Link => 'l',
    };
    let mut line = kind.to_string();
    for stamp in &item.stamps {
        line.push_str(&format!("\t{}\t{}", stamp.size, time_text(stamp.modified)));
    }
    let [left, right] = item.paths.each_ref().map(|path| path.to_str());
    let (left, right) = (left?, right?);
    if [left, right].iter().any(|p| p.contains(['\t', '\n', '\r'])) {
        return None;
    }
    line.push_str(&format!("\t{left}"));
    if left != right {
        line.push_str(&format!("\t{right}"));
    }
    Some(line)
}

fn read_item(line: &str) -> Option<Common> {
    let mut fields = line.split('\t');
    let kind = match fields.next()? {
        "f" => NodeKind::File,
        "d" => NodeKind::Folder,
        "l" => NodeKind::Link,
        _ => return None,
    };
    let mut stamp = || {
        Some(Stamp {
            size: fields.next()?.parse().ok()?,
            modified: read_time(fields.next()?)?,
        })
    };
    let stamps = [stamp()?, stamp()?];
    let left = PathBuf::from(fields.next().filter(|path| !path.is_empty())?);
    let right = fields.next().map_or_else(|| left.clone(), PathBuf::from);
    Some(Common {
        paths: [left, right],
        kind,
        stamps,
    })
}

/// Nanoseconds since 1970, to compare exactly.
fn time_text(time: Option<SystemTime>) -> String {
    match time.map(|time| time.duration_since(UNIX_EPOCH)) {
        None => "?".to_owned(),
        Some(Ok(after)) => after.as_nanos().to_string(),
        Some(Err(before)) => format!("-{}", before.duration().as_nanos()),
    }
}

fn read_time(text: &str) -> Option<Option<SystemTime>> {
    if text == "?" {
        return Some(None);
    }
    let nanos = |text: &str| {
        let nanos: u128 = text.parse().ok()?;
        let seconds = u64::try_from(nanos / 1_000_000_000).ok()?;
        Some(Duration::new(seconds, (nanos % 1_000_000_000) as u32))
    };
    match text.strip_prefix('-') {
        Some(before) => UNIX_EPOCH.checked_sub(nanos(before)?).map(Some),
        None => UNIX_EPOCH.checked_add(nanos(text)?).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keeper(name: &str) -> Keeper {
        let id = std::process::id();
        let dir = crate::testing::temp_root().join(format!("ferrum-memory-{name}-{id}"));
        let _ = fs::remove_dir_all(&dir);
        Keeper {
            dir,
            identify: Arc::new(|path| path.display().to_string()),
        }
    }

    fn item(left: &str, right: &str) -> Common {
        Common {
            paths: [left.into(), right.into()],
            kind: NodeKind::File,
            stamps: [
                Stamp {
                    size: 5,
                    modified: Some(UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_700)),
                },
                Stamp {
                    size: 6,
                    modified: UNIX_EPOCH.checked_sub(Duration::new(9, 100)),
                },
            ],
        }
    }

    #[test]
    fn comes_back_as_it_was_also_with_the_sides_exchanged() {
        let keeper = keeper("round");
        let roots = [PathBuf::from("one"), PathBuf::from("two")];
        let empty = Memory::load(&keeper, &roots);
        assert!(!empty.is_known());
        let items = vec![item("a b", "a b"), item("sub/Case", "sub/CASE")];
        empty.with(items.clone()).save().unwrap();
        let again = Memory::load(&keeper, &roots);
        assert!(again.is_known());
        assert_eq!(again.items(), items);
        assert_eq!(again.find(1, Path::new("sub/CASE")), Some(&items[1]));
        assert_eq!(again.find(0, Path::new("sub/CASE")), None);
        let [one, two] = roots.clone();
        let swapped = Memory::load(&keeper, &[two, one]);
        let found = swapped.find(0, Path::new("sub/CASE")).unwrap();
        assert_eq!(found.stamps[0], items[1].stamps[1]);
        let other = Memory::load(&keeper, &["one".into(), "three".into()]);
        assert!(!other.is_known());
        let _ = fs::remove_dir_all(&keeper.dir);
    }

    #[test]
    fn a_damaged_memory_knows_nothing() {
        let keeper = keeper("damaged");
        let roots = [PathBuf::from("one"), PathBuf::from("two")];
        let memory = Memory::load(&keeper, &roots).with(vec![item("a", "a"), item("b", "b")]);
        memory.save().unwrap();
        let text = fs::read_to_string(&memory.file).unwrap();
        for end in 0..text.trim_end().len() {
            fs::write(&memory.file, &text[..end]).unwrap();
            assert!(!Memory::load(&keeper, &roots).is_known(), "{end}");
        }
        fs::write(&memory.file, text.replace("\ta\n", "\n")).unwrap();
        assert!(!Memory::load(&keeper, &roots).is_known());
        let _ = fs::remove_dir_all(&keeper.dir);
    }
}
