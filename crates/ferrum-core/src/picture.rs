//! Pictures as every system shows them: what a file is by its first bytes,
//! how large the picture is drawn and where, and drawing it.
//!
//! The system only decodes. A picture comes as a [`Raster`], often smaller
//! than it is; [`Sight`] knows its true size and what of it is on the screen.

use std::path::Path;
use std::thread;

/// How much of a file tells what it is.
pub const HEAD: usize = 64;

/// Zoomed in at least this far, the pixels are seen as squares.
const CRISP: f64 = 4.0;
const LARGEST: f64 = 32.0;
const STEP: f64 = 1.25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Jpeg,
    Png,
    Gif,
    Bmp,
    Tiff,
    Icon,
    JpegXr,
    Dds,
    WebP,
    Heic,
    Avif,
    JpegXl,
    Raw,
}

/// Cameras each have a format of their own, many of which are TIFF inside.
const RAW: &str = "3fr arw cr2 cr3 crw dcr dng erf fff iiq kdc mef mos mrw nef nrw orf pef raf raw \
                   rw2 rwl sr2 srf srw x3f";
const OTHERS: &str = "jpg jpeg jpe jfif png apng gif bmp dib tif tiff ico cur jxr wdp hdp dds webp \
                      heic heif hif avif jxl";

fn has_extension(path: &Path, list: &str) -> bool {
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    list.split_ascii_whitespace()
        .any(|one| extension.eq_ignore_ascii_case(one))
}

/// Whether the name is that of a picture, for the next and previous one.
pub fn is_named(path: &Path) -> bool {
    has_extension(path, OTHERS) || has_extension(path, RAW)
}

impl Kind {
    /// What a file is that starts with `head`. The name only tells the
    /// pictures of cameras from TIFF.
    pub fn of(head: &[u8], path: &Path) -> Option<Self> {
        let at = |offset: usize, bytes: &[u8]| {
            head.get(offset..)
                .is_some_and(|rest| rest.starts_with(bytes))
        };
        let tiff = at(0, b"II*\0") || at(0, b"MM\0*");
        let camera = [
            &b"FUJIFILM"[..],
            b"IIRO",
            b"IIRS",
            b"MMOR",
            b"IIU\0",
            b"FOVb",
            b"\0MRM",
            b"II\x1a\0\0\0HEAP",
        ];
        Some(match () {
            _ if at(0, b"\xFF\xD8\xFF") => Self::Jpeg,
            _ if at(0, b"\x89PNG\r\n\x1a\n") => Self::Png,
            _ if at(0, b"GIF87a") || at(0, b"GIF89a") => Self::Gif,
            _ if at(0, b"RIFF") && at(8, b"WEBP") => Self::WebP,
            _ if at(0, b"\xFF\x0A") || at(0, b"\0\0\0\x0CJXL \r\n\x87\n") => Self::JpegXl,
            _ if at(0, b"DDS ") => Self::Dds,
            _ if at(0, b"II\xBC\x01") => Self::JpegXr,
            _ if at(4, b"ftypcrx ") => Self::Raw,
            _ if tiff && !has_extension(path, RAW) => Self::Tiff,
            _ if tiff || camera.iter().any(|magic| at(0, magic)) => Self::Raw,
            // Its header follows, whose size is one of a few.
            _ if at(0, b"BM") => {
                let size = u32::from_le_bytes(head.get(14..18)?.try_into().ok()?);
                [12, 40, 52, 56, 64, 108, 124]
                    .contains(&size)
                    .then_some(Self::Bmp)?
            }
            // Some pictures, the first of which has a reserved zero.
            _ if at(0, b"\0\0\x01\0") || at(0, b"\0\0\x02\0") => {
                let some = head.get(4..6)? != [0, 0];
                (some && *head.get(9)? == 0).then_some(Self::Icon)?
            }
            _ if at(4, b"ftyp") => Self::of_brands(head)?,
            _ => return None,
        })
    }

    /// HEIC and AVIF are the same container; it lists what is needed.
    fn of_brands(head: &[u8]) -> Option<Self> {
        let size = u32::from_be_bytes(head.get(..4)?.try_into().ok()?) as usize;
        let brands = head.get(8..size.min(head.len()))?;
        let mut kinds = brands
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            // The version is in between.
            .filter(|(i, _)| *i != 1)
            .filter_map(|(_, brand)| match brand {
                b"avif" | b"avis" => Some(Self::Avif),
                b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" => Some(Self::Heic),
                _ => None,
            });
        let general = matches!(brands.get(..4)?, b"mif1" | b"msf1" | b"mif2");
        kinds.next().or(general.then_some(Self::Heic))
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Gif => "GIF",
            Self::Bmp => "BMP",
            Self::Tiff => "TIFF",
            Self::Icon => "Icon",
            Self::JpegXr => "JPEG XR",
            Self::Dds => "DDS",
            Self::WebP => "WebP",
            Self::Heic => "HEIC",
            Self::Avif => "AVIF",
            Self::JpegXl => "JPEG XL",
            Self::Raw => "RAW",
        }
    }
}

/// How a picture is turned to be upright: mirrored first, if at all, then
/// turned to the right by quarters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Turn {
    mirrored: bool,
    quarters: u8,
}

impl Turn {
    /// The number that cameras write (1 to 8).
    pub fn of_exif(number: u16) -> Self {
        let (mirrored, quarters) = match number {
            2 => (true, 0),
            3 => (false, 2),
            4 => (true, 2),
            5 => (true, 3),
            6 => (false, 1),
            7 => (true, 1),
            8 => (false, 3),
            _ => (false, 0),
        };
        Self { mirrored, quarters }
    }

    fn right(self) -> Self {
        Self {
            quarters: (self.quarters + 1) % 4,
            ..self
        }
    }

    /// Whether width and height change places.
    fn lies(self) -> bool {
        self.quarters % 2 == 1
    }

    fn apply(self, (width, height): (u32, u32)) -> (u32, u32) {
        if self.lies() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Where a point of the upright picture is in the one of the file, both
    /// in shares of their sides.
    fn back(self, (u, v): (f64, f64)) -> (f64, f64) {
        let (x, y) = match self.quarters {
            0 => (u, v),
            1 => (v, 1.0 - u),
            2 => (1.0 - u, 1.0 - v),
            _ => (1.0 - v, u),
        };
        (if self.mirrored { 1.0 - x } else { x }, y)
    }
}

/// Decoded pixels as 0xAARRGGBB, multiplied by their opacity, as they are in
/// the file: not turned.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

impl std::fmt::Debug for Raster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Raster({} x {})", self.width, self.height)
    }
}

impl Raster {
    fn at(&self, x: i64, y: i64) -> u32 {
        let x = x.clamp(0, i64::from(self.width) - 1) as usize;
        let y = y.clamp(0, i64::from(self.height) - 1) as usize;
        self.pixels[y * self.width as usize + x]
    }

    /// Between the four pixels around a place.
    fn between(&self, x: f64, y: f64) -> u32 {
        let (x, y) = (x - 0.5, y - 0.5);
        let (left, top) = (x.floor(), y.floor());
        let part = |value: f64| (value * 256.0) as u32;
        let (right, down) = (part(x - left), part(y - top));
        let (left, top) = (left as i64, top as i64);
        let mix = |a: u32, b: u32, share: u32| {
            let pair = |shift: u32| {
                let (a, b) = (a >> shift & 0xFF_00FF, b >> shift & 0xFF_00FF);
                ((a * (256 - share) + b * share) >> 8 & 0xFF_00FF) << shift
            };
            pair(0) | pair(8)
        };
        mix(
            mix(self.at(left, top), self.at(left + 1, top), right),
            mix(self.at(left, top + 1), self.at(left + 1, top + 1), right),
            down,
        )
    }

    /// The middle of what a pixel on the screen covers.
    fn average(&self, (x, y): (f64, f64), step: [(f64, f64); 2], count: u32) -> u32 {
        let mut sums = [0_u32; 4];
        for i in 0..count * count {
            let part = |n: u32| (f64::from(n) + 0.5) / f64::from(count) - 0.5;
            let (a, b) = (part(i % count), part(i / count));
            let x = x + a * step[0].0 + b * step[1].0;
            let y = y + a * step[0].1 + b * step[1].1;
            let pixel = self.at(x.floor() as i64, y.floor() as i64);
            for (sum, byte) in sums.iter_mut().zip(pixel.to_le_bytes()) {
                *sum += u32::from(byte);
            }
        }
        u32::from_le_bytes(sums.map(|sum| (sum / (count * count)) as u8))
    }
}

/// Squares behind what is transparent: black and white are both seen on them.
fn behind(x: usize, y: usize) -> u32 {
    if (x / 8 + y / 8).is_multiple_of(2) {
        0xC8C8C8
    } else {
        0xA8A8A8
    }
}

fn over(pixel: u32, ground: u32) -> u32 {
    let rest = 255 - (pixel >> 24);
    let blend = |shift: u32| {
        let color = (pixel >> shift & 0xFF) + ((ground >> shift & 0xFF) * rest + 127) / 255;
        color.min(255) << shift
    };
    blend(0) | blend(8) | blend(16)
}

/// Which part of a picture is seen, and how large.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sight {
    /// As in the file, not turned.
    size: (u32, u32),
    turn: Turn,
    /// The room on the screen.
    area: (u32, u32),
    /// Screen pixels for one of the picture; `None` fits it into the area.
    zoom: Option<f64>,
    /// The place of the upright picture in the middle of the area.
    centre: (f64, f64),
}

impl Sight {
    pub fn new(size: (u32, u32), turn: Turn, area: (u32, u32)) -> Self {
        let mut sight = Self {
            size: (size.0.max(1), size.1.max(1)),
            turn,
            area,
            zoom: None,
            centre: (0.0, 0.0),
        };
        sight.settle();
        sight
    }

    /// The size as it is seen, upright.
    pub fn size(&self) -> (u32, u32) {
        self.turn.apply(self.size)
    }

    fn fitting(&self) -> f64 {
        let size = self.size();
        let share = |room: u32, side: u32| f64::from(room.max(1)) / f64::from(side);
        share(self.area.0, size.0)
            .min(share(self.area.1, size.1))
            .min(1.0)
    }

    pub fn scale(&self) -> f64 {
        self.zoom.unwrap_or_else(|| self.fitting())
    }

    pub fn fits(&self) -> bool {
        self.zoom.is_none()
    }

    /// How large the upright picture is on the screen.
    fn drawn(&self) -> (f64, f64) {
        let (size, scale) = (self.size(), self.scale());
        let side = |side: u32| (f64::from(side) * scale).round().max(1.0);
        (side(size.0), side(size.1))
    }

    /// How many pixels of the file's picture the screen has use for.
    pub fn needed(&self) -> (u32, u32) {
        let drawn = self.drawn();
        let drawn = self.turn.apply((drawn.0 as u32, drawn.1 as u32));
        (drawn.0.min(self.size.0), drawn.1.min(self.size.1))
    }

    /// Where the upright picture starts on the screen.
    fn corner(&self) -> (f64, f64) {
        let (drawn, size) = (self.drawn(), self.size());
        let start = |room: u32, drawn: f64, centre: f64, side: u32| {
            (f64::from(room) / 2.0 - centre / f64::from(side) * drawn).round()
        };
        (
            start(self.area.0, drawn.0, self.centre.0, size.0),
            start(self.area.1, drawn.1, self.centre.1, size.1),
        )
    }

    /// Keeps the picture in sight: in the middle where it is smaller than
    /// the area, without a gap at its edges where it is larger.
    fn settle(&mut self) {
        let (size, scale) = (self.size(), self.scale());
        let settle = |centre: f64, side: u32, room: u32| {
            let (side, half) = (f64::from(side), f64::from(room) / 2.0 / scale);
            if half * 2.0 >= side {
                side / 2.0
            } else {
                centre.clamp(half, side - half)
            }
        };
        self.centre = (
            settle(self.centre.0, size.0, self.area.0),
            settle(self.centre.1, size.1, self.area.1),
        );
    }

    pub fn set_area(&mut self, area: (u32, u32)) {
        self.area = area;
        self.settle();
    }

    /// Whether there is more of it to the sides, and above or below.
    pub fn beyond(&self) -> (bool, bool) {
        let drawn = self.drawn();
        (
            drawn.0 > f64::from(self.area.0),
            drawn.1 > f64::from(self.area.1),
        )
    }

    /// Moves what is seen, in pixels of the screen.
    pub fn pan(&mut self, right: f64, down: f64) {
        let scale = self.scale();
        self.centre.0 += right / scale;
        self.centre.1 += down / scale;
        self.settle();
    }

    /// Zooms while the place under `at` stays there; without one that in the
    /// middle.
    fn zoom_to(&mut self, zoom: Option<f64>, at: Option<(f64, f64)>) {
        let middle = (f64::from(self.area.0) / 2.0, f64::from(self.area.1) / 2.0);
        let at = at.unwrap_or(middle);
        let away = (at.0 - middle.0, at.1 - middle.1);
        let before = self.scale();
        self.zoom = zoom;
        let after = self.scale();
        self.centre.0 += away.0 / before - away.0 / after;
        self.centre.1 += away.1 / before - away.1 / after;
        self.settle();
    }

    /// One step in or out. Stops on the way at the true size and where the
    /// picture fits.
    pub fn zoom(&mut self, closer: bool, at: Option<(f64, f64)>) {
        let (now, fitting) = (self.scale(), self.fitting());
        let next = if closer { now * STEP } else { now / STEP };
        let passed = |stop: f64| {
            let near = 1e-9 * stop;
            if closer {
                now < stop - near && next > stop - near
            } else {
                now > stop + near && next < stop + near
            }
        };
        let zoom = match () {
            _ if passed(fitting) => None,
            _ if passed(1.0) => Some(1.0),
            // Nothing is gained by making it still smaller.
            _ if !closer && now <= fitting => return,
            _ => Some(next.min(LARGEST)),
        };
        self.zoom_to(zoom, at);
    }

    /// The true size, or the whole picture again.
    pub fn toggle(&mut self, at: Option<(f64, f64)>) {
        let zoom = (self.scale() != 1.0).then_some(1.0);
        self.zoom_to(zoom, at);
    }

    pub fn rotate(&mut self, right: bool) {
        for _ in 0..if right { 1 } else { 3 } {
            let height = f64::from(self.size().1);
            self.turn = self.turn.right();
            self.centre = (height - self.centre.1, self.centre.0);
        }
        self.settle();
    }

    /// Draws what is seen of the picture, of which `raster` has all that is
    /// decoded so far, into pixels of the area.
    pub fn draw(&self, raster: &Raster, ground: u32, out: &mut Vec<u32>) {
        let (width, height) = (self.area.0 as usize, self.area.1 as usize);
        out.clear();
        out.resize(width * height, ground);
        let whole = raster.width as usize * raster.height as usize;
        if out.is_empty() || whole == 0 || raster.pixels.len() < whole {
            return;
        }
        let threads = thread::available_parallelism().map_or(1, |count| count.get().min(8));
        let rows = if out.len() < 1 << 17 {
            height
        } else {
            height.div_ceil(threads)
        };
        thread::scope(|scope| {
            for (i, part) in out.chunks_mut(rows * width).enumerate() {
                let mut work = move || self.draw_rows(raster, i * rows, part);
                if rows == height {
                    work();
                } else {
                    scope.spawn(work);
                }
            }
        });
    }

    fn draw_rows(&self, raster: &Raster, first: usize, out: &mut [u32]) {
        let width = self.area.0 as usize;
        let (drawn, corner) = (self.drawn(), self.corner());
        let sides = (f64::from(raster.width), f64::from(raster.height));
        let place = |x: f64, y: f64| {
            let share = ((x - corner.0) / drawn.0, (y - corner.1) / drawn.1);
            let (x, y) = self.turn.back(share);
            (x * sides.0, y * sides.1)
        };
        // One pixel to the right and one down, in pixels of the raster.
        let zero = place(0.0, 0.0);
        let step = [place(1.0, 0.0), place(0.0, 1.0)].map(|to| (to.0 - zero.0, to.1 - zero.1));
        let length = |step: (f64, f64)| step.0.abs() + step.1.abs();
        let across = length(step[0]).max(length(step[1]));
        let exact = step.iter().all(|&one| (length(one) - 1.0).abs() < 1e-9);
        let near = |value: f64, side: f64| value.clamp(0.0, side) as usize;
        let columns = near(corner.0, width as f64)..near(corner.0 + drawn.0, width as f64);
        for (i, row) in out.chunks_mut(width).enumerate() {
            let y = first + i;
            let middle = y as f64 + 0.5;
            if middle < corner.1 || middle > corner.1 + drawn.1 {
                continue;
            }
            let start = place(0.5, middle);
            for x in columns.clone() {
                let at = (
                    start.0 + x as f64 * step[0].0,
                    start.1 + x as f64 * step[0].1,
                );
                let pixel = if exact || self.scale() >= CRISP {
                    raster.at(at.0.floor() as i64, at.1.floor() as i64)
                } else if across <= 1.0 {
                    raster.between(at.0, at.1)
                } else {
                    raster.average(at, step, across.ceil().min(4.0) as u32)
                };
                row[x] = if pixel >> 24 == 0xFF {
                    pixel & 0xFF_FFFF
                } else {
                    over(pixel, behind(x, y))
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(head: &[u8], name: &str) -> Option<Kind> {
        Kind::of(head, Path::new(name))
    }

    #[test]
    fn the_first_bytes_tell_what_a_file_is() {
        assert_eq!(kind(b"\xFF\xD8\xFF\xE0", "a.txt"), Some(Kind::Jpeg));
        assert_eq!(kind(b"RIFF\x10\0\0\0WEBPVP8 ", "a"), Some(Kind::WebP));
        assert_eq!(kind(b"RIFF\x10\0\0\0WAVEfmt ", "a.webp"), None);
        assert_eq!(kind(b"II*\0\x08\0\0\0", "a.tif"), Some(Kind::Tiff));
        assert_eq!(kind(b"II*\0\x08\0\0\0", "a.NEF"), Some(Kind::Raw));
        assert_eq!(
            kind(b"\0\0\0\x18ftypcrx \0\0\0\x01", "a.cr3"),
            Some(Kind::Raw)
        );
        let heic = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";
        assert_eq!(kind(heic, "a"), Some(Kind::Heic));
        let avif = b"\0\0\0\x1cftypmif1\0\0\0\0mif1avifmiaf";
        assert_eq!(kind(avif, "a.heic"), Some(Kind::Avif));
        assert_eq!(kind(b"\0\0\0\x18ftypmp42\0\0\0\0isommp42", "a.mp4"), None);
        // Text and other files that only start alike.
        assert_eq!(kind(b"BMW is a car, and this is text", "a.bmp"), None);
        let mut bmp = [0; 30];
        bmp[..2].copy_from_slice(b"BM");
        bmp[14] = 40;
        assert_eq!(kind(&bmp, "a"), Some(Kind::Bmp));
        assert_eq!(
            kind(b"\0\0\x01\0\x02\0\x10\x10\0\0", "a.ico"),
            Some(Kind::Icon)
        );
        assert_eq!(kind(b"\0\0\x01\0\0\0\0\0\0\0", "a.bin"), None);
        for short in [
            &b""[..],
            b"BM",
            b"\0\0\x01\0",
            b"\0\0\0\x18ftyp",
            b"\0\0\0\x02ftypheic",
        ] {
            assert_eq!(kind(short, "a.jpg"), None);
        }
        assert!(is_named(Path::new("a.JPG")) && is_named(Path::new("b.dng")));
        assert!(!is_named(Path::new("jpg")) && !is_named(Path::new("a.svg")));
    }

    /// Two rows of three pixels: 1 2 3 / 4 5 6.
    fn small() -> Raster {
        Raster {
            width: 3,
            height: 2,
            pixels: (1..=6).map(|n| 0xFF00_0000 | n).collect(),
        }
    }

    fn drawn(sight: &Sight, raster: &Raster) -> Vec<u32> {
        let mut out = Vec::new();
        sight.draw(raster, 0, &mut out);
        out
    }

    #[test]
    fn every_way_a_camera_was_held_is_turned_upright() {
        // What is to be seen for each number, by the definition of Exif.
        let upright: [(u16, (u32, u32), [u32; 6]); 8] = [
            (1, (3, 2), [1, 2, 3, 4, 5, 6]),
            (2, (3, 2), [3, 2, 1, 6, 5, 4]),
            (3, (3, 2), [6, 5, 4, 3, 2, 1]),
            (4, (3, 2), [4, 5, 6, 1, 2, 3]),
            (5, (2, 3), [1, 4, 2, 5, 3, 6]),
            (6, (2, 3), [4, 1, 5, 2, 6, 3]),
            (7, (2, 3), [6, 3, 5, 2, 4, 1]),
            (8, (2, 3), [3, 6, 2, 5, 1, 4]),
        ];
        for (number, size, pixels) in upright {
            let sight = Sight::new((3, 2), Turn::of_exif(number), size);
            assert_eq!(sight.size(), size, "{number}");
            assert_eq!(sight.needed(), (3, 2), "{number}");
            assert_eq!(drawn(&sight, &small()), pixels, "{number}");
        }
        let mut sight = Sight::new((3, 2), Turn::default(), (2, 3));
        sight.rotate(true);
        assert_eq!(drawn(&sight, &small()), [4, 1, 5, 2, 6, 3]);
        sight.rotate(false);
        sight.rotate(false);
        assert_eq!(drawn(&sight, &small()), [3, 6, 2, 5, 1, 4]);
    }

    #[test]
    fn a_picture_fits_and_is_not_blown_up() {
        let mut sight = Sight::new((4000, 2000), Turn::default(), (1000, 1000));
        assert_eq!((sight.scale(), sight.needed()), (0.25, (1000, 500)));
        assert_eq!(sight.beyond(), (false, false));
        sight.set_area((500, 1000));
        assert_eq!(sight.needed(), (500, 250));
        // Lying on its side it needs as much of the file's width as it is high.
        let turned = Sight::new((4000, 2000), Turn::of_exif(6), (1000, 1000));
        assert_eq!(
            (turned.size(), turned.needed()),
            ((2000, 4000), (1000, 500))
        );
        let icon = Sight::new((16, 16), Turn::default(), (100, 100));
        assert_eq!((icon.scale(), icon.needed()), (1.0, (16, 16)));
        let out = drawn(&Sight::new((3, 2), Turn::default(), (5, 4)), &small());
        assert_eq!(out.iter().filter(|&&pixel| pixel != 0).count(), 6);
    }

    #[test]
    fn zooming_stops_at_the_true_size_and_at_the_whole() {
        let mut sight = Sight::new((1100, 1100), Turn::default(), (1000, 1000));
        sight.zoom(true, None);
        assert_eq!(sight.scale(), 1.0);
        sight.zoom(true, None);
        assert_eq!(sight.scale(), 1.25);
        sight.zoom(false, None);
        assert_eq!(sight.scale(), 1.0);
        sight.zoom(false, None);
        assert!(sight.fits());
        sight.zoom(false, None);
        assert!(sight.fits());
        for _ in 0..50 {
            sight.zoom(true, None);
        }
        assert_eq!(sight.scale(), LARGEST);
        sight.toggle(None);
        assert_eq!(sight.scale(), 1.0);
        sight.toggle(None);
        assert!(sight.fits());
        // A small one is at both at once.
        let mut icon = Sight::new((16, 16), Turn::default(), (100, 100));
        icon.zoom(true, None);
        assert_eq!(icon.scale(), 1.25);
        icon.zoom(false, None);
        assert!(icon.fits());
    }

    #[test]
    fn the_place_under_the_mouse_stays_and_edges_hold() {
        let mut sight = Sight::new((4000, 4000), Turn::default(), (1000, 1000));
        // The place at 3000, 1000 of the picture.
        sight.toggle(Some((750.0, 250.0)));
        assert_eq!(sight.corner(), (750.0 - 3000.0, 250.0 - 1000.0));
        assert_eq!(sight.beyond(), (true, true));
        sight.pan(1e6, -1e6);
        assert_eq!(sight.corner(), (-3000.0, 0.0));
        sight.pan(-10.0, 20.0);
        assert_eq!(sight.corner(), (-2990.0, -20.0));
    }

    #[test]
    fn what_is_transparent_shows_squares() {
        let clear = Raster {
            width: 2,
            height: 1,
            pixels: vec![0, 0x8080_8080],
        };
        let out = drawn(&Sight::new((2, 1), Turn::default(), (2, 1)), &clear);
        assert_eq!(out[0], 0xC8C8C8);
        assert_eq!(out[1], 0xE4E4E4);
        let mixed = Raster {
            width: 2,
            height: 1,
            pixels: vec![0xFF00_0000, 0xFFFF_FFFF],
        };
        // In the middle between two pixels, and both of them in one.
        assert_eq!(mixed.between(1.0, 0.5), 0xFF7F_7F7F);
        let whole = [(2.0, 0.0), (0.0, 1.0)];
        assert_eq!(mixed.average((1.0, 0.5), whole, 2), 0xFF7F_7F7F);
    }

    #[test]
    fn a_smaller_raster_stands_for_the_whole_picture() {
        let mut sight = Sight::new((600, 400), Turn::default(), (600, 400));
        sight.zoom(true, None);
        let out = drawn(&sight, &small());
        assert_eq!(out.len(), 600 * 400);
        assert!(out.iter().all(|&pixel| (1..=6).contains(&pixel)));
        // Nothing to draw, or nowhere.
        assert!(drawn(&sight, &Raster::default()).iter().all(|&p| p == 0));
        sight.set_area((0, 0));
        assert!(drawn(&sight, &small()).is_empty());
    }
}
