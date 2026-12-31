//! The windows besides the main one, and the jobs that they show.

#[cfg(windows)]
pub mod background;
#[cfg(windows)]
pub mod command_window;
pub mod containers_window;
pub mod find;
pub mod multi_rename;
pub mod new_folder;
#[cfg(windows)]
pub mod password;
#[cfg(windows)]
pub mod properties;
pub mod servers_window;
#[cfg(windows)]
pub mod settings_window;
#[cfg(windows)]
pub mod sync_window;
#[cfg(windows)]
pub mod transfer;
