//! Multi-rename: from rules to proposed names, and whether they can be used.
//! Nothing here writes to the disk; `rename_job` does the renaming.
//!
//! A new name is made in three steps: the two masks, search and replace over
//! the whole name with its extension, then the change of case.
//!
//! Mask grammar:
//!
//! ```text
//! mask        = { text | "[[" | "]]" | "[" placeholder "]" }
//! placeholder = ( "N" | "E" | "P" ) [ range ]   name, extension, parent folder
//!             | "C" [ start ] [ "+" step ] [ ":" width ]   counter
//!             | "Y" | "M" | "D"                 modified: 2026, 01, 31
//! range       = from [ "-" [ to ] ]             characters, counted from 1
//! ```
//!
//! `[N2]` is the second character, `[N2-5]` the second to the fifth, `[N2-]`
//! all from the second on; positions past the end give nothing. Letters may
//! be small. Anything else in brackets, and a bracket without its partner,
//! is an error rather than text.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use regex::{NoExpand, Regex, RegexBuilder};

use crate::fileops::name_problem;
use crate::job::FileOps;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Case {
    #[default]
    Keep,
    Lower,
    Upper,
    /// `Holiday photo.jpg`
    First,
    /// `Holiday Photo.jpg`
    Words,
}

impl Case {
    pub const ALL: [Case; 5] = [
        Case::Keep,
        Case::Lower,
        Case::Upper,
        Case::First,
        Case::Words,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// Mask for the name.
    pub name: String,
    /// Mask for the extension, without the dot.
    pub extension: String,
    /// Nothing is replaced when empty.
    pub find: String,
    /// With `regex`, `$1` stands for the first group.
    pub replace: String,
    pub regex: bool,
    pub match_case: bool,
    pub case: Case,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            name: "[N]".to_owned(),
            extension: "[E]".to_owned(),
            find: String::new(),
            replace: String::new(),
            regex: false,
            match_case: false,
            case: Case::Keep,
        }
    }
}

/// Rules saved under a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preset {
    pub name: String,
    pub rules: Rules,
}

impl Preset {
    /// One line for the settings file: name, masks, find, replace and
    /// options, with tabs between.
    pub fn to_line(&self) -> String {
        let r = &self.rules;
        let clean = |text: &str| text.replace(['\t', '\r', '\n'], " ");
        let mut options = format!("case{}", r.case as usize);
        if r.regex {
            options.push_str(" regex");
        }
        if r.match_case {
            options.push_str(" match_case");
        }
        [
            clean(self.name.trim()),
            clean(&r.name),
            clean(&r.extension),
            clean(&r.find),
            clean(&r.replace),
            options,
        ]
        .join("\t")
    }

    pub fn parse(line: &str) -> Option<Preset> {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, mask, extension, find, replace, options] = fields[..] else {
            return None;
        };
        if name.trim().is_empty() {
            return None;
        }
        let has = |option: &str| options.split(' ').any(|o| o == option);
        let case = Case::ALL
            .into_iter()
            .find(|c| has(&format!("case{}", *c as usize)))?;
        Some(Preset {
            name: name.trim().to_owned(),
            rules: Rules {
                name: mask.to_owned(),
                extension: extension.to_owned(),
                find: find.to_owned(),
                replace: replace.to_owned(),
                regex: has("regex"),
                match_case: has("match_case"),
                case,
            },
        })
    }
}

/// An item to rename. Their order is that of the counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub path: PathBuf,
    pub is_folder: bool,
    pub modified: Option<SystemTime>,
}

impl Item {
    pub fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new(""))
    }

    /// `None` for a name that is not valid Unicode.
    pub fn name(&self) -> Option<&str> {
        self.path.file_name()?.to_str()
    }
}

/// Year, month and day of a time where the user is.
pub type LocalDate<'a> = &'a dyn Fn(SystemTime) -> Option<(i32, u32, u32)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    from: usize,
    to: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    Name(Range),
    Extension(Range),
    Parent(Range),
    Counter { start: u64, step: u64, width: usize },
    Year,
    Month,
    Day,
}

fn parse_mask(mask: &str) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut rest = mask;
    while let Some(c) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("[[") {
            text.push('[');
            rest = after;
        } else if let Some(after) = rest.strip_prefix("]]") {
            text.push(']');
            rest = after;
        } else if c == ']' {
            return Err("\"]\" without \"[\". Type ]] for a bracket".to_owned());
        } else if c == '[' {
            let Some((inside, after)) = rest[1..].split_once(']') else {
                return Err("\"[\" without \"]\". Type [[ for a bracket".to_owned());
            };
            if !text.is_empty() {
                parts.push(Part::Text(std::mem::take(&mut text)));
            }
            parts.push(
                placeholder(inside).ok_or_else(|| format!("[{inside}] is not a placeholder"))?,
            );
            rest = after;
        } else {
            text.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    if !text.is_empty() {
        parts.push(Part::Text(text));
    }
    Ok(parts)
}

fn placeholder(text: &str) -> Option<Part> {
    let kind = text.chars().next()?.to_ascii_uppercase();
    let rest = &text[text.chars().next()?.len_utf8()..];
    match kind {
        'N' => Some(Part::Name(range(rest)?)),
        'E' => Some(Part::Extension(range(rest)?)),
        'P' => Some(Part::Parent(range(rest)?)),
        'C' => {
            let (rest, width) = match rest.split_once(':') {
                Some((rest, width)) => (rest, number(width).filter(|w| (1..=20).contains(w))?),
                None => (rest, 1),
            };
            let (start, step) = match rest.split_once('+') {
                Some((start, step)) => (start, number(step)?),
                None => (rest, 1),
            };
            let start = if start.is_empty() { 1 } else { number(start)? };
            Some(Part::Counter {
                start,
                step,
                width: width as usize,
            })
        }
        'Y' if rest.is_empty() => Some(Part::Year),
        'M' if rest.is_empty() => Some(Part::Month),
        'D' if rest.is_empty() => Some(Part::Day),
        _ => None,
    }
}

fn number(text: &str) -> Option<u64> {
    text.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
    text.parse().ok()
}

fn range(text: &str) -> Option<Range> {
    if text.is_empty() {
        return Some(Range { from: 1, to: None });
    }
    let position = |text| number(text).filter(|&n| n > 0).map(|n| n as usize);
    let (from, to) = match text.split_once('-') {
        Some((from, "")) => (position(from)?, None),
        Some((from, to)) => (position(from)?, Some(position(to)?)),
        None => (position(text)?, Some(position(text)?)),
    };
    to.is_none_or(|to| to >= from).then_some(Range { from, to })
}

fn cut(text: &str, range: Range) -> String {
    let count = range.to.map_or(usize::MAX, |to| to - range.from + 1);
    text.chars().skip(range.from - 1).take(count).collect()
}

/// Name and extension; a folder's name is all name, as is `.gitignore`.
fn split(name: &str, is_folder: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if !is_folder && dot > 0 && dot + 1 < name.len() => {
            (&name[..dot], &name[dot + 1..])
        }
        _ => (name, ""),
    }
}

/// Rules ready for use.
#[derive(Debug)]
pub struct Renamer {
    name: Vec<Part>,
    extension: Vec<Part>,
    find: Option<Regex>,
    replace: String,
    expand: bool,
    case: Case,
}

impl Renamer {
    pub fn new(rules: &Rules) -> Result<Self, String> {
        let find = if rules.find.is_empty() {
            None
        } else {
            let pattern = if rules.regex {
                rules.find.clone()
            } else {
                regex::escape(&rules.find)
            };
            let built = RegexBuilder::new(&pattern)
                .case_insensitive(!rules.match_case)
                .build();
            Some(built.map_err(|error| {
                // The last line says what is wrong, the others where.
                let text = error.to_string();
                let reason = text.lines().last().unwrap_or_default();
                format!(
                    "Regular expression: {}",
                    reason.trim_start_matches("error: ")
                )
            })?)
        };
        Ok(Self {
            name: parse_mask(&rules.name).map_err(|e| format!("Name: {e}"))?,
            extension: parse_mask(&rules.extension).map_err(|e| format!("Extension: {e}"))?,
            find,
            replace: rules.replace.clone(),
            expand: rules.regex,
            case: rules.case,
        })
    }

    /// The new name for item number `index`, counted from 0.
    pub fn propose(&self, item: &Item, index: usize, date: LocalDate) -> Result<String, String> {
        let old = item
            .name()
            .ok_or("The present name has characters that are not valid")?;
        let (stem, extension) = split(old, item.is_folder);
        let fill = |parts: &[Part]| -> Result<String, String> {
            let day = || {
                item.modified
                    .and_then(date)
                    .ok_or_else(|| "No modified date".to_owned())
            };
            let mut text = String::new();
            for part in parts {
                match part {
                    Part::Text(t) => text.push_str(t),
                    Part::Name(range) => text.push_str(&cut(stem, *range)),
                    Part::Extension(range) => text.push_str(&cut(extension, *range)),
                    Part::Parent(range) => {
                        let parent = item
                            .folder()
                            .file_name()
                            .ok_or("There is no parent folder name")?;
                        text.push_str(&cut(&parent.to_string_lossy(), *range));
                    }
                    Part::Counter { start, step, width } => {
                        let value = (index as u64)
                            .checked_mul(*step)
                            .and_then(|n| n.checked_add(*start))
                            .ok_or("The counter is too large")?;
                        text.push_str(&format!("{value:0width$}"));
                    }
                    Part::Year => text.push_str(&format!("{:04}", day()?.0)),
                    Part::Month => text.push_str(&format!("{:02}", day()?.1)),
                    Part::Day => text.push_str(&format!("{:02}", day()?.2)),
                }
            }
            Ok(text)
        };
        let mut new = fill(&self.name)?;
        let new_extension = fill(&self.extension)?;
        if !new_extension.is_empty() {
            new.push('.');
            new.push_str(&new_extension);
        }
        if let Some(find) = &self.find {
            new = if self.expand {
                find.replace_all(&new, self.replace.as_str()).into_owned()
            } else {
                find.replace_all(&new, NoExpand(&self.replace)).into_owned()
            };
        }
        Ok(change_case(&new, item.is_folder, self.case))
    }
}

fn change_case(name: &str, is_folder: bool, case: Case) -> String {
    let words = match case {
        Case::Keep => return name.to_owned(),
        Case::Lower => return name.to_lowercase(),
        Case::Upper => return name.to_uppercase(),
        Case::First => false,
        Case::Words => true,
    };
    let (stem, extension) = split(name, is_folder);
    let mut new = String::with_capacity(name.len());
    let mut start = true;
    for c in stem.chars() {
        // An apostrophe is inside a word: "Don't".
        let inside = c.is_alphanumeric() || c == '\'' || c == '\u{2019}';
        if start && c.is_alphanumeric() {
            new.extend(c.to_uppercase());
            start = false;
        } else {
            new.extend(c.to_lowercase());
            start |= words && !inside;
        }
    }
    if name.len() > stem.len() {
        new.push('.');
        new.push_str(&extension.to_lowercase());
    }
    new
}

/// What is in one folder that holds items to rename.
#[derive(Debug, Clone, Default)]
pub struct FolderState {
    /// Whether `a` and `A` are two names there.
    pub case_sensitive: bool,
    names: HashSet<String>,
    error: Option<String>,
}

pub type Folders = HashMap<PathBuf, FolderState>;

/// A name as the folder compares it.
fn key(name: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        name.to_owned()
    } else {
        name.to_lowercase()
    }
}

/// Reads the folders of `items`. Slow on a network, so not for the UI thread.
pub fn read_folders(ops: &dyn FileOps, items: &[Item]) -> Folders {
    let mut folders = Folders::new();
    for item in items {
        let folder = item.folder();
        if folders.contains_key(folder) {
            continue;
        }
        let mut state = FolderState {
            case_sensitive: ops.case_sensitive(folder),
            ..FolderState::default()
        };
        let listed = ops.enumerate(folder, &mut |entry| {
            let name = entry.name().to_string_lossy();
            state.names.insert(key(&name, state.case_sensitive));
            ControlFlow::Continue(())
        });
        state.error = listed.err().map(|e| e.to_string());
        folders.insert(folder.to_path_buf(), state);
    }
    folders
}

/// What the preview says about one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// The name stays.
    Same,
    Ready,
    /// The folder has not been read yet.
    Waiting,
    Problem(String),
}

/// Checks every proposed name against the others and against what is in the
/// folders. Items are renamed together, so a name that one of them gives up
/// is free for another.
pub fn check(
    items: &[Item],
    names: &[Result<String, String>],
    folders: Option<&Folders>,
) -> Vec<Check> {
    let state = |item: &Item| folders.and_then(|f| f.get(item.folder()));
    let sensitive = |item: &Item| state(item).is_some_and(|s| s.case_sensitive);
    let present: HashSet<(&Path, String)> = items
        .iter()
        .filter_map(|item| Some((item.folder(), key(item.name()?, sensitive(item)))))
        .collect();
    let mut wanted: HashMap<(&Path, String), usize> = HashMap::new();
    for (item, name) in items.iter().zip(names) {
        // An item whose name cannot be made keeps the one it has.
        if let Some(name) = name.as_deref().ok().or(item.name()) {
            *wanted
                .entry((item.folder(), key(name, sensitive(item))))
                .or_default() += 1;
        }
    }
    items
        .iter()
        .zip(names)
        .map(|(item, name)| {
            let problem = |text: &str| Check::Problem(text.to_owned());
            let name = match name {
                Ok(name) => name,
                Err(error) => return Check::Problem(error.clone()),
            };
            if item.name() == Some(name) {
                return Check::Same;
            }
            if name.trim().is_empty() {
                return problem("The name would be empty");
            }
            if name.contains(['\\', '/']) {
                return problem("A name cannot contain \\ or /");
            }
            if let Some(text) = name_problem(name) {
                return Check::Problem(text);
            }
            if name.encode_utf16().count() > 255 {
                return problem("The name would be longer than 255 characters");
            }
            let wanted_key = (item.folder(), key(name, sensitive(item)));
            if wanted.get(&wanted_key).is_some_and(|&n| n > 1) {
                return problem("Another item in the list gets this name");
            }
            let Some(state) = state(item) else {
                return Check::Waiting;
            };
            if let Some(error) = &state.error {
                return Check::Problem(format!("Its folder cannot be read: {error}"));
            }
            let own = item.name().map(|n| key(n, state.case_sensitive));
            if own.is_none_or(|own| !state.names.contains(&own)) {
                return problem("It is not there any more");
            }
            if state.names.contains(&wanted_key.1) && !present.contains(&wanted_key) {
                return problem("This name is already used in the folder");
            }
            Check::Ready
        })
        .collect()
}

/// One rename on the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    /// Index of the item.
    pub item: usize,
    pub from: PathBuf,
    pub to: PathBuf,
}

/// Renames in an order in which every name is free when it is needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub moves: Vec<Move>,
    /// The names go round, so the first item waits under a temporary name
    /// meanwhile. All of these moves are done, or none.
    pub cycle: bool,
}

/// Orders the renames of the items whose name changes. All must be `Ready`.
pub fn order(
    items: &[Item],
    names: &[String],
    folders: &Folders,
    temporary: impl Fn(usize) -> String,
) -> Vec<Group> {
    let place = |item: &Item, name: &str| {
        let sensitive = folders.get(item.folder()).is_some_and(|s| s.case_sensitive);
        (item.folder().to_path_buf(), key(name, sensitive))
    };
    let changed: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].name() != Some(&names[i]))
        .collect();
    let holder: HashMap<_, usize> = changed
        .iter()
        .filter_map(|&i| Some((place(&items[i], items[i].name()?), i)))
        .collect();
    // Who gets the name that an item gives up.
    let mut next: HashMap<usize, usize> = HashMap::new();
    let mut waits: HashSet<usize> = HashSet::new();
    for &i in &changed {
        if let Some(&other) = holder.get(&place(&items[i], &names[i]))
            && other != i
        {
            next.insert(other, i);
            waits.insert(i);
        }
    }
    let to_new = |i: usize| Move {
        item: i,
        from: items[i].path.clone(),
        to: items[i].path.with_file_name(&names[i]),
    };
    let mut done = HashSet::new();
    let mut groups = Vec::new();
    for &first in changed.iter().filter(|i| !waits.contains(i)) {
        let chain = std::iter::successors(Some(first), |i| next.get(i).copied());
        let moves: Vec<Move> = chain.map(to_new).collect();
        done.extend(moves.iter().map(|m| m.item));
        groups.push(Group {
            moves,
            cycle: false,
        });
    }
    for &first in &changed {
        if done.contains(&first) {
            continue;
        }
        let aside = items[first].path.with_file_name(temporary(first));
        let mut moves = vec![Move {
            item: first,
            from: items[first].path.clone(),
            to: aside.clone(),
        }];
        done.insert(first);
        let mut i = first;
        while let Some(&following) = next.get(&i)
            && done.insert(following)
        {
            moves.push(to_new(following));
            i = following;
        }
        moves.push(Move {
            from: aside,
            ..to_new(first)
        });
        groups.push(Group { moves, cycle: true });
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str) -> Item {
        Item {
            path: path.into(),
            is_folder: false,
            modified: Some(SystemTime::UNIX_EPOCH),
        }
    }

    fn new_name(rules: &Rules, path: &str, index: usize) -> Result<String, String> {
        Renamer::new(rules)?.propose(&item(path), index, &|_| Some((2026, 1, 9)))
    }

    fn masks(name: &str, extension: &str) -> Rules {
        Rules {
            name: name.into(),
            extension: extension.into(),
            ..Rules::default()
        }
    }

    #[test]
    fn masks_fill_in_names_counters_and_dates() {
        let cases = [
            ("[N]", "[E]", "abcdef.txt"),
            ("[n2-5]", "[E]", "bcde.txt"),
            ("[N2]_[N5-]", "[E]", "b_ef.txt"),
            ("[N9]x[N5-99]", "", "xef"),
            ("[P]-[P1-2]", "[E1]", "docs-do.t"),
            ("[C]", "[E]", "3.txt"),
            ("[C:3]", "[E]", "003.txt"),
            ("[C10+5:3]", "[E]", "020.txt"),
            ("[C10]", "[E]", "12.txt"),
            ("[C+2]", "[E]", "5.txt"),
            ("[C0]", "[E]", "2.txt"),
            ("[Y]-[M]-[D]", "bak", "2026-01-09.bak"),
            ("[[[N]]]", "[E]", "[abcdef].txt"),
        ];
        for (name, extension, expected) in cases {
            let made = new_name(&masks(name, extension), "/docs/abcdef.txt", 2);
            assert_eq!(made.as_deref(), Ok(expected), "{name}");
        }
        assert_eq!(
            new_name(&masks("[N2-3]", "[E]"), "/d/\u{e4}\u{f6}\u{fc}", 0).as_deref(),
            Ok("\u{f6}\u{fc}")
        );
        assert_eq!(
            new_name(&masks("[N]x", "[E]"), "/d/.gitignore", 0).as_deref(),
            Ok(".gitignorex")
        );
        let folder = Item {
            is_folder: true,
            ..item("/d/v1.2")
        };
        let renamer = Renamer::new(&masks("[N]x", "[E]")).unwrap();
        assert_eq!(
            renamer.propose(&folder, 0, &|_| None).as_deref(),
            Ok("v1.2x")
        );
    }

    #[test]
    fn malformed_masks_are_errors() {
        for mask in [
            "[X]",
            "[]",
            "[N",
            "N]",
            "[N0]",
            "[N5-2]",
            "[N-2]",
            "[Nx]",
            "[C:0]",
            "[C:]",
            "[C+]",
            "[C1+2+3]",
            "[C-1]",
            "[C:99]",
            "[Y4]",
            "[N 2]",
            "[C\u{663}]",
        ] {
            assert!(new_name(&masks(mask, "[E]"), "/d/a", 0).is_err(), "{mask}");
        }
        let undated = Item {
            modified: None,
            ..item("/d/a")
        };
        let renamer = Renamer::new(&masks("[Y]", "")).unwrap();
        assert!(renamer.propose(&undated, 0, &|_| None).is_err());
        let huge = masks("[C18446744073709551615]", "");
        assert!(new_name(&huge, "/d/a", 0).is_ok());
        assert!(new_name(&huge, "/d/a", 1).is_err());
    }

    #[test]
    fn replaces_text_and_patterns_and_changes_case() {
        let rules = |find: &str, replace: &str, regex, match_case| Rules {
            find: find.into(),
            replace: replace.into(),
            regex,
            match_case,
            ..Rules::default()
        };
        let made = |rules: &Rules, name: &str| new_name(rules, &format!("/d/{name}"), 0).unwrap();
        assert_eq!(
            made(&rules("IMG", "p", false, false), "img_Img.jpg"),
            "p_p.jpg"
        );
        assert_eq!(
            made(&rules("IMG", "p", false, true), "img_IMG.jpg"),
            "img_p.jpg"
        );
        assert_eq!(made(&rules("(.)", "$1", false, false), "a(.)b"), "a$1b");
        assert_eq!(
            made(&rules(r"(\d+)-(\d+)", "$2-$1", true, true), "1-22.txt"),
            "22-1.txt"
        );
        assert_eq!(
            made(&rules("\u{416}", "x", false, false), "\u{436}\u{416}"),
            "xx"
        );
        assert!(new_name(&rules("(", "", true, false), "/d/a", 0).is_err());
        let case = |case, name: &str| {
            made(
                &Rules {
                    case,
                    ..Rules::default()
                },
                name,
            )
        };
        assert_eq!(case(Case::Lower, "A b.TXT"), "a b.txt");
        assert_eq!(case(Case::Upper, "A b.txt"), "A B.TXT");
        assert_eq!(
            case(Case::First, "01 hOLIDAY pics.JPG"),
            "01 holiday pics.jpg"
        );
        assert_eq!(case(Case::First, "hOLIDAY pics.JPG"), "Holiday pics.jpg");
        assert_eq!(
            case(Case::Words, "don't STOP_me-now.JPG"),
            "Don't Stop_Me-Now.jpg"
        );
    }

    #[test]
    fn presets_survive_the_settings_file() {
        let preset = Preset {
            name: "Photos, by date".into(),
            rules: Rules {
                name: "[Y]-[C:3]".into(),
                extension: String::new(),
                find: r"\s+|=".into(),
                replace: " ".into(),
                regex: true,
                match_case: true,
                case: Case::Words,
            },
        };
        assert_eq!(Preset::parse(&preset.to_line()), Some(preset));
        for bad in ["", "x", "\t[N]\t[E]\t\t\tcase0", "a\t[N]\t[E]\t\t\tcase9"] {
            assert_eq!(Preset::parse(bad), None, "{bad}");
        }
    }

    fn state(names: &[&str], case_sensitive: bool) -> FolderState {
        FolderState {
            case_sensitive,
            names: names.iter().map(|n| key(n, case_sensitive)).collect(),
            error: None,
        }
    }

    fn checks(old: &[&str], new: &[&str], folders: &Folders) -> Vec<Check> {
        let items: Vec<Item> = old.iter().map(|p| item(p)).collect();
        let names: Vec<_> = new.iter().map(|n| Ok((*n).to_owned())).collect();
        check(&items, &names, Some(folders))
    }

    #[test]
    fn names_are_checked_per_folder_and_together() {
        let ready = |checks: Vec<Check>| -> String {
            checks
                .iter()
                .map(|c| match c {
                    Check::Ready => '+',
                    Check::Same => '=',
                    Check::Waiting => '?',
                    Check::Problem(_) => '!',
                })
                .collect()
        };
        let folders = Folders::from([
            ("/a".into(), state(&["x", "y", "z", "Other"], false)),
            ("/b".into(), state(&["x", "y"], false)),
            ("/s".into(), state(&["x", "X", "y"], true)),
        ]);
        let ok = |old: &[&str], new: &[&str]| ready(checks(old, new, &folders));
        // A swap, and one name in two folders.
        assert_eq!(ok(&["/a/x", "/a/y", "/b/x"], &["y", "x", "q"]), "+++");
        assert_eq!(ok(&["/a/x", "/b/x"], &["q", "q"]), "++");
        assert_eq!(ok(&["/a/x", "/a/y"], &["q", "Q"]), "!!");
        assert_eq!(ok(&["/a/x"], &["OTHER"]), "!");
        assert_eq!(ok(&["/a/x"], &["X"]), "+", "only the case");
        // One that stays keeps its name from the others.
        assert_eq!(ok(&["/a/x", "/a/y"], &["y", "y"]), "!=");
        assert_eq!(ok(&["/a/gone"], &["q"]), "!");
        assert_eq!(ok(&["/s/x"], &["X"]), "!", "another file there");
        assert_eq!(ok(&["/s/x", "/s/X"], &["X", "x"]), "++");
        assert_eq!(ok(&["/s/y"], &["Y"]), "+");
        assert_eq!(ok(&["/a/x", "/a/y"], &["q", "Q"]), "!!");
        assert_eq!(ok(&["/s/x", "/s/y"], &["q", "Q"]), "++");
        for bad in [
            "", " ", "a.", "a ", "con", "NUL.txt", "a/b", "a\\b", "a:b", "a?",
        ] {
            assert_eq!(ok(&["/a/x"], &[bad]), "!", "{bad:?}");
        }
        assert_eq!(ok(&["/a/x"], &[&"l".repeat(256)]), "!");
        assert_eq!(ok(&["/unread/x"], &["q"]), "?");
    }

    #[test]
    fn every_name_is_free_when_its_turn_comes() {
        let folders = Folders::from([("/a".into(), state(&["1", "2", "3", "4", "5", "6"], false))]);
        let run = |old: &[&str], new: &[&str]| {
            let items: Vec<Item> = old.iter().map(|n| item(&format!("/a/{n}"))).collect();
            let names: Vec<String> = new.iter().map(|n| (*n).to_owned()).collect();
            let groups = order(&items, &names, &folders, |i| format!("tmp{i}"));
            let mut disk: HashMap<String, String> = old
                .iter()
                .map(|n| (n.to_lowercase(), (*n).to_owned()))
                .collect();
            for m in groups.iter().flat_map(|g| &g.moves) {
                let part = |p: &Path| p.file_name().unwrap().to_str().unwrap().to_lowercase();
                let file = disk.remove(&part(&m.from)).expect("source");
                assert!(disk.insert(part(&m.to), file).is_none(), "{m:?}");
            }
            for (old, new) in old.iter().zip(new) {
                assert_eq!(disk[&new.to_lowercase()], *old);
            }
            groups
                .iter()
                .map(|g| (g.moves.len(), g.cycle))
                .collect::<Vec<_>>()
        };
        assert_eq!(run(&["1", "2", "3"], &["2", "3", "4"]), [(3, false)]);
        assert_eq!(run(&["1", "2"], &["2", "1"]), [(3, true)]);
        assert_eq!(run(&["1", "2", "3"], &["2", "3", "1"]), [(4, true)]);
        assert_eq!(run(&["a", "2"], &["A", "2"]), [(1, false)]);
        assert_eq!(
            run(&["1", "2", "3", "4", "5"], &["2", "1", "x", "5", "3"]),
            [(3, false), (3, true)]
        );
    }
}
