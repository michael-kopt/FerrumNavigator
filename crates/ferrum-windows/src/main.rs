//! Ferrum Navigator Win32 frontend. Packaged as `fn.exe`.

// Release builds are GUI applications; debug builds keep a console for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod accessible;
mod app;
#[cfg(windows)]
mod background;
mod chrome;
mod clipboard;
#[cfg(windows)]
mod command_window;
mod connected;
mod containers;
mod containers_window;
mod copy_ops;
mod dark;
#[cfg(windows)]
mod dav;
mod dialogs;
mod drives;
#[cfg(windows)]
mod drop_target;
#[cfg(windows)]
mod edited;
mod editor;
#[cfg(windows)]
mod fidelity;
mod file_dialog;
mod find;
#[cfg(windows)]
mod format;
#[cfg(windows)]
mod fs_enum;
#[cfg(windows)]
mod glyphs;
#[cfg(windows)]
mod icons;
#[cfg(windows)]
mod lent;
#[cfg(windows)]
mod menu_bar;
#[cfg(windows)]
mod meter;
mod multi_rename;
mod new_folder;
#[cfg(windows)]
mod panel_view;
#[cfg(windows)]
mod password;
mod picture;
#[cfg(windows)]
mod picture_view;
#[cfg(windows)]
mod portable;
mod probe;
#[cfg(windows)]
mod properties;
#[cfg(windows)]
mod s3;
mod servers_window;
#[cfg(windows)]
mod settings_window;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod shell_items;
#[cfg(windows)]
mod shell_ops;
#[cfg(windows)]
mod shells;
#[cfg(windows)]
mod skin;
mod ssh;
#[cfg(windows)]
mod sync_window;
#[cfg(windows)]
mod transfer;
#[cfg(windows)]
mod update_check;
#[cfg(windows)]
mod viewer;
#[cfg(windows)]
mod watch;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    // Then ssh.exe has started it, to ask for a password.
    if let Some(code) = ssh::answer_ssh() {
        return std::process::ExitCode::from(code);
    }
    match app::run() {
        Ok(code) => std::process::ExitCode::from(code),
        Err(error) => {
            app::report_fatal(&error);
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("ferrum-windows only runs on Windows");
    std::process::exit(1);
}
