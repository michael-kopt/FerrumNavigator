//! File name masks, as used for marking by mask and the quick filter.
//!
//! Syntax (Total Commander conventions):
//! - Patterns are separated by `;`, for example `*.rs;*.toml`.
//! - `*` matches any run of characters, `?` exactly one.
//! - `*.*` matches every name, with or without a dot (Windows convention).
//! - Patterns after `|` exclude: `*.*|*.bak` is everything but backups.
//! - A pattern ending in `\` or `/` applies to folders only; other patterns
//!   apply to files only. `*\` therefore selects every folder.
//!
//! Matching is case-insensitive.

use std::collections::HashSet;
use std::sync::Arc;

use crate::panel::entry::Entry;
use crate::panel::icon_kind::is_runnable;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pattern {
    /// Case-folded pattern characters.
    chars: Vec<char>,
    folders: bool,
}

impl Pattern {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (body, folders) = match text.strip_suffix(['\\', '/']) {
            Some(body) => (body, true),
            None => (text, false),
        };
        if body.is_empty() && !folders {
            return None;
        }
        let body = if body.is_empty() || body == "*.*" {
            "*"
        } else {
            body
        };
        Some(Self {
            chars: body.to_lowercase().chars().collect(),
            folders,
        })
    }

    fn matches(&self, name: &[char], is_dir: bool) -> bool {
        self.folders == is_dir && wildcard(&self.chars, name)
    }
}

/// A parsed mask. Empty masks match nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mask {
    include: Vec<Pattern>,
    exclude: Vec<Pattern>,
}

impl Mask {
    pub fn parse(text: &str) -> Self {
        let (include, exclude) = text.split_once('|').unwrap_or((text, ""));
        let patterns = |part: &str| part.split(';').filter_map(Pattern::parse).collect();
        Self {
            include: patterns(include),
            exclude: patterns(exclude),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.include.is_empty()
    }

    /// For lists of files with their folders: whether an item stays. Files
    /// must match an include pattern, if there are any; folders only must
    /// not be excluded.
    pub fn keeps(&self, name: &str, is_dir: bool) -> bool {
        let name: Vec<char> = name.to_lowercase().chars().collect();
        let mut files = self.include.iter().filter(|p| !p.folders).peekable();
        (is_dir || files.peek().is_none() || files.any(|p| p.matches(&name, false)))
            && !self.exclude.iter().any(|p| p.matches(&name, is_dir))
    }

    /// Whether [`Mask::keeps`] takes only files with certain names.
    pub fn limits_files(&self) -> bool {
        let mut files = self.include.iter().filter(|p| !p.folders).peekable();
        files.peek().is_some() && !files.any(|p| p.chars == ['*'])
    }

    /// Whether any include pattern names folders (ends in `\`).
    pub fn has_folder_patterns(&self) -> bool {
        self.include.iter().any(|p| p.folders)
    }

    /// Whether `name` (of a folder when `is_dir`) is selected by the mask.
    pub fn matches_name(&self, name: &str, is_dir: bool) -> bool {
        let name: Vec<char> = name.to_lowercase().chars().collect();
        self.include.iter().any(|p| p.matches(&name, is_dir))
            && !self.exclude.iter().any(|p| p.matches(&name, is_dir))
    }

    pub fn matches(&self, entry: &Entry) -> bool {
        self.matches_name(entry.sort_key(), entry.is_dir())
    }
}

/// Which entries a panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    text: String,
    kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    /// The quick filter: names containing the text, or matching it as a mask
    /// when it has wildcards. Applies to files and folders alike.
    Names(Vec<char>),
    /// Folders, and files that can be run.
    Programs,
    /// Those with these keys ([`Entry::key`]).
    Only(Arc<HashSet<String>>),
    /// All but those.
    Except(Arc<HashSet<String>>),
}

impl Filter {
    /// `None` for empty text: no filter.
    pub fn new(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let folded = text.to_lowercase();
        let pattern = if folded.contains(['*', '?']) {
            folded
        } else {
            format!("*{folded}*")
        };
        Some(Self {
            text: text.to_owned(),
            kind: Kind::Names(pattern.chars().collect()),
        })
    }

    pub fn programs() -> Self {
        Self {
            text: "Only programs".to_owned(),
            kind: Kind::Programs,
        }
    }

    pub fn only(keys: HashSet<String>) -> Self {
        Self {
            text: "Only what was marked".to_owned(),
            kind: Kind::Only(Arc::new(keys)),
        }
    }

    /// Hides what a comparison found to be the same.
    pub fn except_same(keys: HashSet<String>) -> Self {
        Self {
            text: "The same files are hidden".to_owned(),
            kind: Kind::Except(Arc::new(keys)),
        }
    }

    /// What was typed, or in words what it shows.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_typed(&self) -> bool {
        matches!(self.kind, Kind::Names(_))
    }

    pub fn is_programs(&self) -> bool {
        self.kind == Kind::Programs
    }

    pub fn hides_same(&self) -> bool {
        matches!(self.kind, Kind::Except(_))
    }

    /// Lets more items through a fixed list, such as one with a new name.
    pub(crate) fn also_show(&mut self, new: impl Fn(&HashSet<String>) -> Vec<String>) {
        if let Kind::Only(keys) = &mut self.kind {
            let new = new(keys);
            Arc::make_mut(keys).extend(new);
        }
    }

    pub fn is_only(&self) -> bool {
        matches!(self.kind, Kind::Only(_))
    }

    pub fn matches(&self, entry: &Entry) -> bool {
        match &self.kind {
            Kind::Names(pattern) => {
                let name: Vec<char> = entry.sort_key().chars().collect();
                wildcard(pattern, &name)
            }
            Kind::Programs => entry.is_dir() || is_runnable(entry.sort_ext()),
            Kind::Only(keys) => keys.contains(&*entry.key()),
            Kind::Except(keys) => !keys.contains(&*entry.key()),
        }
    }
}

/// Wildcard match with `*` and `?`. Linear-time backtracking on the last
/// star, so pathological patterns cannot blow up.
fn wildcard(pattern: &[char], name: &[char]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    p = sp + 1;
                    n = sn + 1;
                    star = Some((sp, sn + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_match_whole_names() {
        let w = |p: &str, n: &str| {
            wildcard(
                &p.chars().collect::<Vec<_>>(),
                &n.chars().collect::<Vec<_>>(),
            )
        };
        assert!(w("*.rs", "main.rs"));
        assert!(!w("*.rs", "main.rsx"));
        assert!(w("a?c", "abc"));
        assert!(!w("a?c", "ac"));
        assert!(w("*a*b*", "xxaxxbxx"));
        assert!(w("*", ""));
        assert!(!w("", "x"));
        assert!(w("*.tar.gz", "backup.tar.gz"));
    }

    #[test]
    fn filters_show_programs_or_a_fixed_list() {
        use crate::panel::entry::{Attributes, EntryKind};
        let entry =
            |name: &str, kind| Entry::new(name.into(), kind, 0, None, Attributes::default());
        let all = [
            entry("Tools", EntryKind::Directory),
            entry("Run.EXE", EntryKind::File),
            entry("a.txt", EntryKind::File),
        ];
        let shown = |filter: &Filter| all.each_ref().map(|entry| filter.matches(entry));
        assert_eq!(shown(&Filter::programs()), [true, true, false]);
        let keys = || HashSet::from(["a.txt".to_owned()]);
        let mut only = Filter::only(keys());
        assert_eq!(shown(&only), [false, false, true]);
        only.also_show(|_| vec!["run.exe".to_owned()]);
        assert_eq!(shown(&only), [false, true, true]);
        assert_eq!(shown(&Filter::except_same(keys())), [true, true, false]);
        assert!(!only.is_typed() && Filter::new("a").unwrap().is_typed());
    }

    #[test]
    fn masks_apply_to_files_unless_they_end_in_a_slash() {
        let mask = Mask::parse("*.rs;*.TOML");
        assert!(mask.matches_name("Main.RS", false));
        assert!(mask.matches_name("cargo.toml", false));
        assert!(
            !mask.matches_name("src.rs", true),
            "folders need a trailing slash"
        );
        assert!(!mask.matches_name("readme.md", false));

        let folders = Mask::parse("*\\");
        assert!(folders.matches_name("src", true));
        assert!(!folders.matches_name("main.rs", false));
    }

    #[test]
    fn star_dot_star_matches_names_without_a_dot() {
        let mask = Mask::parse("*.*");
        assert!(mask.matches_name("Makefile", false));
        assert!(mask.matches_name("a.b", false));
    }

    #[test]
    fn exclusions_follow_the_bar() {
        let mask = Mask::parse("*.*|*.bak;~*");
        assert!(mask.matches_name("notes.txt", false));
        assert!(!mask.matches_name("notes.bak", false));
        assert!(!mask.matches_name("~lock.txt", false));
        assert!(Mask::parse("").is_empty());
        assert!(Mask::parse(" ; ").is_empty());
    }

    #[test]
    fn keeps_leaves_folders_in_unless_they_are_excluded() {
        let mask = Mask::parse("*.txt|old*;.git\\");
        assert!(mask.keeps("a.TXT", false) && !mask.keeps("a.rs", false));
        assert!(!mask.keeps("old.txt", false) && mask.keeps("old", true));
        assert!(mask.keeps("src", true) && !mask.keeps(".git", true));
        assert!(mask.limits_files());
        for all in ["", "|*.bak", "*.*", "*.txt;*"] {
            let mask = Mask::parse(all);
            assert!(mask.keeps("x", false) && !mask.limits_files(), "{all}");
        }
    }

    #[test]
    fn filter_is_a_substring_unless_it_has_wildcards() {
        let entry = |name: &str| {
            Entry::new(
                name.into(),
                crate::panel::entry::EntryKind::File,
                0,
                None,
                crate::panel::entry::Attributes::default(),
            )
        };
        let filter = Filter::new("PORT").unwrap();
        assert!(filter.matches(&entry("Report.pdf")));
        assert!(!filter.matches(&entry("notes.txt")));
        let mask = Filter::new("*.pdf").unwrap();
        assert!(mask.matches(&entry("report.PDF")));
        assert!(!mask.matches(&entry("pdf.txt")));
        assert!(Filter::new("").is_none());
    }
}
