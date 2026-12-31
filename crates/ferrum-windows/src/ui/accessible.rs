//! Names for screen readers, for controls without a label beside them.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{CAccPropServices, IAccPropServices, PROPID_ACC_NAME};
use windows::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, OBJID_CLIENT};
use windows::core::HSTRING;

/// Gives a control the name that a screen reader says. Windows would take
/// the text of the label created before it, which may belong to another
/// control. Without COM the control just keeps that name.
pub fn name(control: HWND, name: &str) {
    // SAFETY: a plain COM call on the UI thread, which has OLE initialised,
    // about a live control of this thread.
    unsafe {
        let services: windows::core::Result<IAccPropServices> =
            CoCreateInstance(&CAccPropServices, None, CLSCTX_INPROC_SERVER);
        if let Ok(services) = services {
            let _ = services.SetHwndPropStr(
                control,
                OBJID_CLIENT.0 as u32,
                CHILDID_SELF,
                PROPID_ACC_NAME,
                &HSTRING::from(name),
            );
        }
    }
}
