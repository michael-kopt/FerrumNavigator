//! The compressions a TAR archive comes in, each read as one stream from
//! start to end, with the checksums the format has.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};

use crate::archive::packed::{CHUNK, MEMORY_KB};
use crate::archive::zip::{crc32, damaged, u16_at, u32_at};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compression {
    None,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

impl Compression {
    /// Told by the first bytes, whatever the name says.
    pub fn of(start: &[u8]) -> Compression {
        match start {
            [0x1F, 0x8B, 8, ..] => Compression::Gzip,
            [b'B', b'Z', b'h', b'1'..=b'9', ..] => Compression::Bzip2,
            [0xFD, b'7', b'z', b'X', b'Z', 0, ..] => Compression::Xz,
            [0x28, 0xB5, 0x2F, 0xFD, ..] | [0x50..=0x5F, 0x2A, 0x4D, 0x18, ..] => Compression::Zstd,
            _ => Compression::None,
        }
    }

    /// Reads `file` from its start. `done` counts the packed bytes used.
    pub fn read(self, file: File, done: Arc<AtomicU64>) -> Box<dyn Read + Send> {
        let file = BufReader::with_capacity(CHUNK, Counted { file, done });
        let inner: Box<dyn Read + Send> = match self {
            Compression::None => return Box::new(file),
            Compression::Gzip => Box::new(Gzip {
                file,
                state: None,
                begun: false,
                crc: 0,
                len: 0,
            }),
            Compression::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(file)),
            Compression::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(file, true, MEMORY_KB)),
            Compression::Zstd => Box::new(Zstd {
                file: Some(file),
                frame: None,
                begun: false,
            }),
        };
        Box::new(Explained(inner))
    }
}

struct Counted {
    file: File,
    done: Arc<AtomicU64>,
}

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.file.read(buf)?;
        self.done.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

/// Says what the errors of the decoders mean.
struct Explained(Box<dyn Read + Send>);

impl Read for Explained {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf).map_err(|error| match error.kind() {
            _ if error.raw_os_error().is_some() => error,
            io::ErrorKind::OutOfMemory => {
                io::Error::other("Unpacking this archive needs more memory than is allowed (1 GB).")
            }
            io::ErrorKind::Interrupted => error,
            _ if error.to_string().starts_with("The archive is damaged") => error,
            _ => damaged(&format!("its data cannot be unpacked ({error})")),
        })
    }
}

fn cut_short() -> io::Error {
    damaged("it ends too early")
}

struct Gzip {
    file: BufReader<Counted>,
    /// `None` between two members, of which a file may have several.
    state: Option<Box<InflateState>>,
    begun: bool,
    crc: u32,
    len: u32,
}

impl Gzip {
    fn bytes<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut bytes = [0; N];
        self.file
            .read_exact(&mut bytes)
            .map_err(|e| match e.kind() {
                io::ErrorKind::UnexpectedEof => cut_short(),
                _ => e,
            })?;
        Ok(bytes)
    }

    /// `false` at the end of the file.
    fn begin(&mut self) -> io::Result<bool> {
        let start = self.file.fill_buf()?;
        // What follows the last member is padding, as gzip itself sees it.
        if start.is_empty() || self.begun && start[0] != 0x1F {
            return if self.begun {
                Ok(false)
            } else {
                Err(cut_short())
            };
        }
        let head: [u8; 10] = self.bytes()?;
        if head[..3] != [0x1F, 0x8B, 8] {
            return Err(damaged("a header cannot be read"));
        }
        let flags = head[3];
        if flags & 4 != 0 {
            let len = u16_at(&self.bytes::<2>()?, 0);
            io::copy(&mut (&mut self.file).take(len.into()), &mut io::sink())?;
        }
        for flag in [8, 16] {
            // A name and a comment, each up to a zero.
            while flags & flag != 0 && self.bytes::<1>()? != [0] {}
        }
        if flags & 2 != 0 {
            self.bytes::<2>()?;
        }
        self.begun = true;
        (self.crc, self.len) = (0, 0);
        self.state = Some(InflateState::new_boxed(DataFormat::Raw));
        Ok(true)
    }
}

impl Read for Gzip {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.state.is_none() && !self.begin()? {
                return Ok(0);
            }
            let Some(state) = &mut self.state else {
                return Ok(0);
            };
            let given = self.file.fill_buf()?;
            let result = inflate(state, given, buf, MZFlush::None);
            self.file.consume(result.bytes_consumed);
            let made = &buf[..result.bytes_written];
            self.crc = crc32(self.crc, made);
            self.len = self.len.wrapping_add(made.len() as u32);
            match result.status {
                Ok(MZStatus::StreamEnd) => {
                    self.state = None;
                    let tail: [u8; 8] = self.bytes()?;
                    if (u32_at(&tail, 0), u32_at(&tail, 4)) != (self.crc, self.len) {
                        return Err(damaged("its checksum is wrong"));
                    }
                }
                Ok(_) | Err(MZError::Buf) => {
                    if result.bytes_consumed + result.bytes_written == 0 {
                        return Err(cut_short());
                    }
                }
                Err(_) => return Err(damaged("its data cannot be unpacked")),
            }
            if result.bytes_written > 0 {
                return Ok(result.bytes_written);
            }
        }
    }
}

/// The file, after bytes that were looked at before.
struct Again {
    seen: [u8; 4],
    used: usize,
    file: BufReader<Counted>,
}

impl Read for Again {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut seen = &self.seen[self.used..];
        if seen.is_empty() {
            return self.file.read(buf);
        }
        let count = seen.read(buf)?;
        self.used += count;
        Ok(count)
    }
}

struct Zstd {
    /// `None` while a frame is read, which has it then.
    file: Option<BufReader<Counted>>,
    frame: Option<StreamingDecoder<Again, FrameDecoder>>,
    begun: bool,
}

impl Read for Zstd {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if let Some(frame) = &mut self.frame {
                let count = frame.read(buf)?;
                if count > 0 {
                    return Ok(count);
                }
                let right = frame.decoder.get_checksum_from_data();
                if right.is_some() && right != frame.decoder.get_calculated_checksum() {
                    return Err(damaged("its checksum is wrong"));
                }
                self.file = self.frame.take().map(|frame| frame.into_inner().file);
            }
            let Some(file) = &mut self.file else {
                return Ok(0);
            };
            if file.fill_buf()?.is_empty() {
                return if self.begun { Ok(0) } else { Err(cut_short()) };
            }
            let mut seen = [0; 4];
            file.read_exact(&mut seen).map_err(|_| cut_short())?;
            self.begun = true;
            if matches!(seen, [0x50..=0x5F, 0x2A, 0x4D, 0x18]) {
                // Data of some program, not part of the contents.
                let mut len = [0; 4];
                file.read_exact(&mut len).map_err(|_| cut_short())?;
                let len = u64::from(u32::from_le_bytes(len));
                if io::copy(&mut file.take(len), &mut io::sink())? != len {
                    return Err(cut_short());
                }
                continue;
            }
            let Some(file) = self.file.take() else {
                return Ok(0);
            };
            let source = Again {
                seen,
                used: 0,
                file,
            };
            let window = u64::from(MEMORY_KB) * 1024;
            let frame = StreamingDecoder::new_with_max_window_size(source, window)
                .map_err(|e| damaged(&format!("its data cannot be unpacked ({e})")))?;
            self.frame = Some(frame);
        }
    }
}
