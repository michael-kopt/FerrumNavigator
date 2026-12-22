//! Ferrum Navigator Win32 frontend. Packaged as `fn.exe`.

// Release builds are GUI applications; debug builds keep a console for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod app;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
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
