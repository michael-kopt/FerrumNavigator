//! Dark title bars and controls, and whether Windows is set to dark.
//!
//! Windows draws the frame, scroll bars, buttons and column headers itself;
//! this only asks it for their dark versions. Where a version of Windows
//! does not have them they stay light, and nothing else changes.

use std::ffi::c_void;

use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::SetTextColor;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW, NMCUSTOMDRAW,
    SetWindowTheme,
};
use windows::core::{BOOL, PCWSTR, w};

/// Settings > Personalization > Colors > the mode for apps.
pub fn windows_is_dark() -> bool {
    let mut light = 1u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: reads one DWORD into a buffer of that size.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast::<c_void>()),
            Some(&raw mut size),
        )
    };
    read.is_ok() && light == 0
}

/// The title bar of a top-level window.
pub fn frame(hwnd: HWND, dark: bool) {
    let value = BOOL::from(dark);
    // SAFETY: passes a BOOL and its size for a live window. A failure leaves
    // the frame as it is.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const value).cast::<c_void>(),
            size_of::<BOOL>() as u32,
        )
    };
}

/// The scroll bars of a list, or the look of a button.
pub fn control(hwnd: HWND, dark: bool) {
    set_theme(hwnd, dark.then_some(w!("DarkMode_Explorer")));
}

pub fn header(hwnd: HWND, dark: bool) {
    set_theme(hwnd, dark.then_some(w!("DarkMode_ItemsView")));
}

fn set_theme(hwnd: HWND, name: Option<PCWSTR>) {
    // SAFETY: a static name, or null for the usual look, on a live control.
    let _ = unsafe { SetWindowTheme(hwnd, name.unwrap_or(PCWSTR::null()), PCWSTR::null()) };
}

/// Answers a dark column header's `NM_CUSTOMDRAW`: its theme has a dark
/// ground but leaves the text black.
pub fn draw_header(draw: &NMCUSTOMDRAW, text: COLORREF) -> u32 {
    match draw.dwDrawStage {
        CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW,
        CDDS_ITEMPREPAINT => {
            // SAFETY: the header owns `hdc` for the length of this message.
            unsafe { SetTextColor(draw.hdc, text) };
            CDRF_DODEFAULT
        }
        _ => CDRF_DODEFAULT,
    }
}
