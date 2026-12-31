//! Turning typed locations into paths.

use std::path::{Component, Path, PathBuf};

use crate::remote::device;

/// Resolves a location typed into the path bar against the panel's current
/// location. Accepts surrounding quotes, `/` as a separator, a bare drive
/// (`d:`), root-relative paths (`\temp`, on the current drive) and paths
/// relative to the current location, and servers (`ssh://nas/etc`). `.` and `..` are resolved by name,
/// never above the root. Returns `None` for empty input, or for a relative
/// path with no current location.
pub fn resolve_input(current: Option<&Path>, input: &str) -> Option<PathBuf> {
    let text = input.trim();
    let text = text
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(text)
        .trim();
    if text.is_empty() {
        return None;
    }
    if let Some(address) = device::typed(text) {
        return Some(normalize(&address));
    }
    if text.contains("://") {
        return None;
    }
    let mut text = text.replace('/', "\\");
    // Drive letters in upper case, as Windows shows them.
    if text.as_bytes().get(1) == Some(&b':') && text.as_bytes()[0].is_ascii_lowercase() {
        text[..1].make_ascii_uppercase();
    }
    // "d:" alone means the root of D:, not D:'s current directory.
    if text.len() == 2 && text.ends_with(':') && text.as_bytes()[0].is_ascii_alphabetic() {
        text.push('\\');
    }
    let typed = Path::new(&text);
    let joined = if typed.has_root() && typed.components().next().is_some_and(|c| is_prefix(&c)) {
        typed.to_path_buf()
    } else if typed.has_root() {
        // "\temp": the current location's drive or share.
        let prefix = current?.components().next().filter(is_prefix)?;
        Path::new(prefix.as_os_str()).join(typed)
    } else {
        current?.join(typed)
    };
    Some(normalize(&joined))
}

fn is_prefix(component: &Component) -> bool {
    matches!(component, Component::Prefix(_))
}

/// Removes `.` and resolves `..` by name; `..` at the root stays at the root.
fn normalize(path: &Path) -> PathBuf {
    let mut parts: Vec<Component> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(Component::Normal(_))) {
                    parts.pop();
                }
            }
            other => parts.push(other),
        }
    }
    parts.iter().collect()
}

/// The root of a drive letter, such as `C:\`.
pub fn drive_root(letter: char) -> PathBuf {
    PathBuf::from(format!("{}:\\", letter.to_ascii_uppercase()))
}

/// The drive letter a path is on, if it is on one.
pub fn drive_letter(path: &Path) -> Option<char> {
    let text = path.to_str()?;
    let mut chars = text.chars();
    let letter = chars.next()?;
    (letter.is_ascii_alphabetic() && chars.next() == Some(':')).then(|| letter.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(current: &str, input: &str) -> Option<String> {
        resolve_input(Some(Path::new(current)), input).map(|p| p.display().to_string())
    }

    #[test]
    fn absolute_paths_pass_through_normalized() {
        assert_eq!(resolve(r"C:\a", r"D:\x\y").as_deref(), Some(r"D:\x\y"));
        assert_eq!(
            resolve(r"C:\a", "d:/x/./y/../z").as_deref(),
            Some(r"D:\x\z")
        );
        assert_eq!(
            resolve(r"C:\a", r#"  "D:\Program Files"  "#).as_deref(),
            Some(r"D:\Program Files")
        );
        assert_eq!(
            resolve(r"C:\a", r"\\server\share\dir").as_deref(),
            Some(r"\\server\share\dir")
        );
    }

    #[test]
    fn a_bare_drive_means_its_root() {
        assert_eq!(resolve(r"C:\a", "d:").as_deref(), Some(r"D:\"));
        assert_eq!(resolve(r"C:\a", "D:").as_deref(), Some(r"D:\"));
    }

    #[test]
    fn relative_paths_follow_the_current_location() {
        assert_eq!(resolve(r"C:\a\b", "c").as_deref(), Some(r"C:\a\b\c"));
        assert_eq!(resolve(r"C:\a\b", r"..\c").as_deref(), Some(r"C:\a\c"));
        assert_eq!(resolve(r"C:\a", r"..\..\..").as_deref(), Some(r"C:\"));
        assert_eq!(resolve(r"C:\a\b", r"\temp").as_deref(), Some(r"C:\temp"));
        assert_eq!(
            resolve(r"\\srv\share\a", r"\b").as_deref(),
            Some(r"\\srv\share\b")
        );
    }

    #[test]
    fn nothing_to_resolve() {
        assert_eq!(resolve(r"C:\a", "   "), None);
        assert_eq!(resolve(r"C:\a", r#""""#), None);
        assert_eq!(resolve_input(None, "relative"), None);
        assert_eq!(
            resolve_input(None, r"C:\abs")
                .map(|p| p.display().to_string())
                .as_deref(),
            Some(r"C:\abs")
        );
    }

    #[test]
    fn drive_letters() {
        assert_eq!(drive_root('d'), PathBuf::from(r"D:\"));
        assert_eq!(drive_letter(Path::new(r"c:\x")), Some('C'));
        assert_eq!(drive_letter(Path::new(r"\\srv\share")), None);
    }
}
