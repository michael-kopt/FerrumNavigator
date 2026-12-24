//! Asks GitHub for the latest version, on a thread of its own. See
//! `ferrum_core::update` for what is sent and what is believed.

use std::ffi::c_void;

use ferrum_core::update::{self, Version};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_DISABLE_COOKIES,
    WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

/// lParam is a boxed [`Checked`].
pub const WM_APP_UPDATE: u32 = WM_APP + 8;
/// For tests: the port of a server on this PC to ask instead of GitHub.
const TEST_PORT: &str = "FERRUM_UPDATE_PORT";

/// What came of it.
pub struct Checked {
    /// The user wants to hear about it in any case.
    pub asked: bool,
    pub latest: std::result::Result<Option<Version>, String>,
}

/// Posts [`WM_APP_UPDATE`] to `main` when done. Returns whether it started.
pub fn start(main: HWND, asked: bool) -> bool {
    let target = main.0 as usize;
    std::thread::Builder::new()
        .name("update-check".to_owned())
        .spawn(move || {
            let latest = ask()
                .map_err(|error| explain(&error))
                .and_then(|(status, location)| update::read_answer(status, &location));
            let raw = Box::into_raw(Box::new(Checked { asked, latest }));
            // SAFETY: on success the main window takes ownership of the box;
            // on failure it is reclaimed here.
            unsafe {
                let main = Some(HWND(target as *mut _));
                if PostMessageW(main, WM_APP_UPDATE, WPARAM(0), LPARAM(raw as isize)).is_err() {
                    drop(Box::from_raw(raw));
                }
            }
        })
        .is_ok()
}

/// Windows keeps no text for these errors where `Error::message` looks.
fn explain(error: &Error) -> String {
    let code = error.code().0 as u32 & 0xFFFF;
    match code {
        12002 => "GitHub did not answer in time.".to_owned(),
        12007 => "GitHub was not found. Is this PC online?".to_owned(),
        12029 => "No connection to GitHub. A firewall may be blocking this program.".to_owned(),
        12030 | 12152 => "The connection to GitHub was cut off.".to_owned(),
        12175 => "No secure connection to GitHub was possible.".to_owned(),
        _ => match error.message() {
            text if text.trim().is_empty() => format!("Network error {code}."),
            text => text,
        },
    }
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self> {
        if raw.is_null() {
            return Err(Error::from_thread());
        }
        Ok(Self(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: closes a handle that is owned here.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// The status of the answer and the address it names, if any.
fn ask() -> Result<(u32, String)> {
    let test: Option<u16> = std::env::var(TEST_PORT).ok().and_then(|p| p.parse().ok());
    let (host, port, secure, proxy) = match test {
        Some(port) => (
            "127.0.0.1",
            port,
            WINHTTP_OPEN_REQUEST_FLAGS(0),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
        ),
        None => (
            update::HOST,
            443,
            WINHTTP_FLAG_SECURE,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        ),
    };
    let none = PCWSTR::null();
    // SAFETY: the strings and buffers outlive the calls that use them, and
    // each handle outlives those made from it.
    unsafe {
        let session = Handle::new(WinHttpOpen(w!("FerrumNavigator"), proxy, none, none, 0))?;
        WinHttpSetTimeouts(session.0, 5_000, 5_000, 5_000, 10_000)?;
        let host = HSTRING::from(host);
        let connection = Handle::new(WinHttpConnect(session.0, &host, port, 0))?;
        let path = HSTRING::from(update::path());
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("HEAD"),
            &path,
            none,
            none,
            std::ptr::null(),
            secure,
        ))?;
        let without = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS;
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&without.to_ne_bytes()),
        )?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            none,
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )?;
        let mut location = [0u16; 512];
        let mut size = size_of_val(&location) as u32;
        let named = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_LOCATION,
            none,
            Some(location.as_mut_ptr().cast()),
            &mut size,
            std::ptr::null_mut(),
        );
        // Without the final zero, in bytes.
        let length = if named.is_ok() { size as usize / 2 } else { 0 };
        Ok((status, String::from_utf16_lossy(&location[..length])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::HRESULT;

    #[test]
    fn network_errors_have_a_text() {
        for code in [12002, 12007, 12029, 12030, 12175, 12044, 5] {
            let text = explain(&HRESULT(0x8007_0000_u32 as i32 | code).into());
            assert!(text.trim().len() > 10, "{code}: {text}");
        }
    }
}
