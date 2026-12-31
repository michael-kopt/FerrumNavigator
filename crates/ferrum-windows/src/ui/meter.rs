//! How fast a job is, how long it still takes, and the bar that shows both.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::app::panel_view::Palette;
use ferrum_core::tuning;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, COLOR_BTNSHADOW, CreateSolidBrush, DeleteObject, EndPaint, FillRect, FrameRect,
    GetSysColorBrush, PAINTSTRUCT,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// Parts of the bar that each remember a speed.
const PARTS: usize = 250;
/// Less than this says nothing about the speed.
const LEAST: Duration = Duration::from_millis(250);

/// The time left is reckoned from more than the speed shown, so that it does
/// not jump about.
fn long() -> Duration {
    Duration::from_secs(tuning::numbers().time_left_seconds)
}

#[derive(Debug, Default)]
pub struct Meter {
    /// When how many bytes were done, the latest last.
    samples: VecDeque<(Instant, u64)>,
    /// Bytes per second while each part of the bar was filled.
    speeds: Vec<f64>,
}

impl Meter {
    /// Notes that `bytes` were done at `now`, which is `share` (0 to 1) of
    /// the work.
    pub fn note(&mut self, now: Instant, bytes: u64, share: f64) {
        self.samples
            .retain(|(at, _)| now.duration_since(*at) <= long());
        self.samples.push_back((now, bytes));
        let filled = (share.clamp(0.0, 1.0) * PARTS as f64) as usize;
        let speed = self.speed().unwrap_or(0.0);
        // The first ones were passed before anything was known.
        if speed > 0.0 {
            for early in self.speeds.iter_mut().filter(|s| **s == 0.0) {
                *early = speed;
            }
        }
        if filled > self.speeds.len() {
            self.speeds.resize(filled, speed);
        }
    }

    /// Forgets the speed, after a pause, but not the bar.
    pub fn restart(&mut self) {
        self.samples.clear();
    }

    fn over(&self, span: Duration) -> Option<f64> {
        let &(end, bytes) = self.samples.back()?;
        let from = self
            .samples
            .iter()
            .find(|(at, _)| end.duration_since(*at) <= span)?;
        let time = end.duration_since(from.0);
        (time >= LEAST).then(|| bytes.saturating_sub(from.1) as f64 / time.as_secs_f64())
    }

    /// Bytes per second just now.
    pub fn speed(&self) -> Option<f64> {
        self.over(Duration::from_secs(tuning::numbers().speed_seconds))
    }

    /// Seconds that `rest` bytes still take.
    pub fn left(&self, rest: u64) -> Option<u64> {
        let speed = self.over(long()).filter(|speed| *speed >= 1.0)?;
        Some((rest as f64 / speed).ceil() as u64)
    }

    /// Paints the bar: green as far as the work is, darker up to the speed
    /// at that point.
    pub fn paint(&self, bar: HWND, share: f64) {
        let mut paint = PAINTSTRUCT::default();
        let mut area = RECT::default();
        // SAFETY: paints a live window of this thread; the brushes made here
        // are deleted, those of the system must not be.
        unsafe {
            let hdc = BeginPaint(bar, &mut paint);
            let _ = GetClientRect(bar, &mut area);
            FrameRect(hdc, &area, GetSysColorBrush(COLOR_BTNSHADOW));
            let empty = CreateSolidBrush(crate::ui::skin::palette().window);
            let (left, right) = (area.left + 1, area.right - 1);
            let (top, bottom) = (area.top + 1, area.bottom - 1);
            let width = f64::from((right - left).max(0));
            let end = left + (width * share.clamp(0.0, 1.0)).round() as i32;
            let shade = usize::from(crate::ui::skin::palette().is_dark());
            let colors = &tuning::get().colors[shade];
            let brush = |color| CreateSolidBrush(Palette::from_rgb(color));
            let (speed, done) = (brush(colors.speed), brush(colors.done));
            let most = self.speeds.iter().copied().fold(0.0, f64::max);
            let at = |part: usize| left + (width * part as f64 / PARTS as f64).round() as i32;
            let mut x = left;
            let mut part = 0;
            while x < end {
                let next = if part + 1 < self.speeds.len() {
                    at(part + 1).min(end)
                } else {
                    end
                };
                let here = self.speeds.get(part).or(self.speeds.last());
                // Some room above, and never quite nothing.
                let height = match here {
                    Some(here) if most > 0.0 => 0.1 + 0.75 * here / most,
                    _ => 1.0,
                };
                let line = bottom - (f64::from(bottom - top) * height).round() as i32;
                let column = RECT {
                    left: x,
                    top,
                    right: next,
                    bottom,
                };
                FillRect(
                    hdc,
                    &RECT {
                        bottom: line,
                        ..column
                    },
                    done,
                );
                FillRect(
                    hdc,
                    &RECT {
                        top: line,
                        ..column
                    },
                    speed,
                );
                x = next.max(x);
                part += 1;
            }
            let rest = RECT {
                left: end,
                top,
                right,
                bottom,
            };
            FillRect(hdc, &rest, empty);
            let _ = DeleteObject(empty.into());
            let _ = DeleteObject(speed.into());
            let _ = DeleteObject(done.into());
            let _ = EndPaint(bar, &paint);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_speed_and_time_left() {
        let start = Instant::now();
        let mut meter = Meter::default();
        let at = |ms| start + Duration::from_millis(ms);
        meter.note(at(0), 0, 0.0);
        assert_eq!(meter.speed(), None);
        for tenth in 1..=100u64 {
            meter.note(at(tenth * 100), tenth * 1000, tenth as f64 / 200.0);
        }
        assert!((meter.speed().unwrap() - 10_000.0).abs() < 1.0);
        assert_eq!(meter.left(100_000), Some(10));
        assert_eq!(meter.speeds.len(), PARTS / 2);
        assert!(meter.speeds.iter().all(|s| *s > 9_000.0));
        // Standing still shows at once, in the time left somewhat later.
        for tenth in 101..=130u64 {
            meter.note(at(tenth * 100), 100_000, 0.5);
        }
        assert_eq!(meter.speed(), Some(0.0));
        assert!(meter.left(100_000).is_some_and(|s| s > 10));
        meter.restart();
        assert_eq!((meter.speed(), meter.left(1)), (None, None));
        assert_eq!(meter.speeds.len(), PARTS / 2);
    }
}
