//! What all windows are made of: colors, icons, menus and dialogs.

#[cfg(windows)]
pub mod accessible;
pub mod clipboard;
pub mod dark;
pub mod dialogs;
pub mod file_dialog;
#[cfg(windows)]
pub mod format;
#[cfg(windows)]
pub mod glyphs;
#[cfg(windows)]
pub mod icons;
#[cfg(windows)]
pub mod menu_bar;
#[cfg(windows)]
pub mod meter;
#[cfg(windows)]
pub mod skin;
