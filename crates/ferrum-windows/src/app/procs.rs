//! Window procedures of the lists, the tabs and the prompts, which see the messages before the controls do.

use std::time::Instant;

use ferrum_core::{Command, Side, metrics};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Ole::RevokeDragDrop;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT};
use windows::Win32::UI::Controls::{NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GWLP_USERDATA, GetMessageTime, GetWindowLongPtrW, WM_CAPTURECHANGED, WM_CHAR, WM_CONTEXTMENU,
    WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETFOCUS, WM_SYSKEYDOWN, WM_TIMER, WM_VSCROLL,
};

use super::{App, HOLD_TIMER, PromptKind, RENAME_TIMER, pointer};
use crate::app::panel_view::{PanelView, WAIT_TIMER};
use crate::ui::dark;

pub(super) fn subclass_list(view: &PanelView, main: HWND) {
    // SAFETY: installs a subclass on a live list; it is removed in the
    // list's WM_NCDESTROY.
    let _ = unsafe {
        SetWindowSubclass(
            view.list,
            Some(list_proc),
            view.side.index(),
            main.0 as usize,
        )
    };
}

/// Owns the list's input so native selection and focus only change through
/// the model: keys and clicks become commands; typing jumps by name.
unsafe extern "system" fn list_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    main: usize,
) -> LRESULT {
    let side = if id == 0 { Side::Left } else { Side::Right };
    // SAFETY: GWLP_USERDATA of the main window holds the App pointer, or zero
    // before creation and after WM_NCDESTROY.
    let app = unsafe { GetWindowLongPtrW(HWND(main as *mut _), GWLP_USERDATA) } as *const App;
    // SAFETY: when non-null, the App outlives every child window.
    let app = unsafe { app.as_ref() };
    let default = || {
        // SAFETY: forwards the unmodified message along the subclass chain.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    };
    match (msg, app) {
        (WM_NCDESTROY, _) => {
            // SAFETY: ends the registration made in `App::start`.
            let _ = unsafe { RevokeDragDrop(hwnd) };
            // SAFETY: removes the subclass installed by `subclass_list`.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(list_proc), id) };
            default()
        }
        // Alt chords (history) arrive as system keys; unhandled ones keep
        // their system meaning (Alt+F4, menu access).
        (WM_SYSKEYDOWN, Some(app)) => {
            app.forget_clicks(side);
            let handled = app.on_key(side, VIRTUAL_KEY(wparam.0 as u16));
            app.skip_char.set(handled);
            if handled { LRESULT(0) } else { default() }
        }
        (WM_KEYDOWN, Some(app)) => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            app.forget_clicks(side);
            let started = Instant::now();
            let handled = app.on_key(side, key);
            app.skip_char.set(handled);
            if handled {
                // Any command ends type-ahead: the next letter starts afresh.
                app.type_ahead.borrow_mut().forget();
            }
            if handled && metrics::enabled() {
                // SAFETY: plain reads of the message clock.
                let queued = unsafe { GetTickCount().wrapping_sub(GetMessageTime() as u32) };
                metrics::log(format_args!(
                    "key {:#04x}: handler {:.3} ms, queued {queued} ms",
                    key.0,
                    started.elapsed().as_secs_f64() * 1000.0
                ));
            }
            // Left/Right scroll columns; every other key would let the list
            // change selection behind the model's back.
            if handled || !matches!(key, VK_LEFT | VK_RIGHT) {
                LRESULT(0)
            } else {
                default()
            }
        }
        (WM_CHAR, Some(app)) => {
            if !app.skip_char.replace(false)
                && let Some(ch) = char::from_u32(wparam.0 as u32)
                && !ch.is_control()
            {
                app.on_char(side, ch);
            }
            LRESULT(0)
        }
        (WM_CHAR, None) => LRESULT(0),
        (WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN, Some(app)) => {
            app.on_mouse_down(side, lparam, false);
            if msg == WM_LBUTTONDOWN {
                if !app.drag_from(side, lparam)
                    && wparam.0 & (MK_CONTROL.0 | MK_SHIFT.0) as usize == 0
                {
                    app.on_slow_click(side, lparam);
                } else {
                    app.forget_clicks(side);
                }
            } else {
                app.forget_clicks(side);
            }
            if msg == WM_RBUTTONDOWN {
                app.on_right_down(side, lparam);
            }
            LRESULT(0)
        }
        (WM_RBUTTONUP, Some(app)) => {
            app.on_right_up();
            LRESULT(0)
        }
        (WM_CAPTURECHANGED, Some(app)) => {
            app.take_right_press();
            default()
        }
        (WM_TIMER, Some(app)) if wparam.0 == WAIT_TIMER => {
            if let Ok(nav) = app.nav.try_borrow() {
                app.view(side).end_wait(nav.panel(side));
            }
            LRESULT(0)
        }
        (WM_TIMER, Some(app)) if wparam.0 == HOLD_TIMER => {
            app.on_right_held();
            LRESULT(0)
        }
        (WM_TIMER, Some(app)) if wparam.0 == RENAME_TIMER => {
            app.on_rename_timer(side);
            LRESULT(0)
        }
        (WM_PAINT, Some(app)) => {
            let result = default();
            if let (Ok(nav), Ok(theme)) = (app.nav.try_borrow(), app.theme.try_borrow()) {
                let active = nav.active() == side;
                app.view(side)
                    .erase_extension_line(nav.panel(side), active, &theme);
            }
            result
        }
        // The list would color the row under the pointer.
        (WM_MOUSEMOVE, _) => LRESULT(0),
        // The name would scroll away under the edit.
        (WM_MOUSEWHEEL | WM_VSCROLL, Some(app)) => {
            app.forget_clicks(side);
            if app.view(side).prompt_is_over_name() {
                app.close_prompt(false, true);
            }
            default()
        }
        // From the column header, which asks its parent.
        (WM_NOTIFY, Some(app)) => {
            // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
            let code = unsafe { (*(lparam.0 as *const NMHDR)).code };
            if code == NM_CUSTOMDRAW
                && let Ok(theme) = app.theme.try_borrow()
            {
                // SAFETY: this notification carries an NMCUSTOMDRAW.
                let draw = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
                let text = theme.palette.is_dark().then_some(theme.palette.bar_text);
                let joined = app.view(side).joins_extension();
                return LRESULT(dark::draw_header(draw, text, joined) as isize);
            }
            default()
        }
        // Keys and right-clicks are handled above; never a second menu.
        (WM_CONTEXTMENU, _) => LRESULT(0),
        (WM_LBUTTONDBLCLK, Some(app)) => {
            app.forget_clicks(side);
            app.on_mouse_down(side, lparam, true);
            LRESULT(0)
        }
        (WM_SETFOCUS, Some(app)) => {
            let result = default();
            app.execute(Command::Activate(side));
            result
        }
        _ => default(),
    }
}

/// Draws a tab strip in the Dark theme.
pub(super) unsafe extern "system" fn tabs_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    main: usize,
) -> LRESULT {
    // SAFETY: as in `list_proc`.
    let app = unsafe { GetWindowLongPtrW(HWND(main as *mut _), GWLP_USERDATA) } as *const App;
    // SAFETY: when non-null, the App outlives every child window.
    if let Some(app) = unsafe { app.as_ref() }
        && matches!(msg, WM_PAINT | WM_ERASEBKGND)
        && let Ok(theme) = app.theme.try_borrow()
        && theme.palette.shade.is_some()
        && let Some(view) = app.views.iter().find(|view| view.tabs == hwnd)
    {
        if msg == WM_PAINT {
            view.paint_tabs(&theme);
            return LRESULT(0);
        }
        return LRESULT(1);
    }
    if msg == WM_NCDESTROY {
        // SAFETY: removes the subclass installed at creation.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(tabs_proc), id) };
    }
    // SAFETY: as above.
    if let Some(app) = unsafe { app.as_ref() }
        && let Some(view) = app.views.iter().find(|view| view.tabs == hwnd)
    {
        match msg {
            WM_LBUTTONDOWN => {
                app.tab_chosen.set(false);
                let pressed = view.tab_at(pointer());
                // SAFETY: the click selects the tab; then the mouse is
                // captured until the button is up.
                let result = unsafe {
                    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                    if pressed.is_some() {
                        SetCapture(hwnd);
                    }
                    result
                };
                app.tab_dragged.set(pressed);
                return result;
            }
            WM_MOUSEMOVE if app.tab_dragged.get().is_some() => {
                app.drag_tab(view);
                return LRESULT(0);
            }
            WM_LBUTTONUP if app.tab_dragged.take().is_some() => {
                // SAFETY: ends the capture from above.
                let _ = unsafe { ReleaseCapture() };
            }
            WM_CAPTURECHANGED => app.tab_dragged.set(None),
            _ => {}
        }
    }
    // SAFETY: forwards the unmodified message along the subclass chain.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

pub(super) fn subclass_prompt(edit: HWND, main: HWND) {
    // SAFETY: installs a subclass on a live edit; it is removed in the
    // edit's WM_NCDESTROY.
    let _ = unsafe { SetWindowSubclass(edit, Some(prompt_proc), 0, main.0 as usize) };
}

/// Enter accepts the prompt, Esc cancels it; leaving it accepts a filter
/// and drops a mask.
unsafe extern "system" fn prompt_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    main: usize,
) -> LRESULT {
    // SAFETY: as in `list_proc`.
    let app = unsafe { GetWindowLongPtrW(HWND(main as *mut _), GWLP_USERDATA) } as *const App;
    // SAFETY: when non-null, the App outlives every child window.
    let app = unsafe { app.as_ref() };
    let default = || {
        // SAFETY: forwards the unmodified message along the subclass chain.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    };
    match (msg, app) {
        (WM_NCDESTROY, _) => {
            // SAFETY: removes the subclass installed by `subclass_prompt`.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(prompt_proc), id) };
            default()
        }
        (WM_KEYDOWN, Some(app))
            if matches!(VIRTUAL_KEY(wparam.0 as u16), VK_RETURN | VK_ESCAPE) =>
        {
            app.close_prompt(VIRTUAL_KEY(wparam.0 as u16) == VK_RETURN, true);
            LRESULT(0)
        }
        // Enter and Esc would beep in a single-line edit.
        (WM_CHAR, _) if matches!(wparam.0, 0x0d | 0x1b) => LRESULT(0),
        (WM_KILLFOCUS, Some(app)) => {
            let result = default();
            if let Some((_, kind)) = app.prompt.get()
                && !app.prompt_held.get()
            {
                app.close_prompt(kind == PromptKind::Filter, false);
            }
            result
        }
        _ => default(),
    }
}
