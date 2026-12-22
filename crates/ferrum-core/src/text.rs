//! Display text shared by every frontend. Locale-specific separators are
//! passed in by the frontend.

use crate::panel::{LoadState, Totals};

/// Groups digits: `group_digits(1234567, ",")` is `1,234,567`.
pub fn group_digits(value: u64, separator: &str) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 * separator.len());
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push_str(separator);
        }
        out.push(digit);
    }
    out
}

/// Compact size for the status line: `512 B`, `1.5 KB`, `20.0 MB`.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn counted(count: usize, one: &str, many: &str, separator: &str) -> String {
    let noun = if count == 1 { one } else { many };
    format!("{} {noun}", group_digits(count as u64, separator))
}

/// Status line for a panel.
pub fn status_line(totals: &Totals, state: &LoadState, separator: &str) -> String {
    let count = |n: usize| group_digits(n as u64, separator);
    let marked = totals.marked_files + totals.marked_dirs;
    let mut text = if marked > 0 {
        let mut parts = format!(
            "{} of {} marked",
            human_bytes(totals.marked_bytes),
            human_bytes(totals.bytes)
        );
        parts.push_str(&format!(
            ", {} of {} files",
            count(totals.marked_files),
            count(totals.files)
        ));
        if totals.dirs > 0 {
            parts.push_str(&format!(
                ", {} of {} folders",
                count(totals.marked_dirs),
                count(totals.dirs)
            ));
        }
        parts
    } else {
        format!(
            "{} in {}, {}",
            human_bytes(totals.bytes),
            counted(totals.files, "file", "files", separator),
            counted(totals.dirs, "folder", "folders", separator)
        )
    };
    match state {
        LoadState::Loading => text.push_str(" \u{2014} loading\u{2026}"),
        LoadState::Failed(error) => text = format!("Cannot read folder: {error}"),
        LoadState::Idle | LoadState::Complete => {}
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_digits() {
        assert_eq!(group_digits(0, ","), "0");
        assert_eq!(group_digits(999, ","), "999");
        assert_eq!(group_digits(1000, ","), "1,000");
        assert_eq!(group_digits(1234567, "\u{a0}"), "1\u{a0}234\u{a0}567");
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(human_bytes(20 * 1024 * 1024), "20.0 MB");
    }

    #[test]
    fn status_shows_marks_and_loading() {
        let totals = Totals {
            files: 1200,
            dirs: 1,
            bytes: 2048,
            marked_files: 2,
            marked_dirs: 0,
            marked_bytes: 1024,
        };
        assert_eq!(
            status_line(&totals, &LoadState::Loading, ","),
            "1.0 KB of 2.0 KB marked, 2 of 1,200 files, 0 of 1 folders \u{2014} loading\u{2026}"
        );
        let unmarked = Totals {
            marked_files: 0,
            marked_bytes: 0,
            ..totals
        };
        assert_eq!(
            status_line(&unmarked, &LoadState::Complete, ","),
            "2.0 KB in 1,200 files, 1 folder"
        );
    }
}
