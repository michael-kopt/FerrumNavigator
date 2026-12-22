//! Locale-aware formatting through the Windows national-language APIs.

use std::time::SystemTime;

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{
    DATE_SHORTDATE, GetDateFormatEx, GetLocaleInfoEx, GetTimeFormatEx, LOCALE_STHOUSAND,
    TIME_NOSECONDS,
};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::core::PCWSTR;

use crate::fs_enum::system_to_filetime;

/// The user's digit-group separator, e.g. "," or a no-break space.
pub fn thousands_separator() -> String {
    let mut buffer = [0u16; 8];
    // SAFETY: the buffer slice carries its own length; a null locale name
    // means the user default locale.
    let written = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_STHOUSAND, Some(&mut buffer)) };
    match usize::try_from(written) {
        Ok(len) if len > 1 => String::from_utf16_lossy(&buffer[..len - 1]),
        _ => ",".to_owned(),
    }
}

/// Short date and time in the user's locale and time zone, e.g. `22/12/2026 14:05`.
pub fn date_time(time: SystemTime) -> String {
    let Some(filetime) = system_to_filetime(time) else {
        return String::new();
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: all pointers refer to live locals of the right types.
    let converted = unsafe {
        FileTimeToSystemTime(&filetime, &mut utc)
            .and_then(|()| SystemTimeToTzSpecificLocalTime(None, &utc, &mut local))
    };
    if converted.is_err() {
        return String::new();
    }

    let mut date = [0u16; 64];
    let mut clock = [0u16; 32];
    // SAFETY: `local` is a valid SYSTEMTIME; buffers carry their lengths; null
    // locale and format mean user defaults.
    let (date_len, clock_len) = unsafe {
        (
            GetDateFormatEx(
                PCWSTR::null(),
                DATE_SHORTDATE,
                Some(&local),
                PCWSTR::null(),
                Some(&mut date),
                PCWSTR::null(),
            ),
            GetTimeFormatEx(
                PCWSTR::null(),
                TIME_NOSECONDS,
                Some(&local),
                PCWSTR::null(),
                Some(&mut clock),
            ),
        )
    };
    let text = |buffer: &[u16], len: i32| {
        usize::try_from(len)
            .ok()
            .filter(|&l| l > 0)
            .map(|l| String::from_utf16_lossy(&buffer[..l - 1]))
            .unwrap_or_default()
    };
    format!("{} {}", text(&date, date_len), text(&clock, clock_len))
}
