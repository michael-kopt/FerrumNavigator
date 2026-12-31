//! Questions to the disk from the UI thread. A server or a network drive
//! that does not answer blocks them for 20 seconds and more, so the window
//! waits only briefly. What takes longer is left to the panel's loader, which
//! works in the background and says what is wrong.

use ferrum_core::tuning;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// The answer of `ask`, or `None` when it takes too long. `ask` then runs to
/// its end on its thread, unheard.
pub fn in_time<T: Send + 'static>(ask: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    within(tuning::ms(tuning::numbers().drive_answer_ms), ask)
}

/// The same with another limit.
pub fn within<T: Send + 'static>(
    limit: Duration,
    ask: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tell, answer) = mpsc::channel();
    let asked = thread::Builder::new()
        .name("probe".to_owned())
        .spawn(move || drop(tell.send(ask())));
    asked.ok()?;
    answer.recv_timeout(limit).ok()
}

/// Whether `path` is known not to be a folder. No answer in time is not a no.
pub fn is_no_folder(path: &Path) -> bool {
    let path = path.to_path_buf();
    in_time(move || path.is_dir()) == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_late_answer_is_not_waited_for() {
        assert_eq!(in_time(|| 7), Some(7));
        let started = Instant::now();
        let late = in_time(|| thread::sleep(Duration::from_secs(3)));
        assert_eq!(late, None);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn only_a_clear_no_counts() {
        let here = std::env::current_dir().unwrap();
        assert!(!is_no_folder(&here));
        assert!(is_no_folder(&here.join("Cargo.toml")));
        assert!(is_no_folder(&here.join("not there")));
    }
}
