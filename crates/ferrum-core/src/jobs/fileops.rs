//! Checks and wording for file operations that need no job planning:
//! making folders and describing what a delete will act on.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use crate::remote::device;
use crate::remote::device::Shown;
use crate::remote::servers;

/// Names Windows reserves for devices, with or without an extension.
const RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// A folder to make, from what was typed in `current`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFolder {
    /// The full path of the deepest folder.
    pub path: PathBuf,
    /// The first new name directly inside `current`, for the cursor; `None`
    /// when the typed path leads elsewhere.
    pub focus: Option<OsString>,
}

/// Why a name cannot be a file or folder name, if it cannot.
pub fn name_problem(name: &str) -> Option<String> {
    if let Some(c) = name
        .chars()
        .find(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || u32::from(*c) < 32)
    {
        let shown = if u32::from(c) < 32 {
            "control characters".to_owned()
        } else {
            format!("'{c}'")
        };
        return Some(format!("A name cannot contain {shown}: {name}"));
    }
    if name.ends_with(['.', ' ']) {
        return Some(format!("A name cannot end with a dot or a space: '{name}'"));
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_lowercase();
    if RESERVED.contains(&stem.as_str()) {
        return Some(format!("'{name}' is reserved by Windows"));
    }
    None
}

/// The same for the name of a new file.
pub fn new_file(current: &Path, typed: &str) -> Result<NewFolder, String> {
    if typed.trim().is_empty() {
        return Err("Type a name for the new file.".to_owned());
    }
    if typed.contains(['/', '\\']) {
        return Err("Type only a name. The file is made in the folder of the panel.".to_owned());
    }
    new_folder(current, typed)
}

/// What a new name that was typed for an item leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewName {
    pub path: PathBuf,
    pub name: String,
    /// Only the case is another one, so it is the item itself that has it.
    pub recased: bool,
}

/// Checks a typed new name for `name` in `folder`, but not whether it is
/// taken. `None` when it is the old one.
pub fn new_name(folder: &Path, name: &OsStr, typed: &str) -> Result<Option<NewName>, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("Type a new name.".to_owned());
    }
    if name == typed {
        return Ok(None);
    }
    if typed.contains(['\\', '/']) || matches!(typed, "." | "..") {
        return Err("Type a name only. To move somewhere else, use Move.".to_owned());
    }
    let any_name = device::abilities(folder).like_unix;
    let typed = match any_name {
        true => servers::typed_name(typed)?,
        false => typed.to_owned(),
    };
    if name == typed.as_str() {
        return Ok(None);
    }
    if !any_name && let Some(problem) = name_problem(&typed) {
        return Err(problem);
    }
    Ok(Some(NewName {
        path: folder.join(&typed),
        recased: !any_name && typed.to_lowercase() == name.to_string_lossy().to_lowercase(),
        name: typed,
    }))
}

/// Checks a typed folder name or path (`a`, `a\b\c`, or absolute) against
/// `current`. Does not look at the disk except to report what exists.
pub fn new_folder(current: &Path, typed: &str) -> Result<NewFolder, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("Type a name for the new folder.".to_owned());
    }
    let address = device::typed(typed).map(|path| path.to_string_lossy().into_owned());
    let typed = address.as_deref().unwrap_or(typed);
    if device::abilities(current).like_unix && !device::is_on(Path::new(typed)) {
        return new_folder_there(current, typed);
    }
    let relative = Path::new(typed);
    let absolute = relative.is_absolute();
    if !absolute && typed.contains(':') {
        return Err(format!("A name cannot contain ':': {typed}"));
    }
    let mut path = if absolute {
        PathBuf::new()
    } else {
        current.to_path_buf()
    };
    let mut focus = None;
    for component in relative.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => path.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err("A new folder path cannot contain '..'.".to_owned());
            }
            Component::Normal(name) => {
                let text = name.to_string_lossy();
                if let Some(problem) = name_problem(&text) {
                    return Err(problem);
                }
                if !absolute && focus.is_none() {
                    focus = Some(name.to_os_string());
                }
                path.push(name);
            }
        }
    }
    if focus.is_none() && !absolute {
        return Err("Type a name for the new folder.".to_owned());
    }
    if absolute && path.parent() == Some(current) {
        focus = path.file_name().map(|n| n.to_os_string());
    }
    let there = match device::is_on(&path) {
        true => device::exists(&path),
        false => path.exists(),
    };
    if there {
        return Err(format!("{} already exists.", path.shown()));
    }
    Ok(NewFolder { path, focus })
}

/// The same on a server, where names may have what Windows does not allow, and
/// both kinds of slashes are typed between folders.
fn new_folder_there(current: &Path, typed: &str) -> Result<NewFolder, String> {
    let absolute = typed.starts_with(['/', '\\']);
    let root = device::root_of(current);
    let mut path = if absolute {
        root
    } else {
        current.to_path_buf()
    };
    let mut focus = None;
    for name in typed.split(['/', '\\']) {
        match name {
            "" | "." => continue,
            ".." => return Err("A new folder path cannot contain '..'.".to_owned()),
            _ => {}
        }
        let name = servers::typed_name(name)?;
        if focus.is_none() && path == current {
            focus = Some(OsString::from(&name));
        }
        path.push(name);
    }
    if path == current || path.parent().is_none() {
        return Err("Type a name for the new folder.".to_owned());
    }
    match device::stat(&path) {
        Ok(None) => Ok(NewFolder { path, focus }),
        Ok(Some(_)) => Err(format!("{} already exists.", path.shown())),
        Err(error) => Err(error.to_string()),
    }
}

/// Names a set of items for a confirmation: the name when there is one,
/// otherwise the count and the first few names.
pub fn describe(names: &[OsString]) -> String {
    const SHOWN: usize = 5;
    match names {
        [] => String::new(),
        [one] => format!("\"{}\"", one.to_string_lossy()),
        _ => {
            let mut text = format!("{} items:", names.len());
            for name in names.iter().take(SHOWN) {
                text.push_str(&format!("\n    {}", name.to_string_lossy()));
            }
            if names.len() > SHOWN {
                text.push_str(&format!("\n    and {} more", names.len() - SHOWN));
            }
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_new_folder_names_and_paths() {
        let root =
            crate::testing::temp_root().join(format!("ferrum-fileops-{}", std::process::id()));
        std::fs::create_dir_all(root.join("taken")).unwrap();

        let made = new_folder(&root, " docs ").unwrap();
        assert_eq!(made.path, root.join("docs"));
        assert_eq!(made.focus, Some(OsString::from("docs")));
        let nested = new_folder(&root, "a\\b/c").unwrap();
        assert_eq!(nested.path, root.join("a").join("b").join("c"));
        assert_eq!(nested.focus, Some(OsString::from("a")));
        let elsewhere = new_folder(&root, "D:\\FerrumNavigator\\x\\y").unwrap();
        assert_eq!(elsewhere.focus, None);
        let here = new_folder(&root, &root.join("z").shown()).unwrap();
        assert_eq!(here.focus, Some(OsString::from("z")));

        for bad in [
            "",
            "  ",
            "a*b",
            "what?",
            "x:y",
            "trailing.",
            "spaced \\inside",
            "con",
            "NUL.txt",
            "lpt1",
            "..\\up",
            ".",
        ] {
            assert!(new_folder(&root, bad).is_err(), "{bad:?} should be refused");
        }
        assert_eq!(new_file(&root, " a.txt").unwrap().path, root.join("a.txt"));
        for bad in ["", "a/b", "a\\b", "nul", "taken"] {
            assert!(new_file(&root, bad).is_err(), "{bad:?} should be refused");
        }
        let taken = new_folder(&root, "taken").unwrap_err();
        assert!(taken.contains("already exists"), "{taken}");
        assert!(new_folder(&root, "console").is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn describes_targets() {
        let names = |n: usize| {
            (0..n)
                .map(|i| OsString::from(format!("f{i}")))
                .collect::<Vec<_>>()
        };
        assert_eq!(describe(&names(1)), "\"f0\"");
        assert_eq!(describe(&names(2)), "2 items:\n    f0\n    f1");
        let many = describe(&names(8));
        assert!(
            many.starts_with("8 items:") && many.ends_with("and 3 more"),
            "{many}"
        );
    }

    #[test]
    fn a_new_name_is_checked() {
        let folder = Path::new("/data");
        let new = |typed: &str| new_name(folder, OsStr::new("Old.txt"), typed);
        assert_eq!(new(" Old.txt "), Ok(None));
        let found = new("old.TXT").unwrap().unwrap();
        assert!(found.recased && found.name == "old.TXT");
        let found = new(" new.txt").unwrap().unwrap();
        assert!(!found.recased && found.path == folder.join("new.txt"));
        for wrong in ["", " ", "..", "a/b", r"a\b", "a?b", "con"] {
            assert!(new(wrong).is_err(), "{wrong}");
        }
        // There `a` and `A` are two names, and nearly every character is one.
        let server = device::root_at(device::Kind::Ssh, "web").join("etc");
        let new = |typed: &str| new_name(&server, OsStr::new("a"), typed);
        assert!(!new("A").unwrap().unwrap().recased);
        assert!(new("a?b").unwrap().is_some());
        assert_eq!(new("a"), Ok(None));
    }
}
