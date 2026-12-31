//! Multi-rename: from rules to proposed names, and whether they can be used.
//! Nothing here writes to the disk; `rename_job` does the renaming.
//!
//! A new name is made in three steps: the two masks, search and replace,
//! then the change of case. The masks are those of Total Commander:
//!
//! ```text
//! mask        = { text | "[[" | "]]" | "[[]" | "[]]" | "[" placeholder "]" }
//! placeholder = ( "N" | "E" | "A" | "P" | "G" ) [ range ]
//!                              name, extension, both, parent folder, its parent
//!             | range          of the whole path
//!             | "C" [ start ] [ "+" step ] [ ":" digits ]   counter
//!             | "S"            size in bytes
//!             | "d" | "t"      date and time as Windows shows them
//!             | { "Y" | "y" | "M" | "D" | "h" | "m" | "s" }   2026 26 01 31 ...
//!             | "U" | "L" | "F" | "f" | "n"   case of all that follows
//!             | "%" name "%"   environment variable
//! range       = position [ "-" [ position ] | "," count ]
//! position    = number         characters, counted from 1
//!             | "-" number     counted from the end
//! ```
//!
//! `[N2]` is the second character, `[N2-5]` the second to the fifth, `[N2-]`
//! all from the second on, `[N2,5]` five from the second on and `[N-3-]` the
//! last three; positions past the end give nothing. Anything else in
//! brackets, and a bracket without its partner, is an error rather than text.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::remote::device::Shown;
use regex::{Captures, NoExpand, Regex, RegexBuilder};

use crate::jobs::fileops::name_problem;
use crate::jobs::job::FileOps;
use crate::jobs::plan::Stamp;
use crate::jobs::rename_job::Known;
use crate::remote::device;
use crate::remote::servers;
use crate::tuning;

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
    /// `Photos of the Holiday.jpg`
    Titles,
}

impl Case {
    pub const ALL: [Case; 6] = [
        Case::Keep,
        Case::Lower,
        Case::Upper,
        Case::First,
        Case::Words,
        Case::Titles,
    ];
}

/// What `[C]` counts with where it does not say so itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counter {
    pub start: u64,
    pub step: u64,
    /// At least this many, 1 to [`Counter::MOST_DIGITS`].
    pub digits: usize,
}

impl Counter {
    pub const MOST_DIGITS: usize = 20;
}

impl Default for Counter {
    fn default() -> Self {
        Self {
            start: 1,
            step: 1,
            digits: 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// Mask for the name.
    pub name: String,
    /// Mask for the extension, without the dot.
    pub extension: String,
    /// Nothing is replaced when empty. Without `regex` several texts can
    /// stand between `|`, each with its replacement in `replace`.
    pub find: String,
    /// With `regex`, `$1` stands for the first group.
    pub replace: String,
    pub regex: bool,
    pub match_case: bool,
    /// Only the first place found.
    pub once: bool,
    /// The extension stays as its mask made it.
    pub name_only: bool,
    /// With `regex`: `replace` is all of the new name, where it was found.
    pub substitute: bool,
    pub case: Case,
    pub counter: Counter,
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
            once: false,
            name_only: false,
            substitute: false,
            case: Case::Keep,
            counter: Counter::default(),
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
        for (on, name) in [
            (r.regex, "regex"),
            (r.match_case, "match_case"),
            (r.once, "once"),
            (r.name_only, "name_only"),
            (r.substitute, "substitute"),
        ] {
            if on {
                options.push(' ');
                options.push_str(name);
            }
        }
        if r.counter != Counter::default() {
            let Counter {
                start,
                step,
                digits,
            } = r.counter;
            options.push_str(&format!(" counter={start}+{step}:{digits}"));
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
        let counter = options
            .split(' ')
            .find_map(|o| counter(o.strip_prefix("counter=")?, Counter::default()));
        Some(Preset {
            name: name.trim().to_owned(),
            rules: Rules {
                name: mask.to_owned(),
                extension: extension.to_owned(),
                find: find.to_owned(),
                replace: replace.to_owned(),
                regex: has("regex"),
                match_case: has("match_case"),
                once: has("once"),
                name_only: has("name_only"),
                substitute: has("substitute"),
                case,
                counter: counter.unwrap_or_default(),
            },
        })
    }
}

/// An item to rename. Their order is that of the counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub path: PathBuf,
    pub is_folder: bool,
    pub size: u64,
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

    /// A new name as it is in paths: servers allow more than Windows does,
    /// some of which has to be written in another way here.
    pub fn new_name(&self, typed: String) -> Result<String, String> {
        // That is for `check` to say.
        if !device::abilities(&self.path).like_unix || typed.trim().is_empty() {
            return Ok(typed);
        }
        if matches!(&*typed, "." | "..") {
            return Err(format!("\"{typed}\" cannot be the name of an item"));
        }
        servers::typed_name(&typed)
    }

    /// A name of this item, or a new one, as people read and type it.
    pub fn readable(&self, name: &str) -> String {
        match device::abilities(&self.path).like_unix {
            true => servers::as_typed(name),
            false => name.to_owned(),
        }
    }

    /// The name in its two parts, for showing.
    pub fn parts(&self) -> (String, String) {
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        let name = self.readable(&name);
        let (stem, extension) = split(&name, self.is_folder);
        (stem.to_owned(), extension.to_owned())
    }

    /// The text a [`Field`] stands for.
    pub fn field(&self, field: Field) -> String {
        let folder = |path: Option<&Path>| {
            let name = path.and_then(Path::file_name).unwrap_or_default();
            self.readable(&name.to_string_lossy())
        };
        match field {
            Field::Name => self.parts().0,
            Field::Extension => self.parts().1,
            Field::Both => folder(Some(&self.path)),
            Field::Parent => folder(Some(self.folder())),
            Field::Grandparent => folder(self.folder().parent()),
            Field::Path => self.path.shown(),
        }
    }
}

/// How the user's part of the world tells the time.
#[derive(Clone, Copy)]
pub struct Clock<'a> {
    /// Year, month, day, hour, minute and second.
    pub parts: &'a dyn Fn(SystemTime) -> Option<[u16; 6]>,
    /// Date and time in the format of the country.
    pub date: &'a dyn Fn(SystemTime) -> Option<String>,
    pub time: &'a dyn Fn(SystemTime) -> Option<String>,
}

impl std::fmt::Debug for Clock<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clock").finish_non_exhaustive()
    }
}

/// Something of an item of which a range can be taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Extension,
    /// Name and extension.
    Both,
    Parent,
    Grandparent,
    /// Everything, from the drive on.
    Path,
}

impl Field {
    /// What stands before the range in a placeholder.
    pub fn letter(self) -> &'static str {
        match self {
            Field::Name => "N",
            Field::Extension => "E",
            Field::Both => "A",
            Field::Parent => "P",
            Field::Grandparent => "G",
            Field::Path => "",
        }
    }
}

/// Characters counted from 1, or from the end with -1 for the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    from: i64,
    to: To,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum To {
    /// Only the character `from`.
    Same,
    End,
    At(i64),
    Count(usize),
}

const ALL: Range = Range {
    from: 1,
    to: To::End,
};

/// The range of characters `from..to` (counted from 0) in a text of `len`,
/// as it is written in a placeholder. `None` when it is empty.
pub fn range_text(
    from: usize,
    to: usize,
    len: usize,
    first_from_end: bool,
    last_from_end: bool,
    with_length: bool,
) -> Option<String> {
    if from >= to || to > len {
        return None;
    }
    let first = if first_from_end {
        format!("-{}", len - from)
    } else {
        (from + 1).to_string()
    };
    Some(if with_length {
        format!("{first},{}", to - from)
    } else if last_from_end && to == len {
        format!("{first}-")
    } else if last_from_end && first_from_end {
        format!("{first}-{}", len - to + 1)
    } else if last_from_end {
        format!("{first}--{}", len - to + 1)
    } else if first_from_end {
        // Two different ends: only the length says it.
        format!("{first},{}", to - from)
    } else {
        format!("{first}-{to}")
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clocked {
    Year,
    ShortYear,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    Field(Field, Range),
    Counter(Counter),
    Size,
    Date,
    Time,
    Clock(Clocked),
    /// For all that comes after it.
    Case(Case),
}

fn parse_mask(mask: &str, defaults: Counter) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut rest = mask;
    while let Some(c) = rest.chars().next() {
        let bracket = [("[[]]", "[]"), ("[[]", "["), ("[]]", "]")]
            .into_iter()
            .chain([("[[", "["), ("]]", "]")])
            .find_map(|(typed, meant)| Some((rest.strip_prefix(typed)?, meant)));
        if let Some((after, meant)) = bracket {
            text.push_str(meant);
            rest = after;
        } else if c == ']' {
            return Err("\"]\" without \"[\". Type ]] for a bracket".to_owned());
        } else if c == '[' {
            let Some((inside, after)) = rest[1..].split_once(']') else {
                return Err("\"[\" without \"]\". Type [[ for a bracket".to_owned());
            };
            if let Some(name) = variable(inside) {
                text.push_str(
                    &std::env::var(name)
                        .map_err(|_| format!("There is no environment variable {name}"))?,
                );
            } else {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                parts.extend(
                    placeholder(inside, defaults)
                        .ok_or_else(|| format!("[{inside}] is not a placeholder"))?,
                );
            }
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

/// The names of the folders to make for what was typed. `under` is what the
/// placeholders stand for; without `named` there is nothing under the
/// cursor, and it only says which folder this is.
///
/// They are those of the masks, but whatever is not one stays as it is, as
/// folders are often called `Photos [2026]`. `<1-10>` makes ten of them, which
/// `[C]` counts.
pub fn folder_names(
    typed: &str,
    under: &Item,
    named: bool,
    clock: Clock,
) -> Result<Vec<String>, String> {
    let mut counter = Counter::default();
    let mut count = 1;
    let mut mask = typed.to_owned();
    if let Some((before, rest)) = typed.split_once('<')
        && let Some((inside, after)) = rest.split_once('>')
        && let Some((from, to)) = inside.split_once('-')
        && let (Some(first), Some(last)) = (number(from), number(to))
    {
        let most = tuning::numbers().new_folders_most;
        if last < first || last - first >= most {
            return Err(format!("<{inside}> has to go up, by less than {most}."));
        }
        mask = format!("{before}{after}");
        count = (last - first + 1) as usize;
        counter.start = first;
        counter.digits = from.len().clamp(1, Counter::MOST_DIGITS);
    }
    let parts = folder_parts(&mask, counter);
    if count > 1 && !parts.iter().any(|part| matches!(part, Part::Counter(_))) {
        return Err("Type [C] where the numbers belong.".to_owned());
    }
    let of_item = |part: &Part| {
        use Field::{Both, Extension, Name};
        matches!(part, Part::Size | Part::Field(Name | Both | Extension, _))
    };
    if !named && parts.iter().any(of_item) {
        return Err("There is nothing under the cursor whose name could be used.".to_owned());
    }
    (0..count)
        .map(|index| fill(&parts, under, index, clock))
        .collect()
}

fn folder_parts(mask: &str, counter: Counter) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut rest = mask;
    while let Some(at) = rest.find('[') {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        let bracket = [("[[]", "["), ("[]]", "]")]
            .into_iter()
            .find_map(|(typed, meant)| Some((rest.strip_prefix(typed)?, meant)));
        if let Some((after, meant)) = bracket {
            text.push_str(meant);
            rest = after;
            continue;
        }
        let known = rest[1..].split_once(']').and_then(|(inside, after)| {
            if let Some(value) = variable(inside).and_then(|name| std::env::var(name).ok()) {
                return Some((vec![Part::Text(value)], after));
            }
            // Numbers are years rather than places in the path.
            let place = inside.starts_with(|c: char| c == '-' || c.is_ascii_digit());
            let known = placeholder(inside, counter).filter(|_| !place)?;
            Some((known, after))
        });
        if let Some((known, after)) = known {
            parts.push(Part::Text(std::mem::take(&mut text)));
            parts.extend(known);
            rest = after;
        } else {
            text.push('[');
            rest = &rest[1..];
        }
    }
    text.push_str(rest);
    parts.push(Part::Text(text));
    parts
}

fn variable(text: &str) -> Option<&str> {
    let name = text.strip_prefix('%')?.strip_suffix('%')?;
    // Others would make `var` panic.
    (!name.is_empty() && !name.contains(['=', '\0'])).then_some(name)
}

fn placeholder(text: &str, defaults: Counter) -> Option<Vec<Part>> {
    let first = text.chars().next()?;
    let rest = &text[first.len_utf8()..];
    let field = |field| Some(vec![Part::Field(field, range(rest)?)]);
    match first {
        '0'..='9' | '-' => return Some(vec![Part::Field(Field::Path, range(text)?)]),
        'N' => return field(Field::Name),
        'n' if !rest.is_empty() => return field(Field::Name),
        'E' | 'e' => return field(Field::Extension),
        'A' | 'a' => return field(Field::Both),
        'P' | 'p' => return field(Field::Parent),
        'G' | 'g' => return field(Field::Grandparent),
        'C' | 'c' => return Some(vec![Part::Counter(counter(rest, defaults)?)]),
        _ => {}
    }
    let single = match text {
        "S" => Some(Part::Size),
        "d" => Some(Part::Date),
        "t" => Some(Part::Time),
        "U" => Some(Part::Case(Case::Upper)),
        "L" => Some(Part::Case(Case::Lower)),
        "F" => Some(Part::Case(Case::Words)),
        "f" => Some(Part::Case(Case::Titles)),
        "n" => Some(Part::Case(Case::Keep)),
        // A folder's name is never cut at a dot, so there is nothing to do.
        "I" => return Some(Vec::new()),
        _ => None,
    };
    if let Some(part) = single {
        return Some(vec![part]);
    }
    text.chars()
        .map(|c| {
            Some(Part::Clock(match c {
                'Y' => Clocked::Year,
                'y' => Clocked::ShortYear,
                'M' => Clocked::Month,
                'D' => Clocked::Day,
                'h' => Clocked::Hour,
                'm' => Clocked::Minute,
                's' => Clocked::Second,
                _ => return None,
            }))
        })
        .collect()
}

/// `[ start ] [ "+" step ] [ ":" digits ]`
fn counter(text: &str, defaults: Counter) -> Option<Counter> {
    let (rest, digits) = match text.split_once(':') {
        Some((rest, digits)) => {
            let most = Counter::MOST_DIGITS as u64;
            let digits = number(digits).filter(|d| (1..=most).contains(d))?;
            (rest, digits as usize)
        }
        None => (text, defaults.digits),
    };
    let (start, step) = match rest.split_once('+') {
        Some((start, step)) => (start, number(step)?),
        None => (rest, defaults.step),
    };
    let start = if start.is_empty() {
        defaults.start
    } else {
        number(start)?
    };
    Some(Counter {
        start,
        step,
        digits,
    })
}

fn number(text: &str) -> Option<u64> {
    text.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
    text.parse().ok()
}

fn range(text: &str) -> Option<Range> {
    if text.is_empty() {
        return Some(ALL);
    }
    let position = |text: &str| {
        let position = i64::try_from(number(text)?).ok()?;
        (position > 0).then_some(position)
    };
    let (from_end, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (first, rest) = rest.split_at(digits);
    let first = position(first)?;
    let to = if rest.is_empty() {
        To::Same
    } else if let Some(count) = rest.strip_prefix(',') {
        To::Count(usize::try_from(position(count)?).ok()?)
    } else {
        match rest.strip_prefix('-')? {
            "" => To::End,
            // From one end only: `-8-5` is up to the last but four.
            last => match last.strip_prefix('-') {
                Some(last) => To::At(-position(last)?),
                None if from_end => To::At(-position(last)?),
                None => To::At(position(last)?),
            },
        }
    };
    let from = if from_end { -first } else { first };
    let backward = matches!(to, To::At(to) if (to > 0) == (from > 0) && to < from);
    (!backward).then_some(Range { from, to })
}

fn cut(text: &str, range: Range) -> String {
    if range == ALL {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len() as i64;
    // Before the first one for a position too far from the end.
    let index = |position: i64| {
        if position > 0 {
            position - 1
        } else {
            len + position
        }
    };
    let from = index(range.from);
    let to = match range.to {
        To::Same => from + 1,
        To::End => len,
        To::At(last) => index(last) + 1,
        To::Count(count) => from.saturating_add(count as i64),
    };
    let (from, to) = (from.clamp(0, len), to.clamp(0, len));
    chars[from as usize..to.max(from) as usize].iter().collect()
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

/// What a match is replaced with.
#[derive(Debug)]
enum Replacement {
    /// `$1` stands for a group.
    Expanded(String),
    Text(String),
    /// Each for the group with its number, from 1 on.
    Each(Vec<String>),
}

#[derive(Debug)]
struct Search {
    find: Regex,
    with: Replacement,
    /// At most this many places; 0 for all.
    limit: usize,
    substitute: bool,
}

impl Search {
    /// `None` when there is nothing to find.
    fn new(rules: &Rules) -> Result<Option<Self>, String> {
        if rules.find.is_empty() {
            return Ok(None);
        }
        // No name has a "|" in it.
        let texts: Vec<&str> = rules.find.split('|').collect();
        let (pattern, with) = if rules.regex {
            let with = Replacement::Expanded(rules.replace.clone());
            (rules.find.clone(), with)
        } else if texts.len() == 1 {
            let with = Replacement::Text(rules.replace.clone());
            (regex::escape(&rules.find), with)
        } else {
            let mut new = rules.replace.split('|').map(str::to_owned);
            let one = !rules.replace.contains('|');
            // An empty text is nowhere.
            let pairs: Vec<(String, String)> = texts
                .into_iter()
                .map(|text| {
                    let with = if one {
                        rules.replace.clone()
                    } else {
                        new.next().unwrap_or_default()
                    };
                    (text.to_owned(), with)
                })
                .filter(|(text, _)| !text.is_empty())
                .collect();
            if pairs.is_empty() {
                return Ok(None);
            }
            let groups: Vec<String> = pairs
                .iter()
                .map(|(text, _)| format!("({})", regex::escape(text)))
                .collect();
            let with = pairs.into_iter().map(|(_, with)| with).collect();
            (groups.join("|"), Replacement::Each(with))
        };
        let built = RegexBuilder::new(&pattern)
            .case_insensitive(!rules.match_case)
            .build();
        let find = built.map_err(|error| {
            // The last line says what is wrong, the others where.
            let text = error.to_string();
            let reason = text.lines().last().unwrap_or_default();
            format!(
                "Regular expression: {}",
                reason.trim_start_matches("error: ")
            )
        })?;
        Ok(Some(Self {
            find,
            with,
            limit: usize::from(rules.once),
            substitute: rules.regex && rules.substitute,
        }))
    }

    fn replace(&self, text: &str) -> String {
        let (find, limit) = (&self.find, self.limit);
        match &self.with {
            Replacement::Expanded(with) if self.substitute => match find.captures(text) {
                Some(found) => {
                    let mut new = String::new();
                    found.expand(with, &mut new);
                    new
                }
                None => text.to_owned(),
            },
            Replacement::Expanded(with) => find.replacen(text, limit, with.as_str()).into_owned(),
            Replacement::Text(with) => find.replacen(text, limit, NoExpand(with)).into_owned(),
            Replacement::Each(with) => find
                .replacen(text, limit, |found: &Captures| {
                    let group = (1..=with.len()).find(|&i| found.get(i).is_some());
                    group.map_or("", |i| with[i - 1].as_str()).to_owned()
                })
                .into_owned(),
        }
    }
}

/// Rules ready for use.
#[derive(Debug)]
pub struct Renamer {
    name: Vec<Part>,
    extension: Vec<Part>,
    search: Option<Search>,
    name_only: bool,
    case: Case,
}

impl Renamer {
    pub fn new(rules: &Rules) -> Result<Self, String> {
        let mask = |text: &str, what: &str| {
            parse_mask(text, rules.counter).map_err(|e| format!("{what}: {e}"))
        };
        Ok(Self {
            name: mask(&rules.name, "Name")?,
            extension: mask(&rules.extension, "Extension")?,
            search: Search::new(rules)?,
            name_only: rules.name_only,
            case: rules.case,
        })
    }

    /// The new name for item number `index`, counted from 0.
    pub fn propose(&self, item: &Item, index: usize, clock: Clock) -> Result<String, String> {
        item.name()
            .ok_or("The present name has characters that are not valid")?;
        let mut new = fill(&self.name, item, index, clock)?;
        let extension = fill(&self.extension, item, index, clock)?;
        let replace = |text: String| match &self.search {
            Some(search) => search.replace(&text),
            None => text,
        };
        if self.name_only {
            new = replace(new);
        }
        if !extension.is_empty() {
            new.push('.');
            new.push_str(&extension);
        }
        if !self.name_only {
            new = replace(new);
        }
        item.new_name(change_case(&new, item.is_folder, self.case))
    }
}

/// The text a mask makes for an item.
fn fill(parts: &[Part], item: &Item, index: usize, clock: Clock) -> Result<String, String> {
    let modified = || item.modified.ok_or("No modified date");
    let mut text = String::new();
    // From where on the text gets `case`.
    let (mut start, mut case) = (0, Case::Keep);
    for part in parts {
        match part {
            Part::Text(t) => text.push_str(t),
            Part::Field(field, range) => {
                let whole = item.field(*field);
                let missing = whole.is_empty() && matches!(field, Field::Parent);
                if missing {
                    return Err("There is no parent folder name".to_owned());
                }
                text.push_str(&cut(&whole, *range));
            }
            Part::Counter(counter) => {
                let value = (index as u64)
                    .checked_mul(counter.step)
                    .and_then(|n| n.checked_add(counter.start))
                    .ok_or("The counter is too large")?;
                text.push_str(&format!("{value:0width$}", width = counter.digits));
            }
            Part::Size => text.push_str(&item.size.to_string()),
            Part::Date | Part::Time => {
                let show = if *part == Part::Date {
                    clock.date
                } else {
                    clock.time
                };
                let shown = show(modified()?).ok_or("No modified date")?;
                // No name can have the usual separators.
                text.push_str(&shown.replace(['/', '\\'], "-").replace(':', "."));
            }
            Part::Clock(what) => {
                let [year, month, day, hour, minute, second] =
                    (clock.parts)(modified()?).ok_or("No modified date")?;
                text.push_str(&match what {
                    Clocked::Year => format!("{year:04}"),
                    Clocked::ShortYear => format!("{:02}", year % 100),
                    Clocked::Month => format!("{month:02}"),
                    Clocked::Day => format!("{day:02}"),
                    Clocked::Hour => format!("{hour:02}"),
                    Clocked::Minute => format!("{minute:02}"),
                    Clocked::Second => format!("{second:02}"),
                });
            }
            Part::Case(next) => {
                apply_case(&mut text, start, case);
                (start, case) = (text.len(), *next);
            }
        }
    }
    apply_case(&mut text, start, case);
    Ok(text)
}

/// Changes the case of `text` from the byte `start` on.
fn apply_case(text: &mut String, start: usize, case: Case) {
    if case == Case::Keep {
        return;
    }
    let tail = text.split_off(start);
    text.push_str(&match case {
        Case::Lower => tail.to_lowercase(),
        Case::Upper => tail.to_uppercase(),
        _ => {
            // The rest of a word stays the rest of it.
            let within = text.chars().next_back().is_some_and(in_word);
            capitals(&tail, case, !within)
        }
    });
}

fn in_word(c: char) -> bool {
    // An apostrophe is inside a word: "Don't".
    c.is_alphanumeric() || c == '\'' || c == '\u{2019}'
}

/// `text` in small letters with capitals as `case` wants them. `start`:
/// whether a word can begin right away.
fn capitals(text: &str, case: Case, mut start: bool) -> String {
    let mut new = String::with_capacity(text.len());
    let mut rest = text;
    let mut first = true;
    while let Some(c) = rest.chars().next() {
        if !in_word(c) {
            new.push(c);
            rest = &rest[c.len_utf8()..];
            start |= case != Case::First;
            continue;
        }
        let end = rest.find(|c| !in_word(c)).unwrap_or(rest.len());
        let word;
        (word, rest) = rest.split_at(end);
        let lower = word.to_lowercase();
        let last = !rest.contains(in_word);
        let small = case == Case::Titles
            && !first
            && !last
            && tuning::get().lists.small_words.contains(&lower);
        for c in lower.chars() {
            if start && !small && c.is_alphanumeric() {
                new.extend(c.to_uppercase());
                start = false;
            } else {
                new.push(c);
            }
        }
        first = false;
    }
    new
}

fn change_case(name: &str, is_folder: bool, case: Case) -> String {
    match case {
        Case::Keep => return name.to_owned(),
        Case::Lower => return name.to_lowercase(),
        Case::Upper => return name.to_uppercase(),
        _ => {}
    }
    let (stem, extension) = split(name, is_folder);
    let mut new = capitals(stem, case, true);
    if name.len() > stem.len() {
        new.push('.');
        new.push_str(&extension.to_lowercase());
    }
    new
}

/// The lines of a text file, without empty ones at the end.
pub fn read_lines(bytes: &[u8]) -> Result<Vec<String>, String> {
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<u16> = rest
                .as_chunks()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            String::from_utf16(&units).ok()
        }
        _ => {
            let rest = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
            String::from_utf8(rest.to_vec()).ok()
        }
    };
    let text = text.ok_or("The file is not text in UTF-8 or UTF-16.")?;
    let mut names: Vec<String> = text.lines().map(str::to_owned).collect();
    while names.last().is_some_and(String::is_empty) {
        names.pop();
    }
    Ok(names)
}

/// New names from the bytes of a text file, one on each line, for `count`
/// items.
pub fn read_names(bytes: &[u8], count: usize) -> Result<Vec<String>, String> {
    let names = read_lines(bytes)?;
    if names.len() != count {
        return Err(format!(
            "The file must have one name on each line, for {count} items. It has {} lines.",
            names.len()
        ));
    }
    Ok(names)
}

/// Texts typed before in the fields of the window, the latest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Typed {
    pub masks: Vec<String>,
    pub finds: Vec<String>,
    pub replaces: Vec<String>,
}

impl Typed {
    pub fn remember(list: &mut Vec<String>, text: &str) {
        if text.is_empty() || text.contains(['\r', '\n']) {
            return;
        }
        list.retain(|t| t != text);
        list.insert(0, text.to_owned());
        list.truncate(tuning::numbers().typed_length as usize);
    }

    pub(crate) fn read(&mut self, key: &str, value: &str) {
        // In quotes, as a space at an end matters.
        let text = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
        let list = match key {
            "mask" => &mut self.masks,
            "find" => &mut self.finds,
            "replace" => &mut self.replaces,
            _ => return,
        };
        list.extend(text.filter(|t| !t.is_empty()).map(str::to_owned));
    }

    pub(crate) fn write(&self, text: &mut String) {
        for (key, list) in [
            ("mask", &self.masks),
            ("find", &self.finds),
            ("replace", &self.replaces),
        ] {
            for typed in list {
                text.push_str(&format!("rename_typed.{key}=\"{typed}\"\n"));
            }
        }
    }
}

/// What is in one folder that holds items to rename.
#[derive(Debug, Clone, Default)]
pub struct FolderState {
    /// Whether `a` and `A` are two names there.
    pub case_sensitive: bool,
    names: HashSet<String>,
    error: Option<String>,
    /// On a server also what the items are, as asking for each takes its time.
    pub(crate) known: HashMap<String, Known>,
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
        let on_server = device::abilities(folder).like_unix;
        let mut state = FolderState {
            case_sensitive: on_server || ops.case_sensitive(folder),
            ..FolderState::default()
        };
        let listed = ops.enumerate(folder, &mut |entry| {
            let name = entry.name().to_string_lossy();
            if on_server {
                let known = Known {
                    is_folder: entry.is_dir(),
                    stamp: Stamp::of(&entry),
                    id: None,
                };
                state.known.insert(name.clone().into_owned(), known);
            }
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
            if !device::abilities(&item.path).like_unix
                && let Some(text) = name_problem(name)
            {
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
            size: 1234,
            modified: Some(SystemTime::UNIX_EPOCH),
        }
    }

    const CLOCK: Clock = Clock {
        parts: &|_| Some([2026, 1, 9, 17, 5, 30]),
        date: &|_| Some("9/1/2026".to_owned()),
        time: &|_| Some("17:05".to_owned()),
    };

    fn new_name(rules: &Rules, path: &str, index: usize) -> Result<String, String> {
        Renamer::new(rules)?.propose(&item(path), index, CLOCK)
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
            ("[[][N][]]", "[E]", "[abcdef].txt"),
            ("[[]]", "[E]", "[].txt"),
            // As Total Commander has them.
            ("[N2,3]", "[E-1]", "bcd.t"),
            ("[N-3-]|[N-3-2]|[N-4,2]", "", "def|de|cd"),
            ("[N2--2]", "", "bcde"),
            ("[N-9-]", "", "abcdef"),
            ("[N-9]x[N5--4]", "", "x"),
            ("[A]", "", "abcdef.txt"),
            ("[A5-8]", "", "ef.t"),
            ("[G]-[P]", "", "my-docs"),
            ("[2-3]", "", "my"),
            ("[S]", "", "1234"),
            ("[YMD]_[hms]", "", "20260109_170530"),
            ("[y].[D][M]", "", "26.0901"),
            ("[d] [t]", "", "9-1-2026 17.05"),
            ("x[U][N1-3][n][N4-]", "", "xABCdef"),
            ("[N1-2][F][N3-4] the [N5-]", "", "abcd The Ef"),
            ("[f][N1-2] the [N3-]", "", "Ab the Cdef"),
            ("[I][N]", "", "abcdef"),
        ];
        for (name, extension, expected) in cases {
            let made = new_name(&masks(name, extension), "/my/docs/abcdef.txt", 2);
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
        assert_eq!(renamer.propose(&folder, 0, CLOCK).as_deref(), Ok("v1.2x"));
    }

    #[test]
    fn folder_names_are_filled_in_and_counted() {
        let clock = Clock {
            parts: &|_| Some([2026, 12, 26, 9, 5, 7]),
            date: &|_| Some("26/12/2026".to_owned()),
            time: &|_| Some("09:05".to_owned()),
        };
        let mut under = item(r"D:\Trips\Rome\day one.txt");
        under.modified = Some(SystemTime::UNIX_EPOCH);
        let names = |typed: &str| folder_names(typed, &under, true, clock).map(|n| n.join("|"));
        for (typed, made) in [
            ("plain", "plain"),
            (r"a\b", r"a\b"),
            ("[N]", "day one"),
            ("[A] [E]", "day one.txt txt"),
            ("[P] [YMD] [hms]", "Rome 20261226 090507"),
            (r"[G]\[d] [t]", r"Trips\26-12-2026 09.05"),
            ("[U][N][n] x", "DAY ONE x"),
            ("<1-3>part [C]", "part 1|part 2|part 3"),
            ("<09-10>[C] of [P]", "09 of Rome|10 of Rome"),
            // No placeholders.
            ("Photos [2026]", "Photos [2026]"),
            ("[1080p] [N", "[1080p] [N"),
            ("a [x [N]]", "a [x day one]"),
            ("[[]N[]]", "[N]"),
        ] {
            assert_eq!(names(typed).as_deref(), Ok(made), "{typed}");
        }
        assert!(names("<1-3>part").unwrap_err().contains("[C]"));
        assert!(names("<3-1>[C]").is_err() && names("<1-1001>[C]").is_err());
        assert!(names("<1-1000>[C]").is_ok());
        assert!(folder_names("[N]", &under, false, clock).is_err());
        assert_eq!(folder_names("[P]", &under, false, clock).unwrap(), ["Rome"]);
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
            "[N-2-5]",
            "[N-0]",
            "[N2,]",
            "[N2,-1]",
            "[N2---3]",
            "[YX]",
            "[%]",
            "[%%]",
            "[%NO=NE%]",
            "[%FERRUM_NOT_SET%]",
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
            "[S2]",
        ] {
            assert!(new_name(&masks(mask, "[E]"), "/d/a", 0).is_err(), "{mask}");
        }
        let undated = Item {
            modified: None,
            ..item("/d/a")
        };
        let renamer = Renamer::new(&masks("[Y]", "")).unwrap();
        assert!(renamer.propose(&undated, 0, CLOCK).is_err());
        let counter = |start, step, digits, mask: &str| {
            let rules = Rules {
                counter: Counter {
                    start,
                    step,
                    digits,
                },
                ..masks(mask, "")
            };
            new_name(&rules, "/d/a", 2).unwrap()
        };
        assert_eq!(counter(5, 10, 3, "[C]"), "025");
        assert_eq!(counter(5, 10, 3, "[C1]_[C+1]_[C:1]"), "021_007_25");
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
        let with = |change: fn(&mut Rules), mut rules: Rules, name: &str| {
            change(&mut rules);
            made(&rules, name)
        };
        let plain = |find, replace| rules(find, replace, false, false);
        assert_eq!(
            with(|r| r.once = true, plain("a", "x"), "banana.ba"),
            "bxnana.ba"
        );
        assert_eq!(
            with(|r| r.name_only = true, plain("a", "x"), "banana.ba"),
            "bxnxnx.ba"
        );
        assert_eq!(
            made(&plain("\u{e4}|\u{f6}", "ae|oe"), "\u{f6}\u{e4}"),
            "oeae"
        );
        assert_eq!(made(&plain("a|b|", "_"), "abc"), "__c");
        assert_eq!(made(&plain("|", "_"), "abc"), "abc");
        assert_eq!(made(&plain("a|b", "b|a"), "abba"), "baab", "at once");
        let group = |find| rules(find, "$1", true, false);
        let whole = |r: &mut Rules| r.substitute = true;
        assert_eq!(with(whole, group(r"_(\d+)_"), "x_12_y.txt"), "12");
        assert_eq!(with(whole, group(r"_(\d+)_"), "x.txt"), "x.txt");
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
        assert_eq!(
            case(Case::Titles, "the LORD of the rings - what it IS for.TXT"),
            "The Lord of the Rings - What It Is For.txt"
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
                once: true,
                name_only: true,
                substitute: true,
                case: Case::Titles,
                counter: Counter {
                    start: 10,
                    step: 5,
                    digits: 3,
                },
            },
        };
        assert_eq!(Preset::parse(&preset.to_line()), Some(preset));
        // As version 1.0 wrote them.
        let old = Preset::parse("Old\t[N]\t[E]\ta\tb\tcase4 regex").unwrap();
        assert_eq!(
            old.rules,
            Rules {
                find: "a".into(),
                replace: "b".into(),
                regex: true,
                case: Case::Words,
                ..Rules::default()
            }
        );
        for bad in ["", "x", "\t[N]\t[E]\t\t\tcase0", "a\t[N]\t[E]\t\t\tcase9"] {
            assert_eq!(Preset::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn names_are_read_from_text_files() {
        let names = Ok(vec!["\u{e4} b.txt".to_owned(), " c".to_owned()]);
        let text = "\u{e4} b.txt\r\n c\n\r\n";
        assert_eq!(read_names(text.as_bytes(), 2), names);
        let marked = format!("\u{feff}{text}");
        assert_eq!(read_names(marked.as_bytes(), 2), names);
        let wide: Vec<u8> = marked.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(read_names(&wide, 2), names);
        assert!(
            read_names(text.as_bytes(), 3)
                .unwrap_err()
                .contains("2 lines")
        );
        assert!(read_names(b"a\xE4\n", 1).is_err());
    }

    #[test]
    fn a_selection_is_written_as_a_range() {
        let range = |from, to, first, last, length| {
            range_text(from, to, 6, first, last, length).unwrap_or_default()
        };
        assert_eq!(range(0, 5, false, false, false), "1-5");
        assert_eq!(range(0, 5, false, false, true), "1,5");
        assert_eq!(range(1, 5, false, true, false), "2--2");
        assert_eq!(range(1, 6, false, true, false), "2-");
        assert_eq!(range(3, 5, true, true, false), "-3-2");
        assert_eq!(range(3, 5, true, false, false), "-3,2");
        assert_eq!(range(3, 3, false, false, false), "");
        // Each says what was selected.
        for (from, to) in [(0, 1), (0, 6), (2, 4), (5, 6), (3, 6)] {
            for choice in 0..8 {
                let [first, last, length] = [1, 2, 4].map(|bit| choice & bit != 0);
                let text = range(from, to, first, last, length);
                let made = new_name(&masks(&format!("[N{text}]"), ""), "/d/abcdef", 0);
                assert_eq!(made.as_deref(), Ok(&"abcdef"[from..to]), "{text}");
            }
        }
    }

    fn state(names: &[&str], case_sensitive: bool) -> FolderState {
        FolderState {
            case_sensitive,
            names: names.iter().map(|n| key(n, case_sensitive)).collect(),
            ..FolderState::default()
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
    fn names_on_a_server_follow_its_rules() {
        let home = &device::root_at(device::Kind::Ssh, "nas").join("home");
        let on = |name: &str| Item {
            path: home.join(name),
            is_folder: false,
            size: 0,
            modified: None,
        };
        let odd = servers::shown_name(b"a:b");
        let folders = Folders::from([(home.clone(), state(&["x", "X", "y", &odd], true))]);
        let checked = |old: &str, new: &str| {
            let item = on(old);
            let name = item.new_name(new.to_owned());
            check(&[item], &[name], Some(&folders)).remove(0)
        };
        for good in ["Y", "con", "a.", "what?", "a|b", "\"q\"", "<1>", "c:d"] {
            assert_eq!(checked("y", good), Check::Ready, "{good}");
        }
        for bad in [
            "",
            " ",
            "X",
            "a/b",
            r"a\b",
            "a:b",
            ".",
            "..",
            &"é".repeat(128),
        ] {
            assert!(matches!(checked("y", bad), Check::Problem(_)), "{bad}");
        }
        // Colons are found, shown and typed as such.
        let item = on(&odd);
        assert_eq!(item.parts().0, "a:b");
        let rules = Rules {
            find: ":".to_owned(),
            replace: "-".to_owned(),
            ..Rules::default()
        };
        let clock = Clock {
            parts: &|_| None,
            date: &|_| None,
            time: &|_| None,
        };
        let propose = |rules: &Rules| Renamer::new(rules).unwrap().propose(&item, 0, clock);
        assert_eq!(propose(&rules).as_deref(), Ok("a-b"));
        assert_eq!(propose(&Rules::default()), Ok(odd.clone()), "the same name");
        assert_eq!(propose(&masks("[-1-]", "")).as_deref(), Ok("b"));
        assert_eq!(propose(&masks("[P]", "")).as_deref(), Ok("home"));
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
