//! Display text shared by every frontend. Locale-specific separators are
//! passed in by the frontend.

use crate::panel::branch::{Contents, Listing, Scan};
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

/// Megabytes for large totals, so that both of a pair have the same unit:
/// `543.6 M` of `10,872.8 M`. Smaller totals are in `k`, or `b`.
pub fn size_beside(bytes: u64, total: u64, separator: &str) -> String {
    let (unit, name) = match total {
        0..1024 => return format!("{} b", group_digits(bytes, separator)),
        1024..0x10_0000 => (1024, "k"),
        _ => (0x10_0000, "M"),
    };
    let tenths = (bytes as f64 * 10.0 / unit as f64).round() as u64;
    let point = if separator == "." { ',' } else { '.' };
    let whole = group_digits(tenths / 10, separator);
    format!("{whole}{point}{} {name}", tenths % 10)
}

/// `45 s`, `2 m` or `1 h 5 m`.
pub fn time_left(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} m", (seconds + 30) / 60),
        _ => format!("{} h {} m", seconds / 3600, seconds % 3600 / 60),
    }
}

fn counted(count: usize, one: &str, many: &str, separator: &str) -> String {
    let noun = if count == 1 { one } else { many };
    format!("{} {noun}", group_digits(count as u64, separator))
}

/// The reason in one line: a status line has no more.
fn unreadable(error: &str) -> String {
    let words: Vec<&str> = error.split_whitespace().collect();
    format!("Cannot read folder: {}", words.join(" "))
}

/// Status line for a panel.
pub fn status_line(totals: &Totals, state: &LoadState, separator: &str) -> String {
    let text = summary(totals, true, separator);
    match state {
        LoadState::Loading => text + " \u{2014} loading\u{2026}",
        LoadState::Failed(error) => unreadable(error),
        LoadState::Idle | LoadState::Complete | LoadState::Stopped => text,
    }
}

/// Status line for a branch view or search results. Whatever makes the list incomplete comes
/// first, where a narrow panel still shows it.
pub fn branch_status(
    totals: &Totals,
    state: &LoadState,
    listing: &Listing,
    scan: Option<&Scan>,
    separator: &str,
) -> String {
    let mut text = summary(totals, totals.dirs > 0, separator);
    let found = match listing {
        Listing::Tree(_) => None,
        Listing::Found(found) => Some(found),
    };
    let lead = match state {
        LoadState::Failed(error) => return unreadable(error),
        LoadState::Loading => "INCOMPLETE, scanning (Esc stops)".to_owned(),
        LoadState::Stopped => "INCOMPLETE, stopped".to_owned(),
        LoadState::Idle | LoadState::Complete => match scan {
            Some(scan) if scan.unreadable > 0 => format!(
                "INCOMPLETE, {} not readable",
                if found.is_some() {
                    counted(scan.unreadable, "item", "items", separator)
                } else {
                    counted(scan.unreadable, "folder", "folders", separator)
                }
            ),
            _ if found.is_some_and(|f| f.incomplete()) => {
                "INCOMPLETE, from an unfinished search".to_owned()
            }
            _ if found.is_some() => "Search results".to_owned(),
            _ => "All subfolders".to_owned(),
        },
    };
    if let Some(scan) = scan.filter(|s| s.links > 0) {
        text.push_str(&format!(
            ", {} not followed",
            counted(scan.links, "link", "links", separator)
        ));
    }
    format!("{lead} \u{2014} {text}")
}

fn summary(totals: &Totals, folders: bool, separator: &str) -> String {
    let count = |n: usize| group_digits(n as u64, separator);
    let marked = totals.marked_files + totals.marked_dirs;
    if marked > 0 {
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
            "{} in {}",
            human_bytes(totals.bytes),
            counted(totals.files, "file", "files", separator)
        ) + &if folders {
            format!(", {}", counted(totals.dirs, "folder", "folders", separator))
        } else {
            String::new()
        }
    }
}

/// How much space a folder takes, in the words of the quick view. `drive`:
/// whether what it uses there is known.
pub fn space(found: &Contents, drive: bool, separator: &str) -> String {
    let digits = |value| group_digits(value, separator);
    let noun = |count: u64, one, many| {
        let noun = if count == 1 { one } else { many };
        format!("{} {noun}", digits(count))
    };
    let mut text = format!(
        "Total space occupied:\n{} in {}, in {}",
        noun(found.bytes, "byte", "bytes"),
        noun(found.files, "file", "files"),
        noun(found.folders, "folder", "folders")
    );
    let units: Vec<String> = [(10, "k"), (20, "M"), (30, "G"), (40, "T")]
        .into_iter()
        .map(|(shift, unit)| (found.bytes >> shift, unit))
        .filter(|(value, _)| *value > 0)
        .map(|(value, unit)| format!("{}{unit}", digits(value)))
        .collect();
    if !units.is_empty() {
        text.push_str(&format!("\n(= {})", units.join(", ")));
    }
    if drive {
        text.push_str(&format!(
            "\n\nActual space used (considering cluster size) on the drive:\n{}",
            noun(found.on_disk, "byte", "bytes")
        ));
    }
    if found.unreadable > 0 {
        text.push_str(&format!(
            "\n\n{} could not be read.",
            noun(found.unreadable, "folder", "folders")
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_space_of_a_folder_is_told_in_all_units() {
        let mut found = Contents {
            bytes: 7_667_168_515,
            on_disk: 7_667_236_864,
            files: 25,
            folders: 9,
            unreadable: 0,
        };
        assert_eq!(
            space(&found, true, ","),
            "Total space occupied:\n7,667,168,515 bytes in 25 files, in 9 folders\n\
             (= 7,487,469k, 7,311M, 7G)\n\n\
             Actual space used (considering cluster size) on the drive:\n7,667,236,864 bytes"
        );
        (found.bytes, found.files, found.unreadable) = (1, 1, 1);
        assert_eq!(
            space(&found, false, ","),
            "Total space occupied:\n1 byte in 1 file, in 9 folders\n\n\
             1 folder could not be read."
        );
    }

    #[test]
    fn sizes_of_a_pair_share_their_unit() {
        const M: u64 = 1 << 20;
        let total = 10_872 * M + 8 * M / 10;
        assert_eq!(size_beside(total, total, ","), "10,872.8 M");
        assert_eq!(size_beside(543 * M, total, ","), "543.0 M");
        assert_eq!(size_beside(0, total, "."), "0,0 M");
        assert_eq!(size_beside(1536, 4096, ","), "1.5 k");
        assert_eq!(size_beside(5, 1000, ","), "5 b");
        assert_eq!(time_left(59), "59 s");
        assert_eq!(time_left(125), "2 m");
        assert_eq!(time_left(3900), "1 h 5 m");
    }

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
        let failed = LoadState::Failed("Cannot connect to web:\nssh: refused\r\n".to_owned());
        assert_eq!(
            status_line(&unmarked, &failed, ","),
            "Cannot read folder: Cannot connect to web: ssh: refused"
        );
        assert_eq!(
            status_line(&unmarked, &LoadState::Complete, ","),
            "2.0 KB in 1,200 files, 1 folder"
        );
    }

    #[test]
    fn a_branch_view_says_first_what_is_missing() {
        let mut scan = Scan::default();
        fn line(state: LoadState, scan: Option<&Scan>) -> String {
            let totals = Totals {
                files: 3,
                bytes: 10,
                ..Totals::default()
            };
            let listing = Listing::Tree(crate::BranchOptions::default());
            branch_status(&totals, &state, &listing, scan, ",")
        }
        assert_eq!(
            line(LoadState::Complete, Some(&scan)),
            "All subfolders \u{2014} 10 B in 3 files"
        );
        assert!(line(LoadState::Loading, None).starts_with("INCOMPLETE, scanning"));
        assert!(line(LoadState::Stopped, None).starts_with("INCOMPLETE, stopped"));
        (scan.unreadable, scan.links) = (2, 1);
        assert_eq!(
            line(LoadState::Complete, Some(&scan)),
            "INCOMPLETE, 2 folders not readable \u{2014} 10 B in 3 files, 1 link not followed"
        );
    }
}
