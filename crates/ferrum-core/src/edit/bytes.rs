//! Random-access bytes. Reads name their offset, so that several threads can
//! use one source at once.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

pub const BLOCK: u64 = 64 * 1024;
/// Blocks that stay in memory.
const CACHED: usize = 64;
/// A file up to this length is read into memory before it is edited. A larger
/// one is closed to writing by others.
pub const IN_MEMORY: u64 = if cfg!(test) { 1 } else { 32 } * 1024 * 1024;

pub trait Source: Send + Sync {
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads up to `buf.len()` bytes at `offset`; fewer only at the end.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Whether all of it is in memory.
    fn held(&self) -> bool {
        false
    }

    /// The same bytes from where no other program can change them. `None`
    /// when they are safe already.
    fn secure(&self) -> io::Result<Option<Arc<dyn Source>>> {
        Ok(None)
    }
}

/// Bytes as the rows of a view use them.
pub trait Bytes {
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Up to `count` bytes at `start`; fewer only at the end.
    fn read(&self, start: u64, count: usize) -> Result<Vec<u8>, String>;

    /// Bytes are read in stretches, each of which is there or fails as one.
    /// The end of the one that has this offset.
    fn edge_after(&self, at: u64) -> u64 {
        ((at / BLOCK + 1) * BLOCK).min(self.len())
    }

    /// And its start.
    fn edge_before(&self, at: u64) -> u64 {
        at / BLOCK * BLOCK
    }
}

/// What tells one state of a file from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
}

impl Stamp {
    fn new(data: &fs::Metadata) -> Self {
        Self {
            len: data.len(),
            modified: data.modified().ok(),
        }
    }

    pub fn of(path: &Path) -> io::Result<Self> {
        Ok(Self::new(&fs::metadata(path)?))
    }
}

/// A file on the disk.
#[derive(Debug)]
pub struct Disk {
    file: File,
    path: PathBuf,
    stamp: Stamp,
    /// Others cannot write to it.
    locked: bool,
    /// What another program changed is no longer read.
    strict: bool,
}

impl Disk {
    /// Std opens files with full sharing on Windows, so other programs can
    /// still change, rename or delete it.
    pub fn open(path: &Path) -> io::Result<Self> {
        // Windows refuses to open a folder with a misleading "access denied".
        if fs::metadata(path)?.is_dir() {
            return Err(io::Error::other("this is a folder"));
        }
        let file = File::open(path)?;
        Ok(Self {
            stamp: Stamp::new(&file.metadata()?),
            file,
            path: path.to_path_buf(),
            locked: false,
            strict: true,
        })
    }

    /// Only to look at: goes on reading when the file grows.
    pub fn view(path: &Path) -> io::Result<Self> {
        Ok(Self {
            strict: false,
            ..Self::open(path)?
        })
    }

    pub fn stamp(&self) -> Stamp {
        self.stamp
    }

    fn intact(&self) -> io::Result<()> {
        match self.file.metadata() {
            Ok(data) if Stamp::new(&data) == self.stamp => Ok(()),
            _ => Err(io::Error::other("another program changed the file")),
        }
    }
}

impl Source for Disk {
    fn len(&self) -> u64 {
        self.stamp.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut total = 0;
        while total < buf.len() {
            let (at, rest) = (offset + total as u64, &mut buf[total..]);
            #[cfg(windows)]
            let read = std::os::windows::fs::FileExt::seek_read(&self.file, rest, at);
            #[cfg(unix)]
            let read = std::os::unix::fs::FileExt::read_at(&self.file, rest, at);
            match read {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        // Checked after reading: what was read before a change is right.
        if self.strict && !self.locked {
            self.intact()?;
        }
        Ok(total)
    }

    fn secure(&self) -> io::Result<Option<Arc<dyn Source>>> {
        if self.locked {
            return Ok(None);
        }
        if self.stamp.len <= IN_MEMORY {
            let mut bytes = vec![0; self.stamp.len as usize];
            if self.read_at(0, &mut bytes)? < bytes.len() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            return Ok(Some(Arc::new(Memory(bytes))));
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            const READ_AND_DELETE: u32 = 1 | 4;
            std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, READ_AND_DELETE);
        }
        let locked = Self {
            file: options.open(&self.path)?,
            path: self.path.clone(),
            stamp: self.stamp,
            locked: true,
            strict: true,
        };
        locked.intact()?;
        Ok(Some(Arc::new(locked)))
    }
}

#[derive(Debug)]
pub struct Memory(pub Vec<u8>);

impl Source for Memory {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn held(&self) -> bool {
        true
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let start = usize::try_from(offset).map_or(self.0.len(), |at| at.min(self.0.len()));
        let n = buf.len().min(self.0.len() - start);
        buf[..n].copy_from_slice(&self.0[start..start + n]);
        Ok(n)
    }
}

/// A source that only one thread can read at a time.
pub struct Shared<S>(Mutex<S>);

impl<S> Shared<S> {
    pub fn new(source: S) -> Self {
        Self(Mutex::new(source))
    }
}

impl<S> std::fmt::Debug for Shared<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").finish_non_exhaustive()
    }
}

impl<S: crate::source::Source + Send> Source for Shared<S> {
    fn len(&self) -> u64 {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut source = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        source.read_at(offset, buf)
    }
}

type Block = Arc<Vec<u8>>;
/// By number; with each when it was used last.
type Blocks = HashMap<u64, (Block, u64)>;

/// A source whose last blocks stay in memory, for what the window reads.
pub struct Cached {
    pub source: Arc<dyn Source>,
    /// And how often one was asked for.
    blocks: Mutex<(Blocks, u64)>,
}

impl std::fmt::Debug for Cached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cached").finish_non_exhaustive()
    }
}

impl Cached {
    pub fn new(source: Arc<dyn Source>) -> Self {
        Self {
            source,
            blocks: Mutex::default(),
        }
    }

    fn block(&self, number: u64) -> Result<Block, String> {
        // Nothing is left half changed when a thread panics here.
        let mut held = self.blocks.lock().unwrap_or_else(PoisonError::into_inner);
        let (blocks, clock) = &mut *held;
        *clock += 1;
        if let Some((block, used)) = blocks.get_mut(&number) {
            *used = *clock;
            return Ok(block.clone());
        }
        let start = number * BLOCK;
        let len = self.source.len().saturating_sub(start).min(BLOCK) as usize;
        let mut bytes = vec![0; len];
        match self.source.read_at(start, &mut bytes) {
            Ok(n) if n == len => {}
            Ok(_) => return Err("the file is shorter than it was".into()),
            Err(error) => return Err(error.to_string()),
        }
        if blocks.len() >= CACHED
            && let Some(oldest) = blocks.iter().min_by_key(|(_, (_, used))| *used)
        {
            let oldest = *oldest.0;
            blocks.remove(&oldest);
        }
        let block = Arc::new(bytes);
        blocks.insert(number, (block.clone(), *clock));
        Ok(block)
    }

    /// Adds a range to `out`, which has to be inside.
    pub fn read(&self, start: u64, count: usize, out: &mut Vec<u8>) -> Result<(), String> {
        let (mut at, end) = (start, start + count as u64);
        while at < end {
            let block = self.block(at / BLOCK)?;
            let from = (at % BLOCK) as usize;
            let to = block.len().min(from + (end - at) as usize);
            if to <= from {
                return Err("the file is shorter than it was".into());
            }
            out.extend_from_slice(&block[from..to]);
            at += (to - from) as u64;
        }
        Ok(())
    }
}
