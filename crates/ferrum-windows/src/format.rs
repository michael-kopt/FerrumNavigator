//! Locale-aware formatting through the Windows national-language APIs.

use std::time::SystemTime;

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    DATE_SHORTDATE, GetDateFormatEx, GetLocaleInfoEx, GetTimeFormatEx, LOCALE_STHOUSAND,
    TIME_NOSECONDS,
};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};
use windows::core::PCWSTR;

use crate::fs_enum::{filetime_to_system, system_to_filetime};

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

/// Local midnight at the start of a calendar day, as a system time.
pub fn local_midnight(year: i32, month: u32, day: u32) -> Option<SystemTime> {
    let part = |value: u32| u16::try_from(value).ok();
    from_clock([u16::try_from(year).ok()?, part(month)?, part(day)?, 0, 0, 0])
}

/// The system time of year, month, day, hour, minute and second where the
/// user is.
pub fn from_clock([year, month, day, hour, minute, second]: [u16; 6]) -> Option<SystemTime> {
    let local = SYSTEMTIME {
        wYear: year,
        wMonth: month,
        wDay: day,
        wHour: hour,
        wMinute: minute,
        wSecond: second,
        ..Default::default()
    };
    let mut utc = SYSTEMTIME::default();
    let mut filetime = FILETIME::default();
    // SAFETY: all pointers refer to live locals of the right types.
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).ok()?;
        SystemTimeToFileTime(&utc, &mut filetime).ok()?;
    }
    filetime_to_system(filetime)
}

/// The opposite of [`from_clock`].
pub fn to_clock(time: SystemTime) -> Option<[u16; 6]> {
    let t = local_time(time)?;
    Some([t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond])
}

/// Year, month and day in the user's time zone.
pub fn local_day(time: SystemTime) -> Option<(i32, u32, u32)> {
    let local = local_time(time)?;
    Some((
        i32::from(local.wYear),
        u32::from(local.wMonth),
        u32::from(local.wDay),
    ))
}

fn local_time(time: SystemTime) -> Option<SYSTEMTIME> {
    let filetime = system_to_filetime(time)?;
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: all pointers refer to live locals of the right types.
    unsafe {
        FileTimeToSystemTime(&filetime, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

/// Short date and time in the user's locale and time zone, e.g. `22/12/2026 14:05`.
pub fn date_time(time: SystemTime) -> String {
    let Some(local) = local_time(time) else {
        return String::new();
    };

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
