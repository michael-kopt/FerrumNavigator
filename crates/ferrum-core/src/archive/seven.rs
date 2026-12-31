//! 7z archives, unpacked by `sevenz-rust2`. Files are packed together in
//! blocks, often the whole archive in one, and a block can only be read from
//! its start.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sevenz_rust2::{Archive, BlockDecoder, Error, Password};

use crate::archive::packed::{
    CHUNK, Each, Item, MEMORY_KB, Run, Session, Sink, encrypted, unsupported_kind,
};
use crate::archive::zip::damaged;
use crate::panel::entry::Attributes;

#[derive(Debug)]
pub(crate) struct Files {
    archive: Arc<Archive>,
}

pub(crate) fn is_7z(start: &[u8]) -> bool {
    start.starts_with(b"7z\xBC\xAF\x27\x1C")
}

fn explained(error: Error) -> io::Error {
    match error {
        Error::Io(error, _) if error.raw_os_error().is_some() => error,
        Error::Io(error, _) if error.kind() == io::ErrorKind::BrokenPipe => error,
        Error::Io(error, _) if error.kind() == io::ErrorKind::OutOfMemory => too_large(),
        Error::MaxMemLimited { .. } => too_large(),
        Error::PasswordRequired | Error::MaybeBadPassword(_) => encrypted(),
        Error::UnsupportedCompressionMethod(name) if name.contains("AES") => encrypted(),
        Error::UnsupportedCompressionMethod(name) => io::Error::other(format!(
            "This is packed with a method that is not supported ({name})."
        )),
        Error::ChecksumVerificationFailed => damaged("the checksum of this file is wrong"),
        error => damaged(&error.to_string()),
    }
}

fn too_large() -> io::Error {
    io::Error::other("Unpacking this archive needs more memory than is allowed (1 GB).")
}

fn time(ticks: u64) -> Option<SystemTime> {
    let since = ticks.checked_sub(116_444_736_000_000_000)?;
    UNIX_EPOCH.checked_add(Duration::from_nanos(since.checked_mul(100)?))
}

pub(crate) fn read_index(file: File, each: &mut Each) -> io::Result<Files> {
    let mut file = BufReader::with_capacity(CHUNK, file);
    let archive =
        Archive::read_with_memory_limit(&mut file, &Password::empty(), MEMORY_KB as usize)
            .map_err(explained)?;
    for (order, entry) in archive.files.iter().enumerate() {
        // Such an entry tells to delete a file when updating a folder.
        if entry.is_anti_item {
            continue;
        }
        let bits = if entry.has_windows_attributes {
            entry.windows_attributes
        } else {
            0
        };
        let unix = if bits & 0x8000 != 0 { bits >> 16 } else { 0 };
        each(Item {
            name: entry.name.clone(),
            folder: entry.is_directory,
            size: entry.size,
            modified: entry
                .has_last_modified_date
                .then(|| time(entry.last_modified_date.into()))
                .flatten(),
            attributes: Attributes {
                read_only: bits & 1 != 0,
                hidden: bits & 2 != 0,
                system: bits & 4 != 0,
                reparse_point: bits & 0x400 != 0 || unix & 0xF000 == 0xA000,
                archive: bits & 0x20 != 0,
            },
            order: order as u32,
        })?;
    }
    Ok(Files {
        archive: Arc::new(archive),
    })
}

/// Sends the files of `block` from number `from` on.
fn send(
    archive: &Archive,
    block: usize,
    from: usize,
    file: File,
    pieces: &crate::archive::packed::Pieces,
) -> io::Result<()> {
    let mut file = BufReader::with_capacity(CHUNK, file);
    let password = Password::empty();
    let memory = MEMORY_KB as usize;
    let decoder =
        BlockDecoder::new_with_memory_limit(1, memory, block, archive, &password, &mut file);
    let mut at = archive.stream_map.block_first_file_index[block];
    decoder
        .for_each_entries(&mut |_, data| {
            // What is passed over here is read and checked by the decoder.
            if at >= from {
                pieces.send_all(data)?;
            }
            at += 1;
            Ok(true)
        })
        .map(|_| ())
        .map_err(explained)
}

impl Files {
    pub fn crc(&self, order: u32) -> Option<u32> {
        let entry = self.archive.files.get(order as usize)?;
        (entry.has_crc && entry.has_stream).then_some(entry.crc as u32)
    }

    /// Starts unpacking at file `order`.
    fn begin(&self, path: &Path, order: u32) -> io::Result<(Run, VecDeque<u32>)> {
        let (archive, from) = (self.archive.clone(), order as usize);
        let map = &archive.stream_map;
        let block = map.file_block_index.get(from).copied().flatten();
        let block = block.ok_or_else(unsupported_kind)?;
        if archive.is_file_encrypted(from) {
            return Err(encrypted());
        }
        let coming = (from..archive.files.len())
            .filter(|&n| archive.files[n].has_stream)
            .take_while(|&n| map.file_block_index.get(n) == Some(&Some(block)))
            .map(|n| n as u32)
            .collect();
        let file = File::open(path)?;
        let run = Run::start(None, move |pieces| {
            send(&archive, block, from, file, pieces)
        })?;
        Ok((run, coming))
    }

    pub fn unpack(
        &self,
        path: &Path,
        session: &mut Session,
        order: u32,
        each: &mut Sink,
    ) -> io::Result<()> {
        let files = &self.archive.files;
        let entry = files.get(order as usize).ok_or_else(unsupported_kind)?;
        if !entry.has_stream || entry.size == 0 {
            return Ok(());
        }
        let mut run = match session.run.take() {
            Some(run) if session.coming.contains(&order) => run,
            _ => {
                let (run, coming) = self.begin(path, order)?;
                session.coming = coming;
                run
            }
        };
        while let Some(next) = session.coming.pop_front() {
            let size = files[next as usize].size;
            if next != order {
                if !run.skip(size, each)? {
                    break;
                }
                continue;
            }
            let Some(crc) = run.take(size, each)? else {
                break;
            };
            if entry.has_crc && crc != entry.crc as u32 {
                return Err(damaged("the checksum of this file is wrong"));
            }
            if !session.coming.is_empty() {
                session.run = Some(run);
            }
            return Ok(());
        }
        Err(damaged("the data of this file ends too early"))
    }
}
