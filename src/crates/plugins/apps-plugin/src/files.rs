// SPDX-License-Identifier: GPL-3.0-or-later
//! Open files: which each process has, and how many different ones the processes of a target have together.
//!
//! What a descriptor stands for is only known by reading its link, which costs a system call for each. A descriptor that
//! stayed the same is therefore looked at less and less often. A file is known by the hash of its name: the names of
//! all open files of a busy host would take much memory, and nobody asks for them.

use rustc_hash::FxHashMap;
use twox_hash::XxHash3_64;

/// What a descriptor stands for. A new kind needs a row in [`KINDS`], a dimension in the chart, and a column in the Function;
/// the compiler and the tests ask for all of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileKind {
    File,
    Pipe,
    Socket,
    Inotify,
    Event,
    Timer,
    Signal,
    EventPoll,
    #[default]
    Other,
}

/// What a kind is called.
pub struct KindNames {
    /// The dimension of the chart.
    pub dimension: &'static str,
    /// The column of the Function, and its title.
    pub column: &'static str,
    pub title: &'static str,
}

const fn names(dimension: &'static str, column: &'static str, title: &'static str) -> KindNames {
    KindNames {
        dimension,
        column,
        title,
    }
}

/// By [`FileKind`], in the same order.
pub const KINDS: [KindNames; FileKind::Other as usize + 1] = [
    names("files", "Files", "Open Files"),
    names("pipes", "Pipes", "Open Pipes"),
    names("sockets", "Sockets", "Open Sockets"),
    names("inotifies", "iNotiFDs", "Open iNotify Descriptors"),
    names("event", "EventFDs", "Open Event Descriptors"),
    names("timer", "TimerFDs", "Open Timer Descriptors"),
    names("signal", "SigFDs", "Open Signal Descriptors"),
    names("eventpolls", "EvPollFDs", "Open Event Poll Descriptors"),
    names("other", "OtherFDs", "Other Open Descriptors"),
];

impl FileKind {
    fn of(name: &[u8]) -> Self {
        if name.starts_with(b"/") {
            return Self::File;
        }
        if name.starts_with(b"socket:") {
            return Self::Socket;
        }
        if name.starts_with(b"pipe:") {
            return Self::Pipe;
        }
        match name.strip_prefix(b"anon_inode:").unwrap_or(name) {
            b"inotify" => Self::Inotify,
            b"[eventfd]" => Self::Event,
            b"[eventpoll]" => Self::EventPoll,
            b"[timerfd]" => Self::Timer,
            b"[signalfd]" => Self::Signal,
            _ => Self::Other,
        }
    }
}

/// How many there are of each kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileCounts([u32; KINDS.len()]);

impl FileCounts {
    pub fn add(&mut self, kind: FileKind) {
        if let Some(count) = self.0.get_mut(kind as usize) {
            *count = count.saturating_add(1);
        }
    }

    /// `kind` is the place of a [`FileKind`].
    pub fn of(&self, kind: usize) -> u32 {
        self.0.get(kind).copied().unwrap_or(0)
    }

    pub fn sum(&self) -> u64 {
        self.0.into_iter().map(u64::from).sum()
    }
}

/// One descriptor of a process.
#[derive(Clone, Copy, Debug)]
struct Descriptor {
    number: u32,
    /// Its place in [`OpenFiles`].
    file: u32,
    /// Of the link and not of the file. Another one means another file, but the same can be another file too.
    inode: u64,
    /// Scans until its link is read again, and how many these were the last time.
    wait: u16,
    step: u16,
}

/// The descriptors of a process, in the order of their numbers.
#[derive(Debug, Default)]
pub struct Descriptors {
    list: Vec<Descriptor>,
    /// Each descriptor counts here, also when two of them are the same file.
    pub counts: FileCounts,
}

impl Descriptors {
    pub fn len(&self) -> usize {
        self.list.len()
    }
}

/// How many descriptors there may be for each of the most files. Many can stand for the same one.
const DUPLICATES: usize = 10;

#[derive(Clone, Copy, Debug)]
struct OpenFile {
    hash: u64,
    /// How many descriptors stand for it; a place with none is free.
    uses: u32,
    kind: FileKind,
    /// The last target that counted it.
    counted: u32,
}

/// Numbers that show what the reading of descriptors cost.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinkCounts {
    pub links_read: u64,
    /// Files that no process had open before.
    pub files_new: u64,
    pub inodes_changed: u64,
    pub links_changed: u64,
}

/// All files that some process has open.
#[derive(Debug)]
pub struct OpenFiles {
    files: Vec<OpenFile>,
    free: Vec<u32>,
    places: FxHashMap<u64, u32>,
    /// What [`Self::count`] marks the files of a target with.
    target: u32,
    /// The longest time in scans that a link is not read again, and over how many scans this is spread.
    wait_max: u32,
    spread: u32,
    old: Vec<Descriptor>,
    /// All descriptors of all processes.
    uses: usize,
    /// More different files than this are too many, and also more descriptors of a single process.
    pub most: usize,
    /// It was logged that there are too many.
    pub limit_logged: bool,
    pub links: LinkCounts,
}

impl OpenFiles {
    /// A link is read again after `cache` seconds at the latest, with `update_every` seconds between two scans.
    pub fn new(cache: u32, update_every: u32) -> Self {
        Self {
            files: Vec::new(),
            free: Vec::new(),
            places: FxHashMap::default(),
            target: 0,
            wait_max: cache / update_every.max(1),
            spread: cache.min(10),
            old: Vec::new(),
            uses: 0,
            most: usize::MAX,
            limit_logged: false,
            links: LinkCounts::default(),
        }
    }

    pub fn len(&self) -> usize {
        self.places.len()
    }

    pub fn are_too_many(&self) -> bool {
        self.len() > self.most || self.uses > self.most.saturating_mul(DUPLICATES)
    }

    /// Takes one more use of the file of this name.
    fn open(&mut self, name: &[u8]) -> u32 {
        self.uses += 1;
        let hash = XxHash3_64::oneshot(name);
        if let Some(place) = self.places.get(&hash) {
            if let Some(file) = self.files.get_mut(*place as usize) {
                file.uses += 1;
            }
            return *place;
        }
        self.links.files_new += 1;
        let file = OpenFile {
            hash,
            uses: 1,
            kind: FileKind::of(name),
            counted: 0,
        };
        let free = self.free.pop();
        let place = match free.and_then(|place| Some((place, self.files.get_mut(place as usize)?)))
        {
            Some((place, free)) => {
                *free = file;
                place
            }
            None => {
                self.files.push(file);
                (self.files.len() - 1) as u32
            }
        };
        self.places.insert(hash, place);
        place
    }

    fn close(&mut self, place: u32) {
        let Some(file) = self.files.get_mut(place as usize) else {
            return;
        };
        file.uses = file.uses.saturating_sub(1);
        self.uses = self.uses.saturating_sub(1);
        if file.uses == 0 {
            self.places.remove(&file.hash);
            self.free.push(place);
        }
    }

    fn kind(&self, place: u32) -> FileKind {
        self.files
            .get(place as usize)
            .map_or(FileKind::Other, |file| file.kind)
    }

    /// Begins to look at the descriptors of a process.
    pub fn walk<'a>(&'a mut self, descriptors: &'a mut Descriptors) -> Walk<'a> {
        self.old.clear();
        self.old.append(&mut descriptors.list);
        descriptors.counts = FileCounts::default();
        Walk {
            open: self,
            descriptors,
            next: 0,
        }
    }

    pub fn close_all(&mut self, descriptors: &mut Descriptors) {
        // also gives back the room, which can be much
        for descriptor in std::mem::take(&mut descriptors.list) {
            self.close(descriptor.file);
        }
        descriptors.counts = FileCounts::default();
    }

    /// Begins to count the different files of another target.
    pub fn begin_target(&mut self) {
        self.target = self.target.wrapping_add(1);
    }

    /// Adds the files of a process that no process of the target had before.
    pub fn count(&mut self, descriptors: &Descriptors, counts: &mut FileCounts) {
        for descriptor in &descriptors.list {
            if let Some(file) = self.files.get_mut(descriptor.file as usize)
                && file.counted != self.target
            {
                file.counted = self.target;
                counts.add(file.kind);
            }
        }
    }
}

/// One look at the descriptors of a process. Systems list them in the order of their numbers, so that they are compared
/// with those of the last look by going along both lists. What is not listed any more is closed at the end.
pub struct Walk<'a> {
    open: &'a mut OpenFiles,
    descriptors: &'a mut Descriptors,
    /// The first of the old ones that was not compared yet.
    next: usize,
}

impl Walk<'_> {
    /// True when the process has more than it may. The rest is then of no interest.
    pub fn are_too_many(&self) -> bool {
        self.descriptors.len() > self.open.most
    }

    fn last_time(&mut self, number: u32) -> Option<Descriptor> {
        while let Some(old) = self.open.old.get(self.next).copied() {
            if old.number > number {
                return None;
            }
            if old.number == number {
                return Some(old);
            }
            self.open.close(old.file);
            self.next += 1;
        }
        None
    }

    fn keep(&mut self, descriptor: Descriptor) {
        self.descriptors.counts.add(self.open.kind(descriptor.file));
        self.descriptors.list.push(descriptor);
    }

    /// True when this descriptor need not be read now. If not, [`Self::found`] is to be called with its link.
    #[cfg_attr(
        not(target_os = "linux"),
        allow(dead_code, reason = "others tell all at once")
    )]
    pub fn still_known(&mut self, number: u32, inode: u64) -> bool {
        let Some(mut old) = self.last_time(number) else {
            return false;
        };
        if old.inode != inode {
            self.open.links.inodes_changed += 1;
            return false;
        }
        if old.wait == 0 {
            return false;
        }
        old.wait -= 1;
        self.next += 1;
        self.keep(old);
        true
    }

    /// The link of a descriptor. Systems that know it without a further call only call this.
    pub fn found(&mut self, number: u32, inode: u64, name: &[u8]) {
        self.open.links.links_read += 1;
        let file = self.open.open(name);
        let mut step = 0;
        if let Some(old) = self.last_time(number) {
            self.next += 1;
            self.open.close(old.file);
            if old.file == file && old.inode == inode {
                step = old.step;
            } else if old.file != file {
                self.open.links.links_changed += 1;
            }
        }
        let step = self.next_step(number, step);
        self.keep(Descriptor {
            number,
            file,
            inode,
            wait: step,
            step,
        });
    }

    /// The pause grows with each look, and differently for each descriptor, so that they are not all read in one scan.
    fn next_step(&self, number: u32, step: u16) -> u16 {
        let spread = self.open.spread;
        if spread == 0 {
            return 0;
        }
        let turn = number % spread;
        let max = self.open.wait_max + turn;
        let mut step = u32::from(step) + 1;
        if step % spread == turn {
            step += 1;
        }
        // the first three are what the process was started with, and hardly change
        if step > max || (number <= 2 && step > 5) {
            step = max;
        }
        u16::try_from(step).unwrap_or(u16::MAX)
    }
}

impl Drop for Walk<'_> {
    fn drop(&mut self) {
        while let Some(old) = self.open.old.get(self.next).copied() {
            self.open.close(old.file);
            self.next += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One look at the given descriptors; returns the numbers of those whose link was read.
    fn look(open: &mut OpenFiles, process: &mut Descriptors, now: &[(u32, u64, &str)]) -> Vec<u32> {
        let mut read = Vec::new();
        let mut walk = open.walk(process);
        for (number, inode, name) in now {
            if !walk.still_known(*number, *inode) {
                walk.found(*number, *inode, name.as_bytes());
                read.push(*number);
            }
        }
        read
    }

    #[test]
    fn kinds_are_told_by_the_link() {
        let kinds = [
            ("/tmp/a (deleted)", FileKind::File),
            ("pipe:[1]", FileKind::Pipe),
            ("socket:[1]", FileKind::Socket),
            ("anon_inode:inotify", FileKind::Inotify),
            ("inotify", FileKind::Inotify),
            ("anon_inode:[eventfd]", FileKind::Event),
            ("anon_inode:[eventpoll]", FileKind::EventPoll),
            ("anon_inode:[timerfd]", FileKind::Timer),
            ("anon_inode:[signalfd]", FileKind::Signal),
            ("anon_inode:[perf_event]", FileKind::Other),
            ("net:[4026531840]", FileKind::Other),
        ];
        for (name, kind) in kinds {
            assert_eq!(FileKind::of(name.as_bytes()), kind, "{name}");
        }
    }

    #[test]
    fn a_link_that_stays_is_read_less_and_less_often() {
        let mut open = OpenFiles::new(60, 1);
        let mut process = Descriptors::default();
        let now = [(7, 1, "/a")];
        let read: Vec<usize> = (0..400)
            .filter(|_| !look(&mut open, &mut process, &now).is_empty())
            .collect();
        assert_eq!(read[..4], [0, 2, 5, 9]);
        assert!(read.windows(2).all(|two| two[1] - two[0] <= 68));
        assert!(read.len() < 30, "{read:?}");
        assert_eq!(process.counts.of(FileKind::File as usize), 1);
        assert_eq!(open.len(), 1);
    }

    #[test]
    fn without_a_cache_each_look_reads() {
        let mut open = OpenFiles::new(0, 1);
        let mut process = Descriptors::default();
        for _ in 0..5 {
            assert_eq!(look(&mut open, &mut process, &[(3, 1, "/a")]), [3]);
        }
    }

    #[test]
    fn files_are_closed_when_they_are_not_listed() {
        let mut open = OpenFiles::new(60, 1);
        let (mut one, mut two) = (Descriptors::default(), Descriptors::default());
        look(
            &mut open,
            &mut one,
            &[(0, 1, "/a"), (1, 2, "/a"), (4, 3, "socket:[1]")],
        );
        look(&mut open, &mut two, &[(9, 1, "/a")]);
        assert_eq!(
            (
                open.len(),
                one.counts.of(FileKind::File as usize),
                one.counts.of(FileKind::Socket as usize)
            ),
            (2, 2, 1)
        );

        look(&mut open, &mut one, &[(1, 2, "/a"), (5, 9, "pipe:[1]")]);
        assert_eq!(
            (
                one.counts.of(FileKind::File as usize),
                one.counts.of(FileKind::Pipe as usize)
            ),
            (1, 1)
        );
        assert_eq!(open.len(), 2);

        open.close_all(&mut one);
        assert_eq!(open.len(), 1);
        open.close_all(&mut two);
        assert_eq!(open.len(), 0);
        // places are used again
        look(&mut open, &mut one, &[(1, 2, "/b"), (2, 2, "/c")]);
        assert_eq!(open.files.len(), 2);
    }

    #[test]
    fn another_inode_or_another_link_is_another_file() {
        let mut open = OpenFiles::new(60, 1);
        let mut process = Descriptors::default();
        look(&mut open, &mut process, &[(3, 1, "/a")]);
        assert_eq!(look(&mut open, &mut process, &[(3, 2, "/b")]), [3]);
        assert_eq!(open.len(), 1);
        // the same inode with another link is seen when it is read again
        let read =
            (0..10).any(|_| !look(&mut open, &mut process, &[(3, 2, "pipe:[1]")]).is_empty());
        assert!(read);
        assert_eq!(
            (
                process.counts.of(FileKind::Pipe as usize),
                process.counts.of(FileKind::File as usize)
            ),
            (1, 0)
        );
        assert_eq!(open.links.links_changed, 2);
    }

    #[test]
    fn a_target_counts_each_file_once() {
        let mut open = OpenFiles::new(60, 1);
        let (mut one, mut two) = (Descriptors::default(), Descriptors::default());
        look(
            &mut open,
            &mut one,
            &[(0, 1, "/a"), (1, 1, "/a"), (2, 1, "/b")],
        );
        look(&mut open, &mut two, &[(0, 1, "/a"), (1, 1, "/c")]);
        let mut counts = FileCounts::default();
        open.begin_target();
        open.count(&one, &mut counts);
        open.count(&two, &mut counts);
        assert_eq!(counts.of(FileKind::File as usize), 3);
        let mut again = FileCounts::default();
        open.begin_target();
        open.count(&two, &mut again);
        assert_eq!(again.of(FileKind::File as usize), 2);
    }
}
