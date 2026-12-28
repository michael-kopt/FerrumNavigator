//! Decodes pictures with what Windows has for that (WIC): its own decoders,
//! and those of Microsoft's extensions from the Store where one is needed.
//!
//! The file is read through a stream of ours, so that one in an archive or
//! from a device is a picture like any other, and so that decoding ends when
//! nobody waits for it any more.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ferrum_core::edit::bytes::Source;
use ferrum_core::picture::{Kind, Raster, Sight, Turn};
use ferrum_core::tuning;
use windows::Win32::Foundation::{
    E_ABORT, E_FAIL, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS,
    REGDB_E_CLASSNOTREG, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
    WINCODEC_ERR_COMPONENTINITIALIZEFAILURE, WINCODEC_ERR_COMPONENTNOTFOUND,
    WINCODEC_ERR_STREAMREAD,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA,
    IWICBitmapDecoder, IWICBitmapFrameDecode, IWICBitmapSource, IWICColorContext,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICColorContextProfile, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    ISequentialStream, ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG,
    STGC, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::core::{HRESULT, HSTRING, Interface, Ref, Result, implement, w};

/// "No suitable transform was found", when HEVC or AV1 is missing.
const MF_E_TOPO_CODEC_NOT_FOUND: HRESULT = HRESULT(0xC00D_5212_u32 as i32);
/// Pictures from this many pixels on are first shown by the small one that
/// cameras store with them.
const LARGE: u64 = 6_000_000;

/// One at a time: a key held down goes past many pictures, and each may take
/// hundreds of MB while it is decoded.
static DECODING: Mutex<()> = Mutex::new(());

pub struct Decoded {
    /// The true size, as in the file.
    pub size: (u32, u32),
    pub turn: Turn,
    pub raster: Raster,
    /// Only the small picture that is stored with it.
    pub preview: bool,
}

/// Why a picture cannot be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub text: String,
    /// The extension in the Microsoft Store that is missing.
    pub store: Option<&'static str>,
}

impl Trouble {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            store: None,
        }
    }

    /// `opened` when Windows knew the format of the file at least.
    fn new(kind: Kind, error: &windows::core::Error, opened: bool) -> Self {
        let code = error.code();
        let missing = [
            WINCODEC_ERR_COMPONENTNOTFOUND,
            WINCODEC_ERR_COMPONENTINITIALIZEFAILURE,
            REGDB_E_CLASSNOTREG,
            MF_E_TOPO_CODEC_NOT_FOUND,
        ]
        .contains(&code);
        let extension = Extension::of(kind, opened);
        // Windows has several errors for that, and not one that is certain.
        let absent = |one: &&Extension| missing || one.is_installed() == Some(false);
        let name = kind.name();
        if let Some(Extension { title, product, .. }) = extension.as_ref().filter(absent) {
            let are = if title.ends_with('s') { "are" } else { "is" };
            return Self {
                text: format!(
                    "Windows cannot show {name} pictures: the {title} {are} not installed."
                ),
                store: Some(product),
            };
        }
        // What the decoders of pictures and of video say about the bytes, but
        // not that they could not be read.
        let of_picture =
            matches!(code.0 as u32 >> 16, 0x8898 | 0xC00D) && code != WINCODEC_ERR_STREAMREAD;
        Self::plain(match () {
            _ if missing => format!("Windows cannot show this {name} picture."),
            _ if of_picture => "This picture is damaged or not complete.".to_owned(),
            _ if code == E_OUTOFMEMORY => "There is not enough memory for this picture.".to_owned(),
            _ => format!("This picture cannot be shown: {}", error.message()),
        })
    }
}

/// What Microsoft offers in its Store for a format.
struct Extension {
    title: &'static str,
    product: &'static str,
    /// The names of its packages, any of which will do.
    packages: &'static [&'static str],
}

impl Extension {
    fn of(kind: Kind, opened: bool) -> Option<Self> {
        let (title, product, packages): (_, _, &[&str]) = match kind {
            Kind::Heic | Kind::Avif if !opened => (
                "HEIF Image Extensions",
                "9PMMSR1CGPWG",
                &["HEIFImageExtension"],
            ),
            Kind::Heic => (
                "HEVC Video Extensions",
                "9NMZLZ57R3T7",
                // Bought, or from the maker of the computer.
                &["HEVCVideoExtensions", "HEVCVideoExtension"],
            ),
            Kind::Avif => (
                "AV1 Video Extension",
                "9MVZQVXJBQ9V",
                &["AV1VideoExtension"],
            ),
            Kind::WebP => (
                "WebP Image Extensions",
                "9PG2DK419DRG",
                &["WebpImageExtension"],
            ),
            Kind::Raw => (
                "Raw Image Extension",
                "9NCTDW2W1BH8",
                &["RawImageExtension"],
            ),
            Kind::JpegXl => ("JPEG XL Image Extension", "9MZPRTH5C0TB", &[]),
            _ => return None,
        };
        Some(Self {
            title,
            product,
            packages,
        })
    }

    /// `None` when Windows does not say, or the package is not known here.
    fn is_installed(&self) -> Option<bool> {
        let mut answers = self.packages.iter().map(|name| {
            let family = HSTRING::from(format!("Microsoft.{name}_8wekyb3d8bbwe"));
            let (mut count, mut length) = (0, 0);
            // SAFETY: only asks how many there are: valid out-parameters and
            // no room for their names.
            let result =
                unsafe { GetPackagesByPackageFamily(&family, &mut count, None, &mut length, None) };
            // With some there it says that there is no room.
            match result {
                ERROR_SUCCESS | ERROR_INSUFFICIENT_BUFFER => Some(count > 0),
                _ => None,
            }
        });
        let first = answers.next()?;
        answers.fold(first, |a, b| Some(a? || b?))
    }
}

/// How much of a picture is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// What fits into an area of the screen.
    Fit((u32, u32)),
    /// Every pixel, as far as there may be memory for it.
    All,
}

/// Ends the use of COM on this thread.
struct Com;

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: only made after CoInitializeEx succeeded on this thread.
        unsafe { CoUninitialize() };
    }
}

/// Decodes on this thread, which is one for that. `tell` may get a preview
/// first. `None` when `cancel` was set.
pub fn decode(
    source: Arc<dyn Source>,
    kind: Kind,
    want: Want,
    cancel: &Arc<AtomicBool>,
    tell: &dyn Fn(Decoded),
) -> Option<std::result::Result<Decoded, Trouble>> {
    let _turn = DECODING.lock().unwrap_or_else(PoisonError::into_inner);
    let stopped = || cancel.load(Ordering::Relaxed);
    if stopped() {
        return None;
    }
    // SAFETY: a thread of this module's caller, which is not in use for COM.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _com = com.is_ok().then_some(Com);
    let mut opened = false;
    let stream: IStream = Bytes {
        source,
        at: Mutex::new(0),
        cancel: cancel.clone(),
    }
    .into();
    let result = read(&stream, kind, want, &mut opened, &stopped, tell);
    if stopped() {
        return None;
    }
    Some(result.map_err(|error| Trouble::new(kind, &error, opened)))
}

fn read(
    stream: &IStream,
    kind: Kind,
    want: Want,
    opened: &mut bool,
    stopped: &dyn Fn() -> bool,
    tell: &dyn Fn(Decoded),
) -> Result<Decoded> {
    // SAFETY: COM calls on live objects of this thread; out-parameters are
    // valid.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromStream(
            stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        *opened = true;
        let (frame, size) = largest(&decoder)?;
        // These are turned by their decoders, whatever the camera's number says.
        let upright = matches!(kind, Kind::Heic | Kind::Avif | Kind::JpegXl);
        let turn = match orientation(&frame) {
            Some(number) if !upright => Turn::of_exif(number),
            _ => Turn::default(),
        };
        let (needed, preview) = match want {
            Want::Fit(area) => (
                Sight::new(size, turn, area).needed(),
                // Others make one from the whole picture, which takes as long.
                matches!(kind, Kind::Jpeg | Kind::Heic | Kind::Raw)
                    && u64::from(size.0) * u64::from(size.1) >= LARGE,
            ),
            Want::All => (within_memory(size), false),
        };
        if preview {
            let stored = frame.GetThumbnail().or_else(|_| decoder.GetPreview());
            let raster = stored.and_then(|stored| {
                let own = size_of_source(&stored)?;
                pixels(&factory, &stored, own, own, None)
            });
            // Some have bars, to fill a fixed size.
            if let Ok(raster) = raster
                && alike((raster.width, raster.height), size)
                && !stopped()
            {
                tell(Decoded {
                    size,
                    turn,
                    raster,
                    preview: true,
                });
            }
        }
        let profile = profile_of(&factory, &frame);
        let source: IWICBitmapSource = frame.cast()?;
        let mut raster = pixels(&factory, &source, size, needed, profile.as_ref());
        if raster.is_err() && profile.is_some() && !stopped() {
            // Not every profile suits its picture.
            raster = pixels(&factory, &source, size, needed, None);
        }
        Ok(Decoded {
            size,
            turn,
            raster: raster?,
            preview: false,
        })
    }
}

/// The size to decode at when all of it is wanted.
fn within_memory((width, height): (u32, u32)) -> (u32, u32) {
    let most = tuning::numbers().picture_mb as f64 * 1024.0 * 1024.0 / 4.0;
    let share = (most / (f64::from(width) * f64::from(height))).sqrt();
    if share >= 1.0 {
        return (width, height);
    }
    let side = |side: u32| ((f64::from(side) * share) as u32).max(1);
    (side(width), side(height))
}

/// Whether two sizes have the same shape, but for rounding.
fn alike(a: (u32, u32), b: (u32, u32)) -> bool {
    let shape = |(width, height): (u32, u32)| f64::from(width) / f64::from(height.max(1));
    (shape(a) / shape(b) - 1.0).abs() < 0.02
}

/// Files with icons have one for each size; others start with what matters.
///
/// # Safety
/// COM is in use on this thread.
unsafe fn largest(decoder: &IWICBitmapDecoder) -> Result<(IWICBitmapFrameDecode, (u32, u32))> {
    // SAFETY: calls on live objects of this thread.
    unsafe {
        let is_icon = decoder.GetContainerFormat()?
            == windows::Win32::Graphics::Imaging::GUID_ContainerFormatIco;
        let count = if is_icon { decoder.GetFrameCount()? } else { 1 };
        let mut best = None;
        for i in 0..count.max(1) {
            let frame = decoder.GetFrame(i)?;
            let size = size_of_source(&frame.cast()?)?;
            if best.as_ref().is_none_or(|&(_, most)| size > most) {
                best = Some((frame, size));
            }
        }
        best.ok_or_else(|| E_FAIL.into())
    }
}

/// # Safety
/// COM is in use on this thread.
unsafe fn size_of_source(source: &IWICBitmapSource) -> Result<(u32, u32)> {
    let (mut width, mut height) = (0, 0);
    // SAFETY: valid out-parameters.
    unsafe { source.GetSize(&mut width, &mut height)? };
    if width == 0 || height == 0 {
        return Err(windows::Win32::Foundation::WINCODEC_ERR_BADIMAGE.into());
    }
    Ok((width, height))
}

/// The number that a camera wrote about how it was held.
///
/// # Safety
/// COM is in use on this thread.
unsafe fn orientation(frame: &IWICBitmapFrameDecode) -> Option<u16> {
    let mut value = Default::default();
    // SAFETY: a static name and a valid out-parameter, which frees itself.
    unsafe {
        let reader = frame.GetMetadataQueryReader().ok()?;
        reader
            .GetMetadataByName(w!("System.Photo.Orientation"), &mut value)
            .ok()?;
    }
    u16::try_from(&value).ok()
}

/// The colors a picture is in, unless they are those of the screen anyway.
///
/// # Safety
/// COM is in use on this thread.
unsafe fn profile_of(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
) -> Option<IWICColorContext> {
    const ADOBE: u32 = 2;
    // SAFETY: the list has room for what is asked for, and each of it is a
    // live object to be filled.
    unsafe {
        let mut count = 0;
        frame.GetColorContexts(&mut [], &mut count).ok()?;
        let mut list = Vec::new();
        for _ in 0..count.min(8) {
            list.push(Some(factory.CreateColorContext().ok()?));
        }
        if list.is_empty() {
            return None;
        }
        frame.GetColorContexts(&mut list, &mut count).ok()?;
        let find = |wanted: &dyn Fn(&IWICColorContext) -> bool| {
            list.iter().flatten().find(|one| wanted(one)).cloned()
        };
        let is_profile = |one: &IWICColorContext| one.GetType() == Ok(WICColorContextProfile);
        find(&is_profile).or_else(|| {
            find(&|one| !is_profile(one) && one.GetExifColorSpace().is_ok_and(|n| n == ADOBE))
        })
    }
}

/// Makes a picture smaller, and gives its pixels in the colors of the screen.
///
/// # Safety
/// COM is in use on this thread.
unsafe fn pixels(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    size: (u32, u32),
    needed: (u32, u32),
    profile: Option<&IWICColorContext>,
) -> Result<Raster> {
    let (width, height) = needed;
    // SAFETY: calls on live objects of this thread; the buffer has the size
    // that is stated.
    unsafe {
        let mut source = source.clone();
        if size != needed {
            // Directly on the frame: many decoders can skip most of the work.
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, width, height, WICBitmapInterpolationModeFant)?;
            source = scaler.cast()?;
        }
        if let Some(profile) = profile {
            let screen = factory.CreateColorContext()?;
            screen.InitializeFromExifColorSpace(1)?;
            let colors = factory.CreateColorTransformer()?;
            colors.Initialize(&source, profile, &screen, &GUID_WICPixelFormat32bppBGRA)?;
            source = colors.cast()?;
        }
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &source,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let count = width as usize * height as usize;
        let mut pixels: Vec<u32> = Vec::new();
        pixels
            .try_reserve_exact(count)
            .map_err(|_| windows::core::Error::from(E_OUTOFMEMORY))?;
        pixels.resize(count, 0);
        // WIC counts the bytes of a buffer with 32 bits.
        let rows = (u32::MAX / 4 / width).min(1 << 14);
        for (i, part) in pixels
            .chunks_mut(rows as usize * width as usize)
            .enumerate()
        {
            let rect = windows::Win32::Graphics::Imaging::WICRect {
                X: 0,
                Y: i as i32 * rows as i32,
                Width: width as i32,
                Height: (part.len() / width as usize) as i32,
            };
            let bytes = std::slice::from_raw_parts_mut(part.as_mut_ptr().cast(), part.len() * 4);
            converter.CopyPixels(&rect, width * 4, bytes)?;
        }
        Ok(Raster {
            width,
            height,
            pixels,
        })
    }
}

/// What a decoder reads.
#[implement(IStream, ISequentialStream)]
struct Bytes {
    source: Arc<dyn Source>,
    at: Mutex<u64>,
    cancel: Arc<AtomicBool>,
}

impl ISequentialStream_Impl for Bytes_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_POINTER;
        }
        // It may be memory that nobody wrote to yet.
        // SAFETY: the caller has room for `cb` bytes there.
        let buf = unsafe {
            std::ptr::write_bytes(pv.cast::<u8>(), 0, cb as usize);
            std::slice::from_raw_parts_mut(pv.cast::<u8>(), cb as usize)
        };
        let mut at = self.at.lock().unwrap_or_else(PoisonError::into_inner);
        let read = if self.cancel.load(Ordering::Relaxed) {
            Err(E_ABORT)
        } else {
            self.source.read_at(*at, buf).map_err(|error| {
                let code = error
                    .raw_os_error()
                    .map(|code| HRESULT((0x8007_0000 | code as u32 & 0xFFFF) as i32));
                code.unwrap_or(E_FAIL)
            })
        };
        let count = *read.as_ref().unwrap_or(&0);
        *at += count as u64;
        if !pcbread.is_null() {
            // SAFETY: a valid out-parameter of the caller.
            unsafe { pcbread.write(count as u32) };
        }
        match read {
            Err(code) => code,
            Ok(count) if count < cb as usize => S_FALSE,
            Ok(_) => S_OK,
        }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Bytes_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, new: *mut u64) -> Result<()> {
        let mut at = self.at.lock().unwrap_or_else(PoisonError::into_inner);
        let start = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => self.source.len(),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *at = start
            .checked_add_signed(by)
            .ok_or(windows::core::Error::from(STG_E_INVALIDFUNCTION))?;
        if !new.is_null() {
            // SAFETY: a valid out-parameter of the caller.
            unsafe { new.write(*at) };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stat: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if stat.is_null() {
            return Err(E_POINTER.into());
        }
        let known = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.source.len(),
            ..Default::default()
        };
        // SAFETY: a valid out-parameter of the caller. There is no name.
        unsafe { stat.write(known) };
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        let at = *self.at.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(Bytes {
            source: self.source.clone(),
            at: Mutex::new(at),
            cancel: self.cancel.clone(),
        }
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_core::edit::bytes::Memory;
    use ferrum_core::picture::HEAD;
    use std::path::Path;
    use std::time::Instant;

    /// A BMP with 24 bits, whose rows go from the bottom to the top.
    fn bmp(width: u32, height: u32, color: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let stride = (width * 3).next_multiple_of(4);
        let mut bytes = b"BM".to_vec();
        for number in [54 + stride * height, 0, 54, 40, width, height, 1 | 24 << 16] {
            bytes.extend(number.to_le_bytes());
        }
        bytes.resize(54, 0);
        for y in (0..height).rev() {
            let start = bytes.len();
            for x in 0..width {
                let [r, g, b] = color(x, y);
                bytes.extend([b, g, r]);
            }
            bytes.resize(start + stride as usize, 0);
        }
        bytes
    }

    fn run(bytes: Vec<u8>, want: Want) -> std::result::Result<Decoded, Trouble> {
        let kind = Kind::of(&bytes[..HEAD.min(bytes.len())], Path::new("a")).unwrap();
        let cancel = Arc::default();
        decode(Arc::new(Memory(bytes)), kind, want, &cancel, &|_| ()).unwrap()
    }

    #[test]
    fn windows_decodes_from_our_stream() {
        let picture = bmp(5, 3, |x, y| [x as u8, y as u8, 9]);
        let all = run(picture.clone(), Want::All).unwrap();
        assert_eq!(all.size, (5, 3));
        assert_eq!(all.raster.pixels[0], 0xFF00_0009);
        assert_eq!(all.raster.pixels[14], 0xFF04_0209);
        let gray = bmp(400, 200, |_, _| [128; 3]);
        let small = run(gray, Want::Fit((100, 100))).unwrap();
        assert_eq!(small.size, (400, 200));
        assert_eq!((small.raster.width, small.raster.height), (100, 50));
        assert!(small.raster.pixels.iter().all(|&p| p == 0xFF80_8080));

        let cancel = Arc::new(AtomicBool::new(true));
        let source = Arc::new(Memory(picture));
        assert!(decode(source, Kind::Bmp, Want::All, &cancel, &|_| ()).is_none());
    }

    #[test]
    fn what_cannot_be_shown_is_told_apart() {
        let broken = run(b"\x89PNG\r\n\x1a\nand no more".to_vec(), Want::All);
        let broken = broken.err().unwrap();
        assert_eq!(
            broken,
            Trouble::plain("This picture is damaged or not complete.")
        );
        let missing = |kind, opened| {
            let error = WINCODEC_ERR_COMPONENTNOTFOUND.into();
            Trouble::new(kind, &error, opened)
        };
        let heic = missing(Kind::Heic, true);
        assert_eq!(
            heic.text,
            "Windows cannot show HEIC pictures: the HEVC Video Extensions are not installed."
        );
        assert_eq!(missing(Kind::Heic, false).store, Some("9PMMSR1CGPWG"));
        let raw = missing(Kind::Raw, false).text;
        assert!(
            raw.ends_with("the Raw Image Extension is not installed."),
            "{raw}"
        );
        assert_eq!(missing(Kind::Png, false).store, None);
        // A package that nobody has, whatever Windows said about the file.
        let nobody = Extension {
            title: "",
            product: "",
            packages: &["NoSuchImageExtension"],
        };
        assert_eq!(nobody.is_installed(), Some(false));
    }

    #[test]
    fn memory_has_a_limit() {
        assert_eq!(within_memory((12_000, 9_000)), (12_000, 9_000));
        let (width, height) = within_memory((60_000, 30_000));
        assert!(u64::from(width) * u64::from(height) * 4 <= 1024 * 1024 * 1024);
        assert_eq!(width / height, 2);
    }

    /// Set `FERRUM_PICTURES` to a folder to see how its pictures do.
    #[test]
    fn pictures_of_a_folder() {
        let Some(folder) = std::env::var_os("FERRUM_PICTURES") else {
            return;
        };
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            let (path, bytes) = (entry.path(), std::fs::read(entry.path()).unwrap());
            let installed = |kind| Extension::of(kind, true).map(|one| one.is_installed());
            let Some(kind) = Kind::of(&bytes[..HEAD.min(bytes.len())], &path) else {
                continue;
            };
            for want in [Want::Fit((1500, 1000)), Want::All] {
                let source = Arc::new(Memory(bytes.clone()));
                let start = Instant::now();
                let preview = |_| println!("  preview {} ms", start.elapsed().as_millis());
                let result = decode(source, kind, want, &Arc::default(), &preview).unwrap();
                let result = result.map(|d| {
                    let middle = d.raster.pixels[d.raster.pixels.len() / 2];
                    (d.size, d.turn, d.raster, format!("{middle:08X}"))
                });
                let (name, took) = (path.file_name().unwrap(), start.elapsed().as_millis());
                println!(
                    "{name:?} {} {:?} {took} ms: {result:?}",
                    kind.name(),
                    installed(kind)
                );
            }
        }
    }
}
