//! What the archive formats besides ZIP have in common: files that are
//! unpacked in the order of the archive, by a program or on a thread, and
//! read here piece by piece.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::process::{Child, ExitStatus};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, SystemTime};

use crate::archive::rar;
use crate::archive::rar_key::Password;
use crate::archive::seven;
use crate::archive::tar;
use crate::archive::zip::crc32;
use crate::panel::entry::Attributes;

pub(crate) const CHUNK: usize = 64 * 1024;
/// How often a caller waiting for data is asked whether to go on.
const PATIENCE: Duration = Duration::from_millis(100);
/// What a decoder may use; the dictionaries in use stay far below.
pub(crate) const MEMORY_KB: u32 = 1024 * 1024;

/// What the index needs to know of a file or folder.
#[derive(Debug)]
pub(crate) struct Item {
    pub name: String,
    pub folder: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub attributes: Attributes,
    /// Its place in [`Files`]; for a folder without meaning.
    pub order: u32,
}

pub(crate) type Each<'a> = dyn FnMut(Item) -> io::Result<()> + 'a;

/// Gets how much was read, in percent, and returns whether to go on.
pub(crate) type GoOn<'a> = dyn FnMut(u8) -> bool + 'a;

pub(crate) fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Stopped.")
}

pub(crate) fn encrypted() -> io::Error {
    io::Error::other("This file is protected with a password, which is not supported.")
}

pub(crate) fn unsupported_kind() -> io::Error {
    io::Error::other("This kind of file in an archive is not supported.")
}

/// The files of an archive in their order.
#[derive(Debug)]
pub(crate) enum Files {
    Rar(rar::Files),
    Tar(tar::Files),
    Seven(seven::Files),
}

impl Files {
    /// The CRC-32 the archive has for a file.
    pub fn crc(&self, order: u32) -> Option<u32> {
        match self {
            Files::Rar(files) => files.crc(order),
            Files::Tar(_) => None,
            Files::Seven(files) => files.crc(order),
        }
    }

    /// Whether the names needed a password.
    pub fn are_hidden(&self) -> bool {
        matches!(self, Files::Rar(files) if files.are_hidden())
    }

    /// Unpacks a file from start to end. Only when this succeeds were all
    /// the pieces right. `session` keeps the place for the files that follow.
    pub fn unpack(
        &self,
        unrar: Option<&Path>,
        archive: &Path,
        password: Option<&Password>,
        session: &mut Session,
        order: u32,
        each: &mut Sink,
    ) -> io::Result<()> {
        match self {
            Files::Rar(files) => rar::unpack(unrar, archive, files, order, password, each),
            Files::Tar(files) => files.unpack(archive, session, order, each),
            Files::Seven(files) => files.unpack(archive, session, order, each),
        }
    }
}

/// Unpacking that can go on with a later file.
#[derive(Debug, Default)]
pub(crate) struct Session {
    pub run: Option<Run>,
    /// For TAR: the place in the unpacked data.
    pub at: u64,
    /// For 7z: the files still to come.
    pub coming: VecDeque<u32>,
}

/// Whether to go on is asked with an empty piece while waiting.
pub(crate) type Sink<'a> = dyn FnMut(&[u8]) -> io::Result<()> + 'a;

/// Unpacked data on its way from a program or thread. Dropping it ends that.
#[derive(Debug)]
pub(crate) struct Run {
    child: Option<Child>,
    pieces: Receiver<io::Result<Vec<u8>>>,
    piece: Vec<u8>,
    used: usize,
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            // Both fail only when it has ended by itself.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Hands pieces over to a [`Run`].
#[derive(Debug)]
pub(crate) struct Pieces(SyncSender<io::Result<Vec<u8>>>);

impl Pieces {
    /// Reads `from` to its end. An error of the kind `BrokenPipe` means that
    /// nobody listens any more.
    pub fn send_all(&self, from: &mut dyn io::Read) -> io::Result<()> {
        loop {
            let mut piece = vec![0; CHUNK];
            match from.read(&mut piece) {
                Ok(0) => return Ok(()),
                Ok(count) => piece.truncate(count),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            if self.0.send(Ok(piece)).is_err() {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
        }
    }
}

impl Run {
    /// Runs `produce` on a thread; `child` ends together with the result.
    pub fn start(
        child: Option<Child>,
        produce: impl FnOnce(&Pieces) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Run> {
        let (send, pieces) = sync_channel(4);
        let run = Run {
            child,
            pieces,
            piece: Vec::new(),
            used: 0,
        };
        std::thread::Builder::new()
            .name("unpack".to_owned())
            .spawn(move || {
                let pieces = Pieces(send);
                if let Err(error) = produce(&pieces) {
                    // Fails when nobody listens any more.
                    let _ = pieces.0.send(Err(error));
                }
            })?;
        Ok(run)
    }

    /// Makes sure there is something in `piece`; `false` at the end.
    fn fill(&mut self, each: &mut Sink) -> io::Result<bool> {
        while self.used == self.piece.len() {
            match self.pieces.recv_timeout(PATIENCE) {
                Ok(piece) => {
                    self.piece = piece?;
                    self.used = 0;
                }
                Err(RecvTimeoutError::Timeout) => each(&[])?,
                Err(RecvTimeoutError::Disconnected) => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Gives `each` the next `size` bytes. Returns their checksum, or `None`
    /// when there are not that many.
    pub fn take(&mut self, size: u64, each: &mut Sink) -> io::Result<Option<u32>> {
        let (mut left, mut crc) = (size, 0);
        while left > 0 {
            if !self.fill(each)? {
                return Ok(None);
            }
            let have = &self.piece[self.used..];
            let count = have.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            crc = crc32(crc, &have[..count]);
            each(&have[..count])?;
            self.used += count;
            left -= count as u64;
        }
        Ok(Some(crc))
    }

    /// Passes over `size` bytes; `false` when there are not that many.
    pub fn skip(&mut self, size: u64, each: &mut Sink) -> io::Result<bool> {
        let mut left = size;
        let mut since = 0;
        while left > 0 {
            if !self.fill(each)? {
                return Ok(false);
            }
            let have = (self.piece.len() - self.used) as u64;
            let count = have.min(left) as usize;
            self.used += count;
            left -= count as u64;
            since += count;
            // A long way could not be stopped otherwise.
            if since >= CHUNK * 16 {
                since = 0;
                each(&[])?;
            }
        }
        Ok(true)
    }

    /// Waits for the end of a program; `None` when there is more output
    /// instead.
    pub fn finish(mut self, each: &mut Sink) -> io::Result<Option<ExitStatus>> {
        if self.fill(each)? {
            return Ok(None);
        }
        self.child.as_mut().map(Child::wait).transpose()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::archive::{Archives, Extracting};
    use crate::jobs::job::tests::ops;
    use crate::jobs::job::{Answer, FileOps, Job, Options, Report, Verify};
    use crate::jobs::plan::{Choice, Destination, Links, Operation, Planner, Request, Unpack};
    use crate::panel::loader::{Enumerator, StdEnumerator};
    use crate::source::Source;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::UNIX_EPOCH;

    #[derive(Debug)]
    pub struct Temp(pub PathBuf);

    impl Temp {
        pub fn new(name: &str) -> Self {
            let name = format!("ferrum-packed-{name}-{}", std::process::id());
            let path = crate::testing::temp_root().join(name);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Copies everything in `archive` to folder `to`, and compares.
    pub fn unpack_all(
        temp: &Temp,
        winrar: &str,
        archive: &str,
        to: &str,
        answers: &[Answer],
    ) -> Report {
        unpack_with(temp, winrar, archive, to, None, answers)
    }

    /// The same with the password of an archive.
    pub fn unpack_with(
        temp: &Temp,
        winrar: &str,
        archive: &str,
        to: &str,
        password: Option<(&Path, &str)>,
        answers: &[Answer],
    ) -> Report {
        let archives = Arc::new(Archives::new(Arc::new(StdEnumerator), |_| None));
        archives.set_rar(winrar, winrar);
        if let Some((path, password)) = password {
            archives.unlock(path, password).unwrap();
        }
        let extracting = || Extracting::new(ops(|_, _| Ok(())), archives.clone());
        std::fs::create_dir_all(temp.0.join(to)).unwrap();
        let request = Request {
            operation: Operation::Copy,
            folder: temp.0.clone(),
            names: vec![archive.into()],
            keep_paths: false,
            destination: Destination::Folder(temp.0.join(to)),
            links: Links::Keep,
            unpack: Unpack::Contents,
            into: None,
            only: None,
            new_names: false,
        };
        let planner = extracting();
        let mut plan = Planner {
            enumerator: &planner,
            same_volume: &|_, _| true,
            cancel: &AtomicBool::new(false),
        }
        .plan(&request)
        .unwrap();
        plan.decide_all(Choice::Overwrite);
        let steps = plan.steps(&planner).unwrap();
        let options = Options {
            verify: Verify::Contents,
            ..Options::default()
        };
        let ops: Arc<dyn FileOps> = Arc::new(extracting());
        let job = Job::start(steps, ops, options, None, Arc::new(|| ())).unwrap();
        let mut answers = answers.iter();
        loop {
            if let Some(report) = job.report() {
                return report;
            }
            if job.question().is_some() {
                job.answer(*answers.next().expect("a question too many"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// All names below `at` with a checksum.
    pub fn tree(root: &Path, at: &Path, found: &mut Vec<(String, u32)>) {
        for entry in std::fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().display().to_string();
            if path.is_dir() {
                found.push((name, 0));
                tree(root, &path, found);
            } else {
                found.push((name, crc32(1, &std::fs::read(&path).unwrap())));
            }
        }
        found.sort();
    }

    pub const SMALL: [(&str, &[u8]); 5] = [
        ("small.tar.gz", include_bytes!("testdata/small.tar.gz")),
        ("small.tar.bz2", include_bytes!("testdata/small.tar.bz2")),
        ("small.tar.xz", include_bytes!("testdata/small.tar.xz")),
        ("small.tar.zst", include_bytes!("testdata/small.tar.zst")),
        ("small.7z", include_bytes!("testdata/small.7z")),
    ];

    fn long() -> String {
        (1..=12_000)
            .map(|i| format!("line {i} of the packed file\n"))
            .collect()
    }

    #[test]
    fn archives_of_other_programs_unpack_whole() {
        let temp = Temp::new("small");
        let sum = |text: &str| crc32(1, text.as_bytes());
        let expected: Vec<(String, u32)> = [
            ("docs", 0),
            ("docs\\empty.txt", sum("")),
            ("docs\\hello.txt", sum("hello")),
            ("docs\\long.txt", sum(&long())),
            ("docs\\none", 0),
            ("top.txt", sum("top")),
        ]
        .map(|(name, sum)| (name.replace('\\', std::path::MAIN_SEPARATOR_STR), sum))
        .to_vec();
        for (name, bytes) in SMALL {
            let path = temp.0.join(name);
            std::fs::write(&path, bytes).unwrap();
            let report = unpack_all(&temp, "", name, &format!("{name}-out"), &[]);
            assert!(report.is_clean(), "{name}: {}", report.details());
            let to = temp.0.join(format!("{name}-out"));
            let mut found = Vec::new();
            tree(&to, &to, &mut found);
            assert_eq!(found, expected, "{name}");

            let archives = Archives::new(Arc::new(StdEnumerator), |_| None);
            let time = UNIX_EPOCH + Duration::from_secs(1_721_039_420);
            let entry = archives.stat(&path, "top.txt".as_ref()).unwrap().unwrap();
            assert_eq!(entry.modified(), Some(time), "{name}");
            let content = archives.content(&path.join("docs/long.txt"), &AtomicBool::new(false));
            let mut source = Arc::new(content.unwrap()).open().unwrap();
            let mut end = [0; 5];
            assert_eq!(source.read_at(source.len() - 5, &mut end).unwrap(), 5);
            assert_eq!(&end, b"file\n");
        }
    }

    #[test]
    fn damaged_archives_give_errors_or_the_right_contents() {
        let temp = Temp::new("smallfuzz");
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 1) as usize
        };
        for (name, bytes) in SMALL {
            let (path, mut errors) = (temp.0.join(name), 0);
            for round in 0..40 {
                let mut bytes = bytes.to_vec();
                if round % 4 == 0 {
                    bytes.truncate(next() % bytes.len());
                } else {
                    let at = next() % bytes.len();
                    bytes[at] ^= 1 << (next() % 8);
                }
                std::fs::write(&path, bytes).unwrap();
                let archives = Archives::new(Arc::new(StdEnumerator), |_| None);
                let content =
                    archives.content(&path.join("docs/long.txt"), &AtomicBool::new(false));
                let Ok(content) = content else {
                    errors += 1;
                    continue;
                };
                let mut source = Arc::new(content).open().unwrap();
                let mut read = vec![0; source.len() as usize];
                source.read_at(0, &mut read).unwrap();
                assert!(read == long().as_bytes(), "{name}, round {round}");
            }
            assert!(errors > 20, "{name}: {errors}");
        }
    }

    #[test]
    #[ignore = "needs FERRUM_ARCHIVES, a folder with archives of other programs"]
    fn real_archives_unpack_or_say_why() {
        let temp = Temp::new("others");
        let folder = std::env::var("FERRUM_ARCHIVES").unwrap();
        let mut count = 0;
        for entry in std::fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            std::fs::copy(entry.path(), temp.0.join(&name)).unwrap();
            let to = format!("{name}-out");
            let archives = Archives::new(Arc::new(StdEnumerator), |_| None);
            let list = &mut |_| std::ops::ControlFlow::Continue(());
            if let Err(error) = archives.enumerate(&temp.0.join(&name), list) {
                println!("{name}: not opened: {error}");
                continue;
            }
            let report = unpack_all(&temp, "", &name, &to, &[Answer::Skip; 50]);
            let mut found = Vec::new();
            tree(&temp.0.join(&to), &temp.0.join(&to), &mut found);
            println!("{name}: {} items, clean {}", found.len(), report.is_clean());
            if !report.is_clean() {
                println!("  {}", report.details().replace('\n', "\n  "));
            }
            count += 1;
        }
        assert!(count > 0);
    }

    #[test]
    fn reading_a_long_index_can_be_stopped() {
        let temp = Temp::new("stopped");
        let path = temp.0.join("a.tar");
        // One header, and far more data than is read between two questions.
        let mut tar = crate::archive::tar::tests::header("big", b'0', 64 << 20);
        tar.resize((64 << 20) + 1536, 0);
        std::fs::write(&path, tar).unwrap();
        let archives = Archives::new(Arc::new(StdEnumerator), |_| None);
        let mut asked = Vec::new();
        archives.prepare(&path, &mut |percent| {
            asked.push(percent);
            percent < 50
        });
        assert!(asked.len() > 10 && asked.is_sorted(), "{asked:?}");
        assert!(*asked.last().unwrap() < 60, "{asked:?}");
    }
}
