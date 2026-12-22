//! Generic icons drawn from an embedded subset of the Phosphor Fill icon
//! font (MIT, see `assets/PHOSPHOR-LICENSE.txt`).
//!
//! The glyphs are rendered into a 32-bit image list at the panel's DPI, so
//! they stay sharp on every monitor and need no shell call. The code points
//! below are the single source of truth: `scripts/subset-icons.ps1` reads
//! them from this file to cut the font down.
//!
//! Thread contract: UI thread only.

use ferrum_core::IconKind;
use windows::Win32::Foundation::{COLORREF, HANDLE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, AddFontMemResourceEx, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    CLIP_DEFAULT_PRECIS, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    FW_NORMAL, GdiFlush, GetSysColor, HBITMAP, HDC, HFONT, OUT_TT_ONLY_PRECIS, SYS_COLOR_INDEX,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
};
use windows::Win32::UI::Controls::{HIMAGELIST, ILC_COLOR32, ImageList_Add, ImageList_Create};
use windows::core::HSTRING;

/// The subset font, embedded in the executable.
pub const FONT: &[u8] = include_bytes!("../assets/phosphor-fill-subset.ttf");
/// Its family name.
pub const FAMILY: &str = "Phosphor-Fill";

/// The small arrow drawn over shortcuts, symbolic links and junctions.
pub const LINK: char = '\u{e092}'; // arrow-up-right

/// The glyph and color (0xRRGGBB) of each kind. Colors are only cues: the
/// Ext column names the type, and high contrast draws every glyph in the
/// text color.
pub fn glyph(kind: IconKind) -> (char, u32) {
    match kind {
        IconKind::Parent => ('\u{e04c}', 0x5F6B7A), // arrow-elbow-left-up
        IconKind::Folder => ('\u{e24a}', 0xDCA032), // folder
        IconKind::File => ('\u{e230}', 0x7A8591),   // file
        IconKind::Text => ('\u{e23a}', 0x5F6B7A),   // file-text
        IconKind::Document => ('\u{eb1e}', 0x2B579A), // file-doc
        IconKind::Pdf => ('\u{e702}', 0xD2382F),    // file-pdf
        IconKind::Spreadsheet => ('\u{eb22}', 0x217346), // file-xls
        IconKind::Presentation => ('\u{eb20}', 0xC55A11), // file-ppt
        IconKind::Image => ('\u{ea24}', 0x0F8C8C),  // file-image
        IconKind::Audio => ('\u{ea20}', 0xC2185B),  // file-audio
        IconKind::Video => ('\u{ea22}', 0x7B3FB5),  // file-video
        IconKind::Archive => ('\u{e958}', 0x8D6E63), // file-zip
        IconKind::Code => ('\u{e914}', 0x3F51B5),   // file-code
        IconKind::Script => ('\u{eae8}', 0x37474F), // terminal-window
        IconKind::Executable => ('\u{e5da}', 0x1E88E5), // app-window
        IconKind::Library => ('\u{e272}', 0x78909C), // gear-six
        IconKind::Config => ('\u{eb33}', 0x607D8B), // file-ini
        IconKind::DiskImage => ('\u{e564}', 0x546E7A), // disc
        IconKind::Package => ('\u{e390}', 0x6D4C41), // package
        IconKind::Database => ('\u{e1de}', 0x00695C), // database
        IconKind::Certificate => ('\u{e766}', 0xB8860B), // certificate
        IconKind::Font => ('\u{e6ee}', 0x455A64),   // text-aa
        IconKind::Ebook => ('\u{e0e6}', 0x8E24AA),  // book-open
        IconKind::Email => ('\u{e218}', 0x1976D2),  // envelope-simple
        IconKind::Model3d => ('\u{e1da}', 0x0097A7), // cube
    }
}

/// Images per variant: one per kind.
const KINDS: i32 = IconKind::ALL.len() as i32;

/// Number of glyph images at the start of every list (each kind plain and
/// as a link, each for normal rows and for the cursor bar); shell icons
/// follow.
pub const GLYPH_IMAGES: i32 = 4 * KINDS;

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

/// Index of a kind's image. `link` adds the link arrow; `highlight` picks
/// the variant drawn on the cursor bar, which differs only in high contrast.
pub fn image_index(kind: IconKind, link: bool, highlight: bool) -> i32 {
    kind.index() as i32 + KINDS * (i32::from(highlight) + 2 * i32::from(link))
}

/// Builds the image list for icons `size` pixels square, in the order
/// `image_index` expects.
pub fn build_image_list(size: i32, high_contrast: bool) -> Option<HIMAGELIST> {
    // SAFETY: creates an image list; destroyed by the caller.
    let list = unsafe { ImageList_Create(size, size, ILC_COLOR32, GLYPH_IMAGES + 64, 64) };
    if list.is_invalid() {
        return None;
    }
    let mut painter = Painter::new(size)?;
    // The link arrow sits on an opaque chip in the lower left, so it stays
    // visible over any glyph.
    let chip = (size * 3 + 3) / 5;
    let (link_fore, link_back) = if high_contrast {
        (sys_rgb(COLOR_WINDOWTEXT), sys_rgb(COLOR_WINDOW))
    } else {
        (0x1E88E5, sys_rgb(COLOR_WINDOW))
    };
    let arrow = painter.coverage(LINK, chip, 0, size - chip);
    for link in [false, true] {
        for highlight in [false, true] {
            for kind in IconKind::ALL {
                let (ch, rgb) = glyph(kind);
                let color = match (high_contrast, highlight) {
                    (false, _) => rgb,
                    (true, false) => sys_rgb(COLOR_WINDOWTEXT),
                    (true, true) => sys_rgb(COLOR_HIGHLIGHTTEXT),
                };
                let base = painter.coverage(ch, size, 0, 0);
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
    }
    Some(list)
}

fn sys_rgb(index: SYS_COLOR_INDEX) -> u32 {
    // SAFETY: reads a system color.
    let bgr = unsafe { GetSysColor(index) };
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
            assert!(seen.insert(glyph(kind).0), "{kind:?} reuses a glyph");
        }
        assert!(!seen.contains(&LINK));
    }

    #[test]
    fn image_indices_cover_the_glyph_block_once() {
        let mut seen = std::collections::HashSet::new();
        for kind in IconKind::ALL {
            for link in [false, true] {
                for highlight in [false, true] {
                    let index = image_index(kind, link, highlight);
                    assert!((0..GLYPH_IMAGES).contains(&index));
                    assert!(seen.insert(index));
                }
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
        for ch in IconKind::ALL.iter().map(|&k| glyph(k).0).chain([LINK]) {
            let ink: u32 = painter
                .coverage(ch, 16, 0, 0)
                .iter()
                .map(|&c| u32::from(c))
                .sum();
            assert!(ink > 255 * 10, "glyph {:x} drew almost nothing", ch as u32);
        }
    }
}
