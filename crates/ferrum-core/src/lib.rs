//! Platform-independent core of Ferrum Navigator.
//!
//! This crate owns panel state, commands, selection, directory snapshots, job
//! planning, file operations, search, rename rules, folder comparison and
//! archive access. It must never depend on window handles, UI callbacks or
//! toolkit types.

#![forbid(unsafe_code)]

/// Product name shown in window titles and dialogs.
pub const APP_NAME: &str = "Ferrum Navigator";

/// Version of the core, taken from the workspace manifest.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Title for the main window, e.g. `Ferrum Navigator 0.1.0`.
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
