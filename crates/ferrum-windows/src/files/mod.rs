//! Files on drives, and what the Windows shell does with them.

pub mod copy_ops;
pub mod drives;
#[cfg(windows)]
pub mod fidelity;
#[cfg(windows)]
pub mod fs_enum;
pub mod probe;
#[cfg(windows)]
pub mod shell;
#[cfg(windows)]
pub mod shell_items;
#[cfg(windows)]
pub mod shell_ops;
#[cfg(windows)]
pub mod watch;
