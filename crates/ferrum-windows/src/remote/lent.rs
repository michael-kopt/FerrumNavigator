//! Copies of files on devices, for the programs that open them.
//!
//! Other programs cannot reach a file on a phone. Enter copies it to the
//! temporary folder and opens the copy, which is read-only: what is changed
//! there does not get back to the device. The copies go when this program
//! ends. Those still in use then, or left by a crash, go at a later start.

use std::fs::{self, File, FileTimes};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use ferrum_core::remote::device;

/// Another instance may still use what is younger.
const LEFT_OVER: Duration = Duration::from_secs(24 * 60 * 60);

fn all() -> PathBuf {
    std::env::temp_dir().join("Ferrum Navigator")
}

/// The copies of this instance.
fn mine() -> PathBuf {
    all().join(std::process::id().to_string())
}

/// Copies the file at `path` on a device, to open it. May take long.
pub fn lend(path: &Path, cancel: &AtomicBool) -> io::Result<PathBuf> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let number = COUNT.fetch_add(1, Ordering::Relaxed);
    copy(path, &mine().join(number.to_string()), cancel)
}

fn copy(path: &Path, folder: &Path, cancel: &AtomicBool) -> io::Result<PathBuf> {
    let gone = || io::Error::from(io::ErrorKind::NotFound);
    let entry = device::stat(path)?.ok_or_else(gone)?;
    fs::create_dir_all(folder)?;
    // Programs go by the extension, and show the name.
    // A name from a server may be one that Windows cannot have.
    let name = path.file_name().ok_or_else(gone)?.to_string_lossy();
    let target = folder.join(device::usable_name(&name));
    let copied = (|| {
        let mut file = File::create_new(&target)?;
        device::read(path, &mut |piece| {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Stopped."));
            }
            file.write_all(piece)
        })?;
        if let Some(modified) = entry.modified() {
            file.set_times(FileTimes::new().set_modified(modified))?;
        }
        drop(file);
        let mut rights = fs::metadata(&target)?.permissions();
        rights.set_readonly(true);
        fs::set_permissions(&target, rights)
    })();
    if let Err(error) = copied {
        remove(folder);
        return Err(error);
    }
    Ok(target)
}

/// Removes a folder of copies, as far as no program uses them.
fn remove(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        // Not into links: nothing here makes any.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            remove(&path);
        } else if kind.is_file()
            && let Ok(found) = entry.metadata()
        {
            let mut rights = found.permissions();
            #[expect(clippy::permissions_set_readonly_false, reason = "Windows only")]
            rights.set_readonly(false);
            let _ = fs::set_permissions(&path, rights);
            let _ = fs::remove_file(&path);
        }
    }
    let _ = fs::remove_dir(folder);
}

/// At the end of the program.
pub fn take_back() {
    remove(&mine());
    // Only when no other instance has any.
    let _ = fs::remove_dir(all());
}

/// Removes what earlier runs could not, on a thread of its own.
pub fn sweep() {
    let _ = std::thread::Builder::new()
        .name("sweep".to_owned())
        .spawn(|| sweep_in(&all(), LEFT_OVER));
}

fn sweep_in(all: &Path, age: Duration) {
    for entry in fs::read_dir(all).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|found| found.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|passed| passed >= age));
        let numbered = entry.file_name().to_string_lossy().parse::<u32>().is_ok();
        if old && numbered && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove(&entry.path());
        }
    }
    let _ = fs::remove_dir(all);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_core::testing::{FolderDevice, temp_root};

    #[test]
    fn copies_are_read_only_and_go_again() {
        let phone = FolderDevice::connect("lend");
        phone.put("Storage/a.txt", "hello");
        let all = temp_root().join(format!("ferrum-lent-{}", std::process::id()));
        let folder = all.join("7").join("0");
        let source = phone.root().join("Storage").join("a.txt");
        let go = AtomicBool::new(false);
        let copy_of = copy(&source, &folder, &go).unwrap();
        assert_eq!(copy_of, folder.join("a.txt"));
        assert_eq!(fs::read(&copy_of).unwrap(), b"hello");
        let found = fs::metadata(&copy_of).unwrap();
        assert!(found.permissions().readonly());
        let there = device::stat(&source).unwrap().unwrap();
        assert_eq!(found.modified().ok(), there.modified());

        // Young ones stay, and folders of others always.
        fs::create_dir_all(all.join("other")).unwrap();
        sweep_in(&all, LEFT_OVER);
        assert!(copy_of.exists());
        sweep_in(&all, Duration::ZERO);
        assert!(!all.join("7").exists() && all.join("other").exists());

        // A stopped one leaves nothing.
        go.store(true, Ordering::Relaxed);
        assert!(copy(&source, &folder, &go).is_err());
        assert!(!folder.exists());
        fs::remove_dir_all(&all).unwrap();
    }
}
