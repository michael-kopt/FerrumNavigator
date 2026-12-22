//! Main window and message loop.
//!
//! Threading contract: every function here runs on the UI thread that created
//! the main window. Nothing in this module blocks on disk or network.

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH, UpdateWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
    InitCommonControlsEx,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    GetMessageW, IDC_ARROW, LoadCursorW, MB_ICONERROR, MB_OK, MSG, MessageBoxW, PostQuitMessage,
    RegisterClassExW, SW_SHOWDEFAULT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
    ShowWindow, TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WM_DESTROY, WM_DPICHANGED,
    WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

const CLASS_NAME: PCWSTR = w!("FerrumNavigatorMain");

/// Initial client size at 96 DPI; scaled to the window's monitor DPI.
const INITIAL_WIDTH: i32 = 1100;
const INITIAL_HEIGHT: i32 = 700;

/// Creates the main window and runs the message loop until the window closes.
/// Returns the exit code passed to `PostQuitMessage`.
pub fn run() -> Result<u8> {
    ensure_dpi_awareness();
    init_common_controls();

    // SAFETY: a null module name returns the handle of the running executable,
    // which stays valid for the life of the process.
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();

    register_class(instance)?;
    let result = create_main_window(instance).and_then(|hwnd| {
        // SAFETY: `hwnd` was just created on this thread and is still alive.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWDEFAULT);
            let _ = UpdateWindow(hwnd);
        }
        message_loop()
    });

    // SAFETY: the class was registered above with this instance, and its only
    // window has been destroyed once the message loop returns.
    unsafe {
        let _ = UnregisterClassW(CLASS_NAME, Some(instance));
    }
    result
}

/// Shows a fatal startup error. Used before or instead of the main window.
pub fn report_fatal(error: &windows::core::Error) {
    let text = HSTRING::from(format!(
        "{} could not start.\n\n{error}",
        ferrum_core::APP_NAME
    ));
    let caption = HSTRING::from(ferrum_core::APP_NAME);
    // SAFETY: both strings outlive the call; a null owner is allowed.
    unsafe {
        MessageBoxW(None, &text, &caption, MB_OK | MB_ICONERROR);
    }
}

/// The embedded manifest already declares per-monitor v2 awareness. This call
/// covers builds without a manifest (non-MSVC development builds); when the
/// manifest is present it fails with access denied, which is expected.
fn ensure_dpi_awareness() {
    // SAFETY: called once, before any window is created.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

fn init_common_controls() {
    let icc = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_STANDARD_CLASSES | ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES,
    };
    // SAFETY: `icc` is a fully initialised structure that lives across the call.
    let _ = unsafe { InitCommonControlsEx(&icc) };
}

fn register_class(instance: HINSTANCE) -> Result<()> {
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        // SAFETY: loading a predefined system cursor needs no module handle.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        // System colour index + 1 is the documented way to use a system brush.
        hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut _),
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: `class` and the static class name outlive the call.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

fn create_main_window(instance: HINSTANCE) -> Result<HWND> {
    let title = HSTRING::from(ferrum_core::main_window_title());
    // SAFETY: the class is registered for `instance`; all strings outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS_NAME,
            &title,
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance),
            None,
        )?
    };

    // Size the window for the DPI of the monitor it opened on.
    // SAFETY: `hwnd` is a live window owned by this thread.
    unsafe {
        let dpi = GetDpiForWindow(hwnd) as i32;
        let scale = |value: i32| value * dpi / 96;
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            scale(INITIAL_WIDTH),
            scale(INITIAL_HEIGHT),
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    Ok(hwnd)
}

fn message_loop() -> Result<u8> {
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid out-parameter; a null window retrieves
        // messages for every window on this thread.
        let status = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        match status.0 {
            -1 => return Err(windows::core::Error::from_thread()),
            0 => return Ok(u8::try_from(msg.wParam.0).unwrap_or(u8::MAX)),
            _ => {
                // SAFETY: `msg` was filled in by GetMessageW above.
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_DPICHANGED => {
            // SAFETY: for WM_DPICHANGED, lParam points to a RECT with the
            // suggested window bounds, valid for the duration of the message.
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            // SAFETY: `hwnd` is the window receiving this message.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: posts WM_QUIT to this thread's queue; always valid.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: forwards the unmodified message to the default procedure.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
