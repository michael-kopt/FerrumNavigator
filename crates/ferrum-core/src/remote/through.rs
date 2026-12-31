//! Copies from one server to another, through this computer but without a file
//! on it: a thread reads there while the caller writes here.

use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread;
use std::time::Duration;

use crate::remote::device;

/// So many pieces wait at most. They are as large as the server sends them.
const AHEAD: usize = 32;
/// How often a silent source is told whether to go on.
const SILENCE: Duration = Duration::from_millis(100);

/// Contents of a file on a device, for [`device::write`].
#[allow(missing_debug_implementations)]
pub struct Through<'a> {
    path: PathBuf,
    size: u64,
    at: u64,
    pieces: Option<Receiver<io::Result<Vec<u8>>>>,
    piece: Vec<u8>,
    used: usize,
    /// Gets how far it is, and says whether to go on.
    told: &'a mut dyn FnMut(u64) -> bool,
}

fn stopped() -> io::Error {
    io::Error::other("Stopped.")
}

impl<'a> Through<'a> {
    pub fn new(path: &Path, size: u64, told: &'a mut dyn FnMut(u64) -> bool) -> Self {
        Self {
            path: path.to_path_buf(),
            size,
            at: 0,
            pieces: None,
            piece: Vec::new(),
            used: 0,
            told,
        }
    }

    /// Reads from where it is, until nobody takes the pieces any more.
    fn start(&self) -> io::Result<Receiver<io::Result<Vec<u8>>>> {
        let (sender, pieces) = sync_channel(AHEAD);
        let (path, from) = (self.path.clone(), self.at);
        thread::Builder::new()
            .name("through".to_owned())
            .spawn(move || read_all(&path, from, &sender))?;
        Ok(pieces)
    }
}

fn read_all(path: &Path, from: u64, to: &SyncSender<io::Result<Vec<u8>>>) {
    let read = device::read_from(path, from, &mut |piece| {
        // An empty one only asks whether to go on; it gets there as well.
        to.send(Ok(piece.to_vec())).map_err(|_| stopped())
    });
    if let Err(error) = read {
        let _ = to.send(Err(error));
    }
}

impl Read for Through<'_> {
    /// Into an empty buffer it only asks whether to go on.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !(self.told)(self.at) {
            return Err(stopped());
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.used == self.piece.len() {
            let pieces = match self.pieces.take() {
                Some(pieces) => pieces,
                None if self.at >= self.size => return Ok(0),
                None => self.start()?,
            };
            match pieces.recv_timeout(SILENCE) {
                Ok(piece) => {
                    self.piece = piece?;
                    self.used = 0;
                }
                Err(RecvTimeoutError::Timeout) if !(self.told)(self.at) => return Err(stopped()),
                Err(RecvTimeoutError::Timeout) => {}
                // All was read. If that was too little the caller sees it.
                Err(RecvTimeoutError::Disconnected) => {
                    self.size = self.at;
                    return Ok(0);
                }
            }
            self.pieces = Some(pieces);
        }
        let rest = &self.piece[self.used..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.used += count;
        self.at += count as u64;
        Ok(count)
    }
}

impl Seek for Through<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => self.size.checked_add_signed(by),
        };
        let at = at.ok_or(ErrorKind::InvalidInput)?;
        if at != self.at {
            // The thread ends when it finds nobody there.
            self.pieces = None;
            self.piece.clear();
            (self.used, self.at) = (0, at);
        }
        Ok(at)
    }
}

/// Whether two files on devices have the same contents.
pub fn same_contents(a: &Path, b: &Path, go_on: &dyn Fn() -> bool) -> io::Result<bool> {
    let mut asked = |_| go_on();
    let mut other = Through::new(b, device::stamp(b)?.size, &mut asked);
    let (mut theirs, mut same) = (Vec::new(), true);
    let read = device::read(a, &mut |piece| {
        theirs.clear();
        (&mut other)
            .take(piece.len() as u64)
            .read_to_end(&mut theirs)?;
        same &= theirs == piece;
        if same { Ok(()) } else { Err(stopped()) }
    });
    if !same {
        return Ok(false);
    }
    read?;
    Ok(other.read(&mut [0])? == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FolderDevice;
    use std::io::Cursor;

    #[test]
    fn a_file_goes_from_device_to_device() {
        let device = FolderDevice::connect("through");
        let root = device.root().join("Storage");
        let bytes: Vec<u8> = (0..300_000u32).flat_map(u32::to_le_bytes).collect();
        let (from, to) = (root.join("from.bin"), root.join("to.bin"));
        let size = bytes.len() as u64;
        device::write(&from, size, None, &mut Cursor::new(&bytes)).unwrap();
        let mut last = 0;
        let mut told = |at| {
            last = at;
            true
        };
        let mut contents = Through::new(&from, size, &mut told);
        // As when something has to be sent again.
        contents.read_exact(&mut [0; 1000]).unwrap();
        contents.seek(SeekFrom::Start(500)).unwrap();
        let mut some = [0; 700];
        contents.read_exact(&mut some).unwrap();
        assert_eq!(some, bytes[500..1200]);
        contents.rewind().unwrap();
        device::write(&to, size, None, &mut contents).unwrap();
        assert_eq!(contents.read(&mut [0; 9]).unwrap(), 0);
        assert_eq!(last, size);
        assert_eq!(device::read_whole(&to, size, &|| true).unwrap(), bytes);
        assert!(same_contents(&from, &to, &|| true).unwrap());

        for other in [&bytes[1..], &bytes[..bytes.len() - 1], b""] {
            device::remove(&to).unwrap();
            device::write(&to, other.len() as u64, None, &mut Cursor::new(other)).unwrap();
            assert!(!same_contents(&from, &to, &|| true).unwrap());
            assert!(!same_contents(&to, &from, &|| true).unwrap());
        }

        let mut no = |_| false;
        let mut stopped = Through::new(&from, size, &mut no);
        assert!(stopped.read(&mut []).is_err() && stopped.read(&mut [0; 9]).is_err());
        let mut yes = |_| true;
        let mut gone = Through::new(&root.join("gone"), 5, &mut yes);
        assert_eq!(
            gone.read(&mut [0; 9]).unwrap_err().kind(),
            ErrorKind::NotFound
        );
    }
}
