//! Files that are edited on a phone or another device: out of it into memory,
//! and back beside the old file, which goes last.

use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use super::bytes::{Source, Stamp};
use super::document::Content;
use super::save::{Failure, Progress, Reading};
use crate::device;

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
}
