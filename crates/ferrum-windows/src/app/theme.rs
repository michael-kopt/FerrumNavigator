//! How the main window looks: its fonts, colors and brushes.

use std::collections::HashMap;

use ferrum_core::settings::{ExtensionColor, ThemeChoice, parse_font};
use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontIndirectW, CreateSolidBrush, DEFAULT_CHARSET, DeleteObject,
    FF_MODERN, FIXED_PITCH, HFONT, LOGFONTW,
};
use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RedrawWindow};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows::Win32::UI::WindowsAndMessaging::{
    NONCLIENTMETRICSW, SPI_GETHIGHCONTRAST, SPI_GETNONCLIENTMETRICS,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

use super::{App, Prefs};
use crate::app::panel_view::{Palette, Theme};
use crate::ui::dark;
use crate::ui::icons::destroy_list;
use crate::ui::menu_bar;

pub(super) fn create_theme(dpi: u32, prefs: &Prefs) -> Theme {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: `metrics` is a correctly sized out-parameter.
    let _ = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some((&raw mut metrics).cast()),
            0,
            dpi,
        )
    };
    // SAFETY: `lfMessageFont` is a valid LOGFONTW; deleted in Drop.
    let font = unsafe { CreateFontIndirectW(&metrics.lfMessageFont) };
    let list = list_font(dpi, &prefs.font, false, false);
    let list_bold = list_font(dpi, &prefs.font, true, false);
    let list_underlined = list_font(dpi, &prefs.font, true, true);

    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `contrast` is a correctly sized out-parameter.
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&raw mut contrast).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    let text_height = metrics.lfMessageFont.lfHeight.abs();
    let high_contrast = contrast.dwFlags.0 & HCF_HIGHCONTRASTON.0 != 0;
    // High contrast always uses the system colors.
    let palette = match prefs.theme {
        _ if high_contrast => Palette::high_contrast(),
        ThemeChoice::Light => Palette::light(),
        ThemeChoice::Dark => Palette::dark(),
        ThemeChoice::System if dark::windows_is_dark() => Palette::dark(),
        ThemeChoice::System => Palette::light(),
    };
    crate::ui::skin::set(palette);
    let color_of = |color: &ExtensionColor| {
        let dark = palette.is_dark();
        Palette::from_rgb(if dark { color.dark } else { color.light })
    };
    // Of an extension that is there twice the last one stays.
    let mut extension_colors: HashMap<String, COLORREF> = prefs
        .extension_colors
        .iter()
        .flat_map(|color| {
            let value = color_of(color);
            color.extensions.iter().map(move |ext| (ext.clone(), value))
        })
        .collect();
    let other_color = extension_colors
        .remove(ExtensionColor::OTHERS)
        .unwrap_or(palette.text);
    // SAFETY: plain GDI object creation; the theme deletes them in Drop.
    let brushes = [
        palette.cursor,
        palette.bar,
        palette.bar,
        palette.window,
        palette.bar_active,
    ]
    .map(|color| unsafe { CreateSolidBrush(color) });
    Theme {
        font,
        list,
        list_bold,
        list_underlined,
        bar_height: text_height + text_height / 2 + 8 * dpi as i32 / 96,
        palette,
        extension_colors,
        other_color,
        brushes,
    }
}

/// The font of the file lists at `dpi`: the one in the settings, or Consolas,
/// which every Windows has. Where a font is not installed Windows picks
/// another monospaced one.
fn list_font(dpi: u32, wanted: &str, bold: bool, underlined: bool) -> HFONT {
    let (name, size) = parse_font(wanted);
    let height = size.unwrap_or(10.0) * dpi as f32 / 72.0;
    let mut logfont = LOGFONTW {
        lfHeight: -(height.round() as i32),
        lfWeight: if bold { 700 } else { 400 },
        lfUnderline: u8::from(underlined),
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: CLEARTYPE_QUALITY,
        lfPitchAndFamily: FIXED_PITCH.0 | FF_MODERN.0,
        ..Default::default()
    };
    // Leaves room for the closing zero.
    let units = name.unwrap_or("Consolas").encode_utf16().take(31);
    for (slot, unit) in logfont.lfFaceName.iter_mut().zip(units) {
        *slot = unit;
    }
    // SAFETY: `logfont` is a valid LOGFONTW; the theme deletes the font.
    unsafe { CreateFontIndirectW(&logfont) }
}

impl Drop for Theme {
    fn drop(&mut self) {
        for brush in self.brushes {
            if !brush.is_invalid() {
                // SAFETY: the brushes were created by `create_theme`; paints
                // that use them have finished.
                let _ = unsafe { DeleteObject(brush.into()) };
            }
        }
        for font in [self.font, self.list, self.list_bold, self.list_underlined] {
            if !font.is_invalid() {
                // SAFETY: the fonts were created by `create_theme` and no
                // control uses them any more.
                let _ = unsafe { DeleteObject(font.into()) };
            }
        }
    }
}

impl App {
    /// Builds the icons for the current DPI and contrast and hands them to
    /// the panels.
    pub(super) fn rebuild_icons(&self) {
        let size = self.scale(16);
        let palette = self.theme.borrow().palette;
        let Ok(mut icons) = self.icons.try_borrow_mut() else {
            return;
        };
        let (new, old) = icons.rebuild(self.prefs.borrow().icons, size, &palette);
        drop(icons);
        // Setting the image list makes the lists ask for display info, which
        // borrows the cache again, so no borrow is held here.
        for view in &self.views {
            view.set_image_list(new);
        }
        if let Some(old) = old {
            destroy_list(old);
        }
    }

    pub(super) fn refresh_theme(&self) {
        let theme = create_theme(self.dpi.get(), &self.prefs.borrow());
        for view in &self.views {
            dark::control(view.drive, theme.palette.is_dark());
            dark::control(view.leave, theme.palette.is_dark());
            view.set_fonts(theme.font, theme.list);
            view.apply_palette(&theme.palette);
        }
        dark::frame(self.hwnd, theme.palette.is_dark());
        menu_bar::set_popups(theme.palette.shade.map(|_| theme.palette.is_dark()));
        self.strip.set_dark(theme.palette.is_dark());
        self.strip.set_font(theme.font);
        // Replacing drops the old theme, deleting fonts no control uses now.
        *self.theme.borrow_mut() = theme;
        self.rebuild_icons();
        self.layout();
        // Also the bars, which took the new font while the old colors were set.
        // SAFETY: repaints the live main window and its children.
        let _ = unsafe {
            RedrawWindow(
                Some(self.hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            )
        };
        menu_bar::repaint(self.hwnd);
    }
}
