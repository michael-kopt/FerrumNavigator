//! Whether a newer version has been published.
//!
//! GitHub answers a request for a project's latest release by naming the
//! page of that release. That name holds the version, so nothing has to be
//! downloaded, and the only thing GitHub learns is that somebody asked.
//! What it names is never opened: the frontend goes to [`page`].

use std::fmt;

/// Owner and project on GitHub.
pub const REPOSITORY: &str = "michael-kopt/FerrumNavigator";
pub const HOST: &str = "github.com";
/// A check at the start is due again after this many seconds.
const PAUSE: u64 = 24 * 60 * 60;

/// Three numbers; anything else is not a published version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// Reads `1.2.3`, also with a `v` before it.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
        let mut numbers = [0; 3];
        for number in &mut numbers {
            let part = parts.next()?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *number = part.parse().ok()?;
        }
        parts.next().is_none().then_some(Self(numbers))
    }

    /// Of this program.
    pub fn current() -> Self {
        Self::parse(crate::VERSION).unwrap_or(Self([0; 3]))
    }

    pub fn is_newer(self) -> bool {
        self > Self::current()
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

/// The address to ask, below [`HOST`].
pub fn path() -> String {
    format!("/{REPOSITORY}/releases/latest")
}

/// The page with the notes and the download of the latest release.
pub fn page() -> String {
    format!("https://{HOST}{}", path())
}

/// Whether it is time to ask again. Both times are in seconds since 1970.
pub fn is_due(now: u64, checked: u64) -> bool {
    // A clock that was set back must not stop the checks.
    now < checked || now - checked >= PAUSE
}

/// Reads GitHub's answer: its status, and the address it names. `None`
/// when nothing has been published yet.
pub fn read_answer(status: u32, location: &str) -> Result<Option<Version>, String> {
    if !(300..400).contains(&status) {
        return Err(format!("GitHub answered with status {status}."));
    }
    let releases = format!("https://{HOST}/{REPOSITORY}/releases");
    let rest = location
        .get(..releases.len())
        .filter(|start| start.eq_ignore_ascii_case(&releases))
        .map(|_| &location[releases.len()..]);
    match rest {
        Some("") => Ok(None),
        Some(rest) => rest
            .strip_prefix("/tag/")
            .and_then(Version::parse)
            .map(Some)
            .ok_or_else(|| "The version GitHub names cannot be read.".to_owned()),
        None => Err("GitHub names another project.".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_number() {
        let v = |text| Version::parse(text).unwrap();
        assert!(v("1.10.0") > v("1.9.9"));
        assert!(v("v2.0.0") > v("1.99.99"));
        assert_eq!(v("v1.2.3").to_string(), "1.2.3");
        for text in [
            "",
            "v",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1.+2.3",
            "1.2.3-beta",
            "vv1.2.3",
            "9999999999.0.0",
        ] {
            assert_eq!(Version::parse(text), None, "{text}");
        }
        assert_eq!(Version::current().to_string(), crate::VERSION);
        assert!(!Version::current().is_newer());
    }

    #[test]
    fn only_this_project_is_believed() {
        let base = format!("https://github.com/{REPOSITORY}/releases");
        let read = |rest: &str| read_answer(302, &format!("{base}{rest}"));
        assert_eq!(read("/tag/v1.2.3"), Ok(Version::parse("1.2.3")));
        assert_eq!(read(""), Ok(None));
        assert!(read("/tag/nightly").is_err());
        assert!(read("/tag/v1.2.3/../x").is_err());
        assert!(read_answer(302, &base.to_uppercase().replace("HTTPS", "https")).is_ok());
        assert!(read_answer(302, "https://example.com/releases/tag/v9.0.0").is_err());
        assert!(read_answer(302, "\u{20ac}").is_err());
        assert!(read_answer(404, "").unwrap_err().contains("404"));
        assert!(page().starts_with("https://github.com/"));
    }

    #[test]
    fn it_asks_once_a_day() {
        let day = 24 * 60 * 60;
        assert!(is_due(day * 20_000, 0));
        assert!(!is_due(day * 20_000 + 5, day * 20_000));
        assert!(is_due(day * 20_001, day * 20_000));
        assert!(is_due(day, day * 20_000), "the clock was set back");
    }
}
