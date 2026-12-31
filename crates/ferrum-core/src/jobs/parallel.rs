//! What may be done at the same time: files of one copy, and transfers of the
//! queue.
//!
//! Only servers gain from it, because most of the time there is spent waiting
//! for answers. Disks are faster with one thing after the other.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Files under way beyond the first of each copy, in the whole program.
static TAKEN: AtomicUsize = AtomicUsize::new(0);

/// The right to copy one more file while others are under way. All copies
/// share them, so that several at a time do not flood a server.
#[derive(Debug)]
pub(crate) struct Seat(&'static AtomicUsize);

impl Seat {
    /// `None` when all are taken.
    pub fn take(at_once: usize) -> Option<Self> {
        Self::take_of(&TAKEN, at_once)
    }

    fn take_of(taken: &'static AtomicUsize, at_once: usize) -> Option<Self> {
        let one_more = |now| (now + 1 < at_once).then_some(now + 1);
        let took = taken.try_update(Ordering::Relaxed, Ordering::Relaxed, one_more);
        took.is_ok().then(|| Self(taken))
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// What a transfer touches.
#[derive(Debug, Clone, Default)]
pub struct Work {
    /// The items it takes, and those it makes or replaces.
    pub sources: Vec<PathBuf>,
    pub targets: Vec<PathBuf>,
    /// The sources go away.
    pub moves: bool,
    /// One end is on a server.
    pub afar: bool,
}

#[derive(Debug, Clone)]
pub struct Queued {
    pub work: Work,
    pub waiting: bool,
}

/// Which of the transfers, in their order, may start now. Those among disks
/// go one after the other, as do two that touch the same items.
pub fn next(all: &[Queued], at_once: usize) -> Vec<usize> {
    let mut running = all.iter().filter(|one| !one.waiting).count();
    let mut near = all.iter().any(|one| !one.waiting && !one.work.afar);
    let mut found = Vec::new();
    for (index, one) in all.iter().enumerate().filter(|(_, one)| one.waiting) {
        if running >= at_once {
            break;
        }
        if near && !one.work.afar {
            continue;
        }
        // Also of those that wait: what was asked for first comes first. And
        // of those after it, which were started by hand.
        let mut others = all.iter().enumerate();
        if others.any(|(other, that)| {
            other != index && (other < index || !that.waiting) && clash(&that.work, &one.work)
        }) {
            continue;
        }
        near |= !one.work.afar;
        running += 1;
        found.push(index);
    }
    found
}

/// Whether one changes what the other reads or writes.
fn clash(a: &Work, b: &Work) -> bool {
    changes(a, b) || changes(b, a)
}

fn changes(a: &Work, b: &Work) -> bool {
    let gone = a.sources.iter().filter(|_| a.moves);
    let changed: Vec<PathBuf> = a.targets.iter().chain(gone).map(|p| lower(p)).collect();
    let used: Vec<PathBuf> = b
        .sources
        .iter()
        .chain(&b.targets)
        .map(|p| lower(p))
        .collect();
    within(&changed, &used) || within(&used, &changed)
}

/// Whether one of `items` is one of `places` or inside of it.
fn within(items: &[PathBuf], places: &[PathBuf]) -> bool {
    let places: HashSet<&Path> = places.iter().map(|p| &**p).collect();
    let mut all = items.iter().flat_map(|item| item.ancestors());
    all.any(|path| places.contains(path))
}

/// `a` and `A` may be two names; then one waits without need.
fn lower(path: &Path) -> PathBuf {
    path.to_string_lossy().to_lowercase().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(sources: &[&str], targets: &[&str], afar: bool) -> Work {
        let paths = |all: &[&str]| all.iter().map(PathBuf::from).collect();
        Work {
            sources: paths(sources),
            targets: paths(targets),
            moves: false,
            afar,
        }
    }

    fn queue(all: &[(&Work, bool)]) -> Vec<Queued> {
        let one = |&(work, waiting): &(&Work, bool)| Queued {
            work: work.clone(),
            waiting,
        };
        all.iter().map(one).collect()
    }

    #[test]
    fn those_with_servers_start_together_up_to_the_limit() {
        let up = |name: &str| work(&[&format!("c/{name}")], &[&format!("s/{name}")], true);
        let (a, b, c) = (up("a"), up("b"), up("c"));
        let all = queue(&[(&a, true), (&b, true), (&c, true)]);
        assert_eq!(next(&all, 2), [0, 1]);
        assert_eq!(next(&all, 1), [0]);
        assert_eq!(next(&queue(&[(&a, false), (&b, true), (&c, true)]), 2), [1]);
        assert_eq!(next(&queue(&[(&a, false), (&b, false), (&c, true)]), 2), []);
    }

    #[test]
    fn those_among_disks_go_one_after_the_other() {
        let near = |name: &str| work(&[&format!("c/{name}")], &[&format!("d/{name}")], false);
        let (a, b, far) = (near("a"), near("b"), work(&["c/x"], &["s/x"], true));
        assert_eq!(
            next(&queue(&[(&a, true), (&b, true), (&far, true)]), 3),
            [0, 2]
        );
        assert_eq!(next(&queue(&[(&a, false), (&b, true)]), 3), []);
        assert_eq!(next(&queue(&[(&far, false), (&b, true)]), 3), [1]);
    }

    #[test]
    fn what_needs_the_one_before_waits_for_it() {
        let up = work(&["c/dir"], &["s/dir"], true);
        let starts = |second: &Work, first_waits: bool| {
            next(&queue(&[(&up, first_waits), (second, true)]), 4).contains(&1)
        };
        // It takes what has just arrived, or a file in it, or a folder around it.
        for source in ["s/dir", "S/Dir/sub/x", "s"] {
            let after = work(&[source], &["t/y"], true);
            assert!(!starts(&after, true) && !starts(&after, false), "{source}");
        }
        // Reading the same is no problem, unless it goes away.
        let mut same = work(&["c/dir/x"], &["t/x"], true);
        assert!(starts(&same, false));
        same.moves = true;
        assert!(!starts(&same, false));
        // Into the same one.
        assert!(!starts(&work(&["e/dir"], &["s/dir"], true), false));
        assert!(starts(&work(&["e/dir2"], &["s/dir2"], true), false));
        // One that was started by hand, before its turn.
        let all = queue(&[(&work(&["s/dir"], &["t/y"], true), true), (&up, false)]);
        assert_eq!(next(&all, 4), []);
    }

    #[test]
    fn copies_share_their_seats() {
        static TAKEN: AtomicUsize = AtomicUsize::new(0);
        let take = || Seat::take_of(&TAKEN, 3);
        let (first, second) = (take(), take());
        assert!(first.is_some() && second.is_some() && take().is_none());
        drop(first);
        assert!(take().is_some());
        assert!(Seat::take_of(&TAKEN, 1).is_none());
    }
}
