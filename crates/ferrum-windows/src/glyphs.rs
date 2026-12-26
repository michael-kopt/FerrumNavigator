//! Generic icons drawn from an embedded subset of the Phosphor Fill icon
//! font (MIT, see `assets/PHOSPHOR-LICENSE.txt`).
//!
//! The glyphs are rendered into a 32-bit image list at the panel's DPI, so
//! they stay sharp on every monitor and need no shell call. The code points
//! below are the single source of truth: `scripts/subset-icons.ps1` reads
//! them from this file to cut the font down.
//!
//! Thread contract: UI thread only.

use ferrum_core::{FileGroup, IconKind};

use crate::panel_view::Palette;
use windows::Win32::Foundation::{COLORREF, HANDLE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, AddFontMemResourceEx, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, FW_NORMAL, GdiFlush, HBITMAP, HDC, HFONT,
    OUT_TT_ONLY_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
};
use windows::Win32::UI::Controls::{HIMAGELIST, ILC_COLOR32, ImageList_Add, ImageList_Create};
use windows::core::HSTRING;

/// The subset font, embedded in the executable.
pub const FONT: &[u8] = include_bytes!("../assets/phosphor-fill-subset.ttf");
/// Its family name.
pub const FAMILY: &str = "Phosphor-Fill";

/// The small arrow drawn over shortcuts, symbolic links and junctions.
pub const LINK: char = '\u{e092}'; // arrow-up-right

/// The glyph of each kind.
pub fn glyph(kind: IconKind) -> char {
    match kind {
        IconKind::Parent => '\u{e04c}',       // arrow-elbow-left-up
        IconKind::Folder => '\u{e24a}',       // folder
        IconKind::File => '\u{e230}',         // file
        IconKind::Text => '\u{e23a}',         // file-text
        IconKind::Document => '\u{eb1e}',     // file-doc
        IconKind::Pdf => '\u{e702}',          // file-pdf
        IconKind::Spreadsheet => '\u{eb22}',  // file-xls
        IconKind::Presentation => '\u{eb20}', // file-ppt
        IconKind::Image => '\u{ea24}',        // file-image
        IconKind::Audio => '\u{ea20}',        // file-audio
        IconKind::Video => '\u{ea22}',        // file-video
        IconKind::Archive => '\u{e958}',      // file-zip
        IconKind::Code => '\u{e914}',         // file-code
        IconKind::Script => '\u{eae8}',       // terminal-window
        IconKind::Executable => '\u{e5da}',   // app-window
        IconKind::Library => '\u{e272}',      // gear-six
        IconKind::Config => '\u{eb33}',       // file-ini
        IconKind::DiskImage => '\u{e564}',    // disc
        IconKind::Package => '\u{e390}',      // package
        IconKind::Database => '\u{e1de}',     // database
        IconKind::Certificate => '\u{e766}',  // certificate
        IconKind::Font => '\u{e6ee}',         // text-aa
        IconKind::Ebook => '\u{e0e6}',        // book-open
        IconKind::Email => '\u{e218}',        // envelope-simple
        IconKind::Model3d => '\u{e1da}',      // cube
        IconKind::Temporary => '\u{e704}',    // file-dashed
    }
}

/// The ground that colors are read on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shade {
    Light,
    Dark,
}

/// The color (0xRRGGBB) of a kind's icon, also on marked files and under the
/// cursor: yellow for what holds other files, and one color for the rest.
/// High contrast uses the text color.
pub fn icon_color(kind: IconKind, shade: Shade) -> u32 {
    let holds_files = matches!(
        kind,
        IconKind::Folder | IconKind::Archive | IconKind::DiskImage
    );
    match (holds_files, shade) {
        (true, Shade::Light) => 0xD29500,
        (true, Shade::Dark) => 0xE0B040,
        (false, Shade::Light) => 0x000000,
        (false, Shade::Dark) => 0xFFFFFF,
    }
}

/// The color (0xRRGGBB) of the names of a group's files. Colors are only cues:
/// the Ext column names the type, and high contrast uses none of them.
pub fn name_color(group: FileGroup, shade: Shade) -> u32 {
    let (light, dark) = match group {
        FileGroup::Program => (0x0000E0, 0x00FFFF),
        FileGroup::Archive => (0x386100, 0x93C763),
        FileGroup::Temporary => (0xA33A3A, 0xFF6464),
        FileGroup::Text => (0x006400, 0x33BB33),
        FileGroup::Config => (0x5A5A00, 0xB4B400),
        FileGroup::Document => (0x8B3A2F, 0xD98880),
        FileGroup::Table => (0x005FA0, 0x3FA7F0),
        FileGroup::Reader => (0x860086, 0xD27AD2),
        FileGroup::Database => (0x7D4A78, 0xC39BC0),
        FileGroup::Code => (0x00656A, 0x5FB3B3),
        FileGroup::Audio => (0x8E4000, 0xFF8A1F),
        FileGroup::Video => (0x6A1FC0, 0xB57CFF),
        FileGroup::Image => (0x3A5F85, 0x8FB3D9),
        FileGroup::Other => (0x000000, 0xC8C8C8),
    };
    match shade {
        Shade::Light => light,
        Shade::Dark => dark,
    }
}

/// Images per variant: one per kind.
const KINDS: i32 = IconKind::ALL.len() as i32;

/// Number of glyph images at the start of every list (each kind plain and
/// as a link, and the parent folder at the cursor); shell icons follow.
pub const GLYPH_IMAGES: i32 = 2 * KINDS + 1;
pub const PARENT_AT_CURSOR: i32 = 2 * KINDS;

/// Registers the embedded font for this process only. Call once; the font
/// stays registered until the process exits.
pub fn register_font() -> Option<HANDLE> {
    let mut count = 0u32;
    // SAFETY: FONT is a static byte slice; `count` is a valid out-parameter.
    let handle = unsafe {
        AddFontMemResourceEx(
            FONT.as_ptr().cast(),
            FONT.len() as u32,
            None,
            &raw mut count,
        )
    };
    (!handle.is_invalid() && count > 0).then_some(handle)
}

/// Index of a kind's image. `link` adds the link arrow.
pub fn image_index(kind: IconKind, link: bool) -> i32 {
    kind.index() as i32 + KINDS * i32::from(link)
}

/// Builds the image list for icons `size` pixels square, in the colors of
/// `palette` and in the order `image_index` expects.
pub fn build_image_list(size: i32, palette: &Palette) -> Option<HIMAGELIST> {
    // SAFETY: creates an image list; destroyed by the caller.
    let list = unsafe { ImageList_Create(size, size, ILC_COLOR32, GLYPH_IMAGES + 64, 64) };
    if list.is_invalid() {
        return None;
    }
    let mut painter = Painter::new(size)?;
    // The link arrow sits on an opaque chip in the lower left, so it stays
    // visible over any glyph.
    let chip = (size * 3 + 3) / 5;
    let (link_fore, link_back) = (rgb(palette.text), rgb(palette.window));
    let arrow = painter.coverage(LINK, chip, 0, size - chip);
    for link in [false, true] {
        for kind in IconKind::ALL {
            let color = match palette.shade {
                Some(shade) => icon_color(kind, shade),
                None => rgb(palette.text),
            };
            let base = painter.coverage(glyph(kind), size, 0, 0);
            let pixels: Vec<u32> = (0..base.len())
                .map(|i| {
                    let (x, y) = (i as i32 % size, i as i32 / size);
                    if link && x < chip && y >= size - chip {
                        opaque(blend(link_back, link_fore, u32::from(arrow[i])))
                    } else {
                        premultiplied(color, u32::from(base[i]))
                    }
                })
                .collect();
            painter.add(list, &pixels);
        }
    }
    let parent = painter.coverage(glyph(IconKind::Parent), size, 0, 0);
    let color = rgb(palette.cursor_text);
    let pixels: Vec<u32> = parent
        .iter()
        .map(|&ink| premultiplied(color, u32::from(ink)))
        .collect();
    painter.add(list, &pixels);
    Some(list)
}

/// 0xRRGGBB.
fn rgb(COLORREF(bgr): COLORREF) -> u32 {
    ((bgr & 0xFF) << 16) | (bgr & 0xFF00) | ((bgr >> 16) & 0xFF)
}

/// Renders glyphs into a 32-bit DIB to measure their coverage, and hands
/// finished pixels to an image list.
struct Painter {
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u32,
    size: i32,
    fonts: Vec<(i32, HFONT)>,
}

impl Painter {
    fn new(size: i32) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: a memory DC and a DIB section owned by the painter; `bits`
        // receives the pixel pointer, valid while the bitmap lives.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(dc);
                return None;
            };
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
            Some(Self {
                dc,
                bitmap,
                bits: bits.cast(),
                size,
                fonts: Vec::new(),
            })
        }
    }

    fn font(&mut self, em: i32) -> HFONT {
        if let Some(&(_, font)) = self.fonts.iter().find(|(size, _)| *size == em) {
            return font;
        }
        // SAFETY: creates a font from the registered private family. Gray
        // antialiasing gives one coverage value per pixel.
        let font = unsafe {
            CreateFontW(
                -em,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_ONLY_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                &HSTRING::from(FAMILY),
            )
        };
        self.fonts.push((em, font));
        font
    }

    fn pixels(&mut self) -> &mut [u32] {
        let len = (self.size * self.size) as usize;
        // SAFETY: the DIB section holds `size * size` 32-bit pixels and lives
        // as long as `self`; GDI is flushed before the pixels are touched.
        unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
    }

    /// Coverage (0–255) of `ch` drawn with an em of `em` pixels at
    /// (`x`, `y`), one value per pixel of the image.
    fn coverage(&mut self, ch: char, em: i32, x: i32, y: i32) -> Vec<u8> {
        self.pixels().fill(0);
        let font = self.font(em);
        let mut unit = [0u16; 2];
        let text = ch.encode_utf16(&mut unit);
        // SAFETY: draws into our own DC and bitmap, then restores the DC.
        unsafe {
            let old_bitmap = SelectObject(self.dc, self.bitmap.into());
            let old_font = SelectObject(self.dc, font.into());
            let _ = TextOutW(self.dc, x, y, text);
            SelectObject(self.dc, old_font);
            SelectObject(self.dc, old_bitmap);
            let _ = GdiFlush();
        }
        // White text on black: any channel is the coverage.
        self.pixels().iter().map(|&p| (p & 0xFF) as u8).collect()
    }

    /// Appends premultiplied BGRA `pixels` to `list`; returns the index.
    fn add(&mut self, list: HIMAGELIST, pixels: &[u32]) -> i32 {
        self.pixels().copy_from_slice(pixels);
        // SAFETY: GDI has no pending work on the bitmap, and it is not
        // selected into the DC, so the list can copy it.
        unsafe { ImageList_Add(list, self.bitmap, None) }
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        // SAFETY: the painter created these objects and nothing selects them.
        unsafe {
            for &(_, font) in &self.fonts {
                let _ = DeleteObject(font.into());
            }
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// `fore` over `back` with `coverage` (0–255), per channel.
fn blend(back: u32, fore: u32, coverage: u32) -> u32 {
    let mix = |shift: u32| {
        let b = (back >> shift) & 0xFF;
        let f = (fore >> shift) & 0xFF;
        ((f * coverage + b * (255 - coverage) + 127) / 255) << shift
    };
    mix(16) | mix(8) | mix(0)
}

fn opaque(rgb: u32) -> u32 {
    0xFF00_0000 | rgb
}

/// A BGRA pixel of `rgb` at `alpha`, premultiplied as alpha blending expects.
fn premultiplied(rgb: u32, alpha: u32) -> u32 {
    let scale = |shift: u32| ((((rgb >> shift) & 0xFF) * alpha + 127) / 255) << shift;
    (alpha << 24) | scale(16) | scale(8) | scale(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_a_distinct_glyph() {
        let mut seen = std::collections::HashSet::new();
        for kind in IconKind::ALL {
            assert!(seen.insert(glyph(kind)), "{kind:?} reuses a glyph");
        }
        assert!(!seen.contains(&LINK));
    }

    /// WCAG's contrast ratio, from 1 to 21.
    fn contrast(a: u32, b: u32) -> f64 {
        let luminance = |rgb: u32| {
            let channel = |shift: u32| {
                let value = f64::from((rgb >> shift) & 0xFF) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn every_color_can_be_read_on_its_ground() {
        for palette in [Palette::light(), Palette::dark()] {
            let shade = palette.shade.unwrap();
            let ground = rgb(palette.window);
            for group in FileGroup::ALL {
                let ratio = contrast(name_color(group, shade), ground);
                assert!(ratio >= 5.5, "{group:?} on {shade:?}: {ratio:.2}");
            }
            // Solid shapes, read by their form.
            for kind in IconKind::ALL {
                // Yellow on light grey is weak; the shape is solid and the name
                // next to it is bold or has its own color.
                let ratio = contrast(icon_color(kind, shade), ground);
                assert!(ratio >= 2.0, "{kind:?} on {shade:?}: {ratio:.2}");
            }
            for (text, back) in [
                (palette.text, palette.window),
                (palette.dim, palette.window),
                (palette.mark, palette.window),
                (palette.cursor_text, palette.cursor),
                (palette.bar_active_text, palette.bar_active),
                (palette.bar_text, palette.bar),
            ] {
                let ratio = contrast(rgb(text), rgb(back));
                assert!(ratio >= 4.5, "{text:?} on {back:?}, {shade:?}: {ratio:.2}");
            }
        }
    }

    #[test]
    fn image_indices_cover_the_glyph_block_once() {
        let mut seen = std::collections::HashSet::new();
        for kind in IconKind::ALL {
            for link in [false, true] {
                let index = image_index(kind, link);
                assert!((0..GLYPH_IMAGES).contains(&index));
                assert!(seen.insert(index));
            }
        }
    }

    #[test]
    fn premultiplied_scales_color_by_alpha() {
        assert_eq!(premultiplied(0xFF8000, 255), 0xFFFF_8000);
        assert_eq!(premultiplied(0xFF8000, 0), 0);
        assert_eq!(premultiplied(0xFF8000, 128), 0x8080_4000);
        assert_eq!(blend(0xFFFFFF, 0x000000, 255), 0);
        assert_eq!(blend(0xFFFFFF, 0x000000, 0), 0xFFFFFF);
    }

    #[test]
    fn the_embedded_font_draws_every_glyph() {
        assert!(register_font().is_some(), "font did not register");
        let mut painter = Painter::new(16).expect("painter");
        for ch in IconKind::ALL.iter().map(|&k| glyph(k)).chain([LINK]) {
            let ink: u32 = painter
                .coverage(ch, 16, 0, 0)
                .iter()
                .map(|&c| u32::from(c))
                .sum();
            assert!(ink > 255 * 10, "glyph {:x} drew almost nothing", ch as u32);
        }
    }
}
