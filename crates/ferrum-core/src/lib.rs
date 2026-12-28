//! Platform-independent core of Ferrum Navigator.
//!
//! This crate owns panel state, commands, selection, directory snapshots, job
//! planning, file operations, search, rename rules, folder comparison and
//! archive access. It must never depend on window handles, UI callbacks or
//! toolkit types.

#![forbid(unsafe_code)]

pub mod archive;
pub mod branch;
pub mod compare;
pub mod edit;
pub mod entry;
pub mod fileops;
pub mod icon_kind;
pub mod job;
pub mod journal;
pub mod keymap;
pub mod loader;
pub mod location;
pub mod mask;
pub mod metrics;
pub mod navigator;
pub mod pack;
mod pack_new;
mod packed;
pub mod panel;
pub mod plan;
pub mod rar;
mod rar_key;
pub mod rename;
pub mod rename_job;
pub mod search;
pub mod settings;
mod seven;
pub mod sort;
pub mod source;
pub mod sync;
pub mod sync_memory;
pub mod sync_plan;
mod tar;
pub mod text;
pub mod tuning;
mod unzip;
pub mod update;
pub mod zip;

pub use branch::{BranchOptions, Found, Listing, Scan};
pub use entry::{Attributes, Entry, EntryKind};
pub use icon_kind::IconKind;
pub use loader::{DirChange, Enumerator, Side, StdEnumerator, Waker, WatchGuard, Watcher};
pub use mask::Filter;
pub use navigator::{Command, Effects, History, Navigator, Place, TabLock, TabTag};
pub use panel::{LoadState, Panel, Row, TabState, Totals, Update, ViewChange};
pub use sort::{Sort, SortKey};

/// Product name shown in window titles and dialogs.
pub const APP_NAME: &str = "Ferrum Navigator";

/// Version of the core, taken from the workspace manifest.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Title for the main window, e.g. `Ferrum Navigator 1.0.0`.
pub fn main_window_title() -> String {
    format!("{APP_NAME} {VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_contains_name_and_version() {
        let title = main_window_title();
        assert!(title.starts_with(APP_NAME));
        assert!(title.ends_with(VERSION));
    }
}

/// Support for tests that create files.
#[doc(hidden)]
pub mod testing {
    use std::path::PathBuf;

    /// Where tests create files: `FERRUM_TEST_DIR` when set (the local
    /// `.cargo/config.toml` points it at a test folder), else the system
    /// temporary folder.
    pub fn temp_root() -> PathBuf {
        std::env::var_os("FERRUM_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    }
}
