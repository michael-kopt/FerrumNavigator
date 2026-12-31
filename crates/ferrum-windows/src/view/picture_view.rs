//! A picture in a window of [`crate::view::editor`]: what of it is decoded and
//! what is seen. Decoding has a thread, which posts its results to the
//! window; everything else runs on the UI thread.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use ferrum_core::edit::bytes::Source;
use ferrum_core::picture::{Kind, Raster, Sight};
use ferrum_core::text::group_digits;
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HDC, SetDIBitsToDevice,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer, WM_APP};

use crate::view::editor::post;
use crate::view::picture::{self, Decoded, Trouble, Want};

/// A picture is decoded, or not: wParam is the number of the attempt, lParam
/// a `Box<Outcome>`.
pub const WM_APP_PICTURE: u32 = WM_APP + 64;
/// The window has kept its size for a moment.
pub const TIMER_FIT: usize = 3;
/// What was there before is no longer shown while the next one is decoded.
pub const TIMER_LATE: usize = 4;

pub type Outcome = std::result::Result<Decoded, Trouble>;

/// What the picture before this one leaves on the screen for a moment, so
/// that nothing flickers.
type Before = (Sight, Raster);

struct Job {
    number: usize,
    cancel: Arc<AtomicBool>,
    want: Want,
}

pub struct Picture {
    hwnd: HWND,
    source: Arc<dyn Source>,
    kind: Kind,
    area: Cell<(u32, u32)>,
    /// Once the size of the picture is known.
    sight: Cell<Option<Sight>>,
    /// As large as it fits into the window.
    small: RefCell<Raster>,
    /// Every pixel, once one zoomed in.
    whole: RefCell<Option<Raster>>,
    job: RefCell<Option<Job>>,
    trouble: RefCell<Option<Trouble>>,
    before: RefCell<Option<Before>>,
    /// The pixels on the screen, kept for their memory.
    drawn: RefCell<Vec<u32>>,
}

impl Drop for Picture {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Picture {
    pub fn new(hwnd: HWND, source: Arc<dyn Source>, kind: Kind, before: Option<Self>) -> Self {
        let before = before.and_then(|old| {
            let sight = old.sight.get()?;
            Some((sight, old.small.take()))
        });
        Self {
            hwnd,
            source,
            kind,
            area: Cell::new((0, 0)),
            sight: Cell::new(None),
            small: RefCell::default(),
            whole: RefCell::new(None),
            job: RefCell::new(None),
            trouble: RefCell::new(None),
            before: RefCell::new(before),
            drawn: RefCell::default(),
        }
    }

    fn stop(&self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn trouble(&self) -> Option<Trouble> {
        self.trouble.borrow().clone()
    }

    fn timer(&self, id: usize, ms: u32) {
        // SAFETY: a timer of the live window that has this picture.
        unsafe { SetTimer(Some(self.hwnd), id, ms, None) };
    }

    fn end_timer(&self, id: usize) {
        // SAFETY: a timer of the live window that has this picture.
        let _ = unsafe { KillTimer(Some(self.hwnd), id) };
    }

    /// The room for it changed.
    pub fn set_area(&self, area: (u32, u32)) {
        if self.area.replace(area) == area {
            return;
        }
        if let Some(mut sight) = self.sight.get() {
            sight.set_area(area);
            self.sight.set(Some(sight));
            self.timer(TIMER_FIT, 150);
        }
    }

    /// Starts to decode what the window has use for, if it is not there.
    pub fn fetch(&self) {
        self.end_timer(TIMER_FIT);
        let want = match self.sight.get() {
            None => {
                self.timer(TIMER_LATE, 250);
                Want::Fit(self.area.get())
            }
            Some(sight) => {
                let small = self.small.borrow();
                let (needed, have) = (sight.needed(), (small.width, small.height));
                if sight.fits() {
                    if needed == have {
                        return;
                    }
                    Want::Fit(self.area.get())
                } else {
                    let enough = needed.0 <= have.0 && needed.1 <= have.1;
                    if enough || self.whole.borrow().is_some() {
                        return;
                    }
                    Want::All
                }
            }
        };
        if self.trouble.borrow().is_some() || self.area.get().0 == 0 || self.area.get().1 == 0 {
            return;
        }
        let same = |job: &Job| job.want == want;
        if self.job.borrow().as_ref().is_some_and(same) {
            return;
        }
        self.stop();
        static COUNT: AtomicUsize = AtomicUsize::new(1);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        let (source, kind) = (self.source.clone(), self.kind);
        let (target, stopped) = (self.hwnd.0 as usize, cancel.clone());
        let started = thread::Builder::new()
            .name("picture".into())
            .spawn(move || {
                let tell = |outcome: Outcome| post(target, WM_APP_PICTURE, number, outcome);
                let first = |decoded| tell(Ok(decoded));
                if let Some(outcome) = picture::decode(source, kind, want, &stopped, &first) {
                    tell(outcome);
                }
            });
        match started {
            Ok(_) => {
                self.job.replace(Some(Job {
                    number,
                    cancel,
                    want,
                }));
            }
            Err(error) => {
                self.trouble.replace(Some(Trouble {
                    text: format!("This picture cannot be shown: {error}"),
                    store: None,
                }));
            }
        }
    }

    /// Takes what a thread decoded. `false` when it was for something else.
    pub fn take(&self, number: usize, outcome: Outcome) -> bool {
        let want = match self.job.borrow().as_ref() {
            Some(job) if job.number == number => job.want,
            _ => return false,
        };
        let preview = outcome.as_ref().is_ok_and(|decoded| decoded.preview);
        if !preview {
            self.job.take();
        }
        self.late();
        match outcome {
            // What is on the screen already stays there.
            Err(_) if self.sight.get().is_some() && want == Want::All => {
                self.whole.replace(Some(self.small.borrow().clone()));
            }
            Err(trouble) => {
                self.trouble.replace(Some(trouble));
            }
            Ok(decoded) => {
                if self.sight.get().is_none() {
                    let sight = Sight::new(decoded.size, decoded.turn, self.area.get());
                    self.sight.set(Some(sight));
                }
                if want == Want::All {
                    self.whole.replace(Some(decoded.raster));
                } else {
                    self.small.replace(decoded.raster);
                }
                if !preview {
                    // One may have zoomed or turned it meanwhile.
                    self.fetch();
                }
            }
        }
        true
    }

    /// Ends showing what was there before.
    pub fn late(&self) {
        self.end_timer(TIMER_LATE);
        self.before.take();
    }

    /// Changes what is seen of the picture. `false` while there is none.
    pub fn change(&self, work: impl FnOnce(&mut Sight)) -> bool {
        let Some(mut sight) = self.sight.get() else {
            return false;
        };
        work(&mut sight);
        self.sight.set(Some(sight));
        self.fetch();
        true
    }

    /// Whether there is more of it to the sides, and above or below.
    pub fn beyond(&self) -> (bool, bool) {
        self.sight
            .get()
            .map_or((false, false), |sight| sight.beyond())
    }

    /// Format and size, and how large it is shown.
    pub fn words(&self) -> [String; 2] {
        let Some(sight) = self.sight.get() else {
            return [self.kind.name().to_owned(), String::new()];
        };
        let (width, height) = sight.size();
        let [width, height] = [width, height].map(|side| group_digits(u64::from(side), ","));
        let percent = sight.scale() * 100.0;
        let percent = if percent < 10.0 {
            format!("{percent:.1}%")
        } else {
            format!("{percent:.0}%")
        };
        [
            format!("{} · {width} × {height}", self.kind.name()),
            percent,
        ]
    }

    /// Whether anything is still to come.
    pub fn is_loading(&self) -> bool {
        self.job.borrow().is_some()
    }

    /// Draws it at a place of a device context, on this ground.
    pub fn paint(&self, dc: HDC, top: i32, ground: COLORREF) {
        let (width, height) = self.area.get();
        // From 0x00BBGGRR.
        let ground = ground.0.swap_bytes() >> 8;
        let mut out = self.drawn.borrow_mut();
        let before = self.before.borrow();
        let (small, whole) = (self.small.borrow(), self.whole.borrow());
        match (self.sight.get(), before.as_ref()) {
            (Some(sight), _) => {
                let raster = whole.as_ref().filter(|_| !sight.fits()).unwrap_or(&small);
                sight.draw(raster, ground, &mut out);
            }
            (None, Some((sight, raster))) => {
                let mut sight = *sight;
                sight.set_area((width, height));
                sight.draw(raster, ground, &mut out);
            }
            (None, None) => {
                out.clear();
                out.resize(width as usize * height as usize, ground);
            }
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // The rows go down.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: a live DC of the caller; there are as many pixels as the
        // header says.
        unsafe {
            SetDIBitsToDevice(
                dc,
                0,
                top,
                width,
                height,
                0,
                0,
                0,
                height,
                out.as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
            );
        }
    }
}
