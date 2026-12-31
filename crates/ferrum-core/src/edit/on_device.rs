//! Files that are edited on a phone or another device: out of it into memory,
//! and back beside the old file, which goes last.

use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use super::bytes::{Source, Stamp};
use super::document::Content;
use super::save::{Failure, Progress, Reading};
use crate::remote::device::{self, Contents};

/// The state of a file on a device. `None` when it is not there.
pub fn stamp(path: &Path) -> io::Result<Option<Stamp>> {
    Ok(device::stat(path)?.map(|entry| Stamp {
        len: entry.size(),
        modified: entry.modified(),
    }))
}

/// Puts a revision in the place of the file at `path`, as
/// [`super::save::save`] does for others.
pub fn save(
    content: &Content,
    path: &Path,
    expected: Option<Stamp>,
    progress: &Progress,
) -> Result<Stamp, Failure> {
    if device::abilities(path).far {
        let mut from = Reading {
            content,
            progress: &Progress::default(),
            at: 0,
        };
        return save_there(&mut from, content.len(), path, expected, progress);
    }
    let changed = || -> io::Result<bool> {
        let now = stamp(path)?;
        Ok(expected.is_some() && now.is_some() && now != expected)
    };
    if changed()? {
        return Err(Failure::Changed);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut beside = path.to_path_buf();
    for number in 1.. {
        beside.set_file_name(format!("{name}.new{number}"));
        if device::stat(&beside)?.is_none() {
            break;
        }
    }
    let mut from = Reading {
        content,
        progress,
        at: 0,
    };
    let written = device::write(&beside, content.len(), Some(SystemTime::now()), &mut from);
    if progress.cancel.load(Ordering::Relaxed) {
        if written.is_ok() {
            let _ = device::remove(&beside);
        }
        return Err(Failure::Cancelled);
    }
    written?;
    if changed()? {
        let _ = device::remove(&beside);
        return Err(Failure::Changed);
    }
    if let Err(error) = device::rename(&beside, path, true) {
        // It may be all there is.
        if stamp(path).is_ok_and(|there| there.is_some()) {
            let _ = device::remove(&beside);
        }
        return Err(Failure::Failed(error.to_string()));
    }
    stamp(path)?.ok_or_else(|| Failure::Failed("the device does not show the file".into()))
}

/// Contents that can be stopped, and tell how far they are. What replaces the
/// only file there is must not be stopped: it has to come to its end.
struct Stoppable<'a>(&'a mut dyn Contents, &'a Progress);

impl io::Read for Stoppable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("Stopped."));
        }
        let count = self.0.read(buf)?;
        self.1.done.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

impl io::Seek for Stoppable<'_> {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let at = self.0.seek(to)?;
        self.1.done.store(at, Ordering::Relaxed);
        Ok(at)
    }
}

/// Puts `size` bytes into the file at `path` on a server. It stays the same
/// file, with its owner, all rights (also those that cannot be seen from here),
/// and its other names. Because that may break off half way, a whole copy is
/// put beside it first, where that is allowed; it goes at the end.
pub fn save_there(
    from: &mut dyn Contents,
    size: u64,
    path: &Path,
    expected: Option<Stamp>,
    progress: &Progress,
) -> Result<Stamp, Failure> {
    let stopped = || progress.cancel.load(Ordering::Relaxed);
    let before = stamp(path)?;
    let changed = |now: Option<Stamp>| expected.is_some() && now.is_some() && now != expected;
    if changed(before) {
        return Err(Failure::Changed);
    }
    let gone = || Failure::Failed(format!("the {} does not show the file", device::word(path)));
    if before.is_none() {
        // Someone deleted it, or it has a new name.
        let written = device::write(path, size, None, &mut Stoppable(from, progress));
        if written.is_err() || stopped() {
            if !matches!(&written, Err(e) if e.kind() == io::ErrorKind::AlreadyExists) {
                let _ = device::remove(path);
            }
            written?;
            return Err(Failure::Cancelled);
        }
        return stamp(path)?.ok_or_else(gone);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut beside = path.to_path_buf();
    for number in 1.. {
        // Hidden, and with another ending, so that no program there takes it
        // for one of its files.
        beside.set_file_name(format!(".{name}.new{number}"));
        if device::stat(&beside)?.is_none() {
            break;
        }
    }
    let whole = !device::abilities(path).shows_parts;
    let mut write_beside = || match whole {
        true => Err(io::ErrorKind::PermissionDenied.into()),
        false => device::write_private(&beside, size, &mut Stoppable(from, progress)),
    };
    let spare = match write_beside() {
        Ok(()) => true,
        // Files may be written there, but not made.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied && !stopped() => false,
        Err(error) => {
            if error.kind() != io::ErrorKind::AlreadyExists {
                let _ = device::remove(&beside);
            }
            return Err(match stopped() {
                true => Failure::Cancelled,
                false => Failure::Failed(error.to_string()),
            });
        }
    };
    let drop_spare = || {
        if spare {
            let _ = device::remove(&beside);
        }
    };
    let now = stamp(path);
    if stopped() || !matches!(&now, Ok(now) if !changed(*now)) {
        drop_spare();
        now?;
        return Err(match stopped() {
            true => Failure::Cancelled,
            false => Failure::Changed,
        });
    }
    let now = now?;
    if spare {
        let _ = device::flush(&beside);
    }
    let own = Progress::default();
    // What is there stays whole until the end, so this may be stopped.
    let taken = if whole { progress } else { &own };
    if let Err(error) = device::rewrite(path, size, &mut Stoppable(from, taken)) {
        if whole && stopped() {
            return Err(Failure::Cancelled);
        }
        // A half may be as long as the old file, and as new: many servers tell
        // whole seconds only. So the stamp alone says nothing.
        let nothing_sent = whole
            || taken.done.load(Ordering::Relaxed) == 0
            || error.kind() == io::ErrorKind::PermissionDenied;
        let untouched =
            nothing_sent && now.is_some() && stamp(path).is_ok_and(|after| after == now);
        if untouched {
            drop_spare();
            return Err(Failure::Failed(error.to_string()));
        }
        return Err(Failure::Failed(match spare {
            true => format!(
                "{error}\n\nThe file there may be incomplete now. The whole new one is \
                 beside it as {}.",
                beside.display()
            ),
            false => format!("{error}\n\nThe file there may be incomplete now."),
        }));
    }
    let _ = device::flush(path);
    let after = stamp(path)?.ok_or_else(gone)?;
    if after.len != size {
        return Err(Failure::Failed(
            "something else changed the file at the same time".into(),
        ));
    }
    drop_spare();
    Ok(after)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::edit::Editor;
    use crate::edit::bytes::Memory;
    use crate::testing::FolderDevice;

    #[test]
    fn a_file_is_replaced_or_stays_as_it_is() {
        let phone = FolderDevice::connect("device-edit");
        phone.put("Storage/a.txt", "old");
        let path = phone.root().join(r"Storage\a.txt");
        let editor = Editor::new(Arc::new(Memory(b"new text".to_vec())), None).unwrap();
        let content = editor.content().clone();
        let before = stamp(&path).unwrap();
        let progress = Progress::default();

        phone.refuse_renames_to("a.txt", 1);
        let failed = save(&content, &path, before, &progress);
        assert!(matches!(failed, Err(Failure::Failed(_))));
        assert_eq!(phone.files(), ["Storage/a.txt=old"]);

        let other = Some(Stamp {
            len: 1,
            modified: None,
        });
        let changed = save(&content, &path, other, &progress);
        assert!(matches!(changed, Err(Failure::Changed)));

        let stopped = Progress::default();
        stopped.cancel.store(true, Ordering::Relaxed);
        let result = save(&content, &path, before, &stopped);
        assert!(matches!(result, Err(Failure::Cancelled)));
        assert_eq!(phone.files(), ["Storage/a.txt=old"]);

        let after = save(&content, &path, before, &progress).unwrap();
        assert_eq!(after.len, 8);
        assert_eq!(phone.files(), ["Storage/a.txt=new text"]);
    }

    #[test]
    fn a_file_on_a_server_stays_the_same_file() {
        let server = FolderDevice::serve("server-edit");
        server.put("etc/hosts", "old");
        let path = server.root().join(r"etc\hosts");
        let before = stamp(&path).unwrap();
        let save = |text: &[u8], expected, progress: &Progress| {
            let mut from = io::Cursor::new(text.to_vec());
            save_there(&mut from, text.len() as u64, &path, expected, progress)
        };
        let go = Progress::default();

        let other = Some(Stamp {
            len: 1,
            modified: None,
        });
        assert_eq!(save(b"new", other, &go), Err(Failure::Changed));
        let stopped = Progress::default();
        stopped.cancel.store(true, Ordering::Relaxed);
        assert_eq!(save(b"new", before, &stopped), Err(Failure::Cancelled));
        assert_eq!(server.files(), ["etc/hosts=old"]);

        let after = save(b"new text", before, &go).unwrap();
        assert_eq!(server.files(), ["etc/hosts=new text"]);

        // Where no file can be made beside it.
        server.refuse_renames_to(".hosts.new1", 9);
        let after = save(b"again", Some(after), &go).unwrap();
        assert_eq!(server.files(), ["etc/hosts=again"]);
        server.refuse_renames_to(".hosts.new1", 0);

        // Deleted meanwhile, it is made anew.
        device::remove(&path).unwrap();
        save(b"back", Some(after), &go).unwrap();
        assert_eq!(server.files(), ["etc/hosts=back"]);
    }

    #[test]
    fn what_breaks_off_half_way_leaves_the_whole_one_beside_it() {
        /// Gives everything once, and only a part the second time.
        struct Breaks<'a>(io::Cursor<Vec<u8>>, &'a FolderDevice, usize);
        impl io::Read for Breaks<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0.read(buf)
            }
        }
        impl io::Seek for Breaks<'_> {
            fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
                self.2 += 1;
                if self.2 == 2 {
                    self.1.break_after(Some(3));
                }
                self.0.seek(to)
            }
        }
        let server = FolderDevice::serve("server-break");
        server.put("a.txt", "old");
        let path = server.root().join("a.txt");
        let mut from = Breaks(io::Cursor::new(b"whole".to_vec()), &server, 0);
        let failed = save_there(&mut from, 5, &path, None, &Progress::default());
        let Err(Failure::Failed(why)) = failed else {
            panic!("{failed:?}");
        };
        assert!(why.contains(".a.txt.new1"), "{why}");
        assert_eq!(server.files(), [".a.txt.new1=whole", "a.txt=who"]);
    }
}
