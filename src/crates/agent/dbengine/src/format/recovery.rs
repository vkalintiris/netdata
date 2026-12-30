// SPDX-License-Identifier: GPL-3.0-or-later
//! What a tier does with its directory at startup (C: `scan_data_files`, `journalfile_load` and the registry
//! population that follows).
//!
//! C deletes what it judges invalid: journals without a datafile, and the whole pair of a datafile that cannot be
//! opened or has a bad superblock, or whose journal cannot be replayed and has no usable journal v2. Here such files
//! are renamed instead ([`TierDir::set_aside`]), so that a wrong judgement does not destroy history. [`Event`]
//! reports each of them. The space they take is not charged to the tier.
//!
//! A file that cannot be renamed keeps its name and its content: nothing is written over it or removes it, and new
//! pairs take higher numbers. So does a pair that cannot be read for now, because of permissions, a full table of open
//! files or a disk with errors: the tier goes on without it, and the next start tries it again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;

use nd_base::Seconds;

use super::files::{self, Aligned, Datafile, FileKind, Journal, TierDir};
use super::index::{IndexBuilder, IndexPage};
use super::journal_v1::{self, Damage, Transaction};
use super::journal_v2::{JournalV2, Rejected};
use super::validate::{latest_acceptable_time_s, validate};
use super::{BLOCK_SIZE, MAX_DATAFILES, PageDescriptor, block_ceil, block_floor};
use crate::Uuid;

/// The metric registry recovery fills. [`MetricTable`] is a plain implementation.
pub trait Registry {
    /// The latest collection frequency of a metric, or 0 when it is not known.
    fn update_every_s(&self, uuid: &Uuid) -> u32;
    /// Adds the metric if it is new, and widens its retention. Zero times mean unknown.
    fn expand_retention(
        &mut self,
        uuid: &Uuid,
        first_time_s: Seconds,
        last_time_s: Seconds,
        update_every_s: u32,
    );
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Retention {
    pub first_time_s: Seconds,
    pub last_time_s: Seconds,
    pub update_every_s: u32,
}

/// A registry in a map, with the rules of C's `mrg_metric_expand_retention`.
#[derive(Debug, Default)]
pub struct MetricTable(pub HashMap<Uuid, Retention>);

impl Registry for MetricTable {
    fn update_every_s(&self, uuid: &Uuid) -> u32 {
        self.0.get(uuid).map_or(0, |r| r.update_every_s)
    }

    fn expand_retention(
        &mut self,
        uuid: &Uuid,
        first: Seconds,
        last: Seconds,
        update_every_s: u32,
    ) {
        let Some(metric) = self.0.get_mut(uuid) else {
            self.0.insert(
                *uuid,
                Retention {
                    first_time_s: first,
                    last_time_s: last,
                    update_every_s,
                },
            );
            return;
        };
        if first > 0 && (metric.first_time_s <= 0 || first < metric.first_time_s) {
            metric.first_time_s = first;
        }
        if last > 0 {
            if metric.last_time_s <= 0 || last > metric.last_time_s {
                metric.last_time_s = last;
                if update_every_s > 0 {
                    metric.update_every_s = update_every_s;
                }
            }
        } else if update_every_s > 0 && metric.update_every_s == 0 {
            metric.update_every_s = update_every_s;
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// The tier number. Tier 0 does not keep appending to day-old data.
    pub tier: usize,
    /// The size datafiles are filled to; see [`target_datafile_size`].
    pub target_datafile_size: u64,
    /// Verify every checksum of every journal v2 while loading.
    pub journal_integrity_check: bool,
    /// The current time. Stored times past [`latest_acceptable_time_s`] of it are not believed.
    pub now_s: Seconds,
}

/// The size a datafile is filled to for a tier's disk quota (0 = unlimited): C's `rrdeng_target_data_file_size`.
pub fn target_datafile_size(max_disk_space: u64) -> u64 {
    const MIN: u64 = 512 * 1024;
    const MAX: u64 = 1 << 40;
    if max_disk_space == 0 {
        MAX
    } else {
        (max_disk_space / 100).clamp(MIN, MAX)
    }
}

/// Something worth logging that happened during recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    UnknownFile(String),
    OrphanJournalSetAside(u32, FileKind),
    PairSetAside(u32, PairError),
    /// A pair that cannot be read for now stays where it is.
    PairLeftOut(u32, PairError),
    /// An invalid journal v2 made way for a new one.
    JournalV2SetAside(u32),
    /// A file that should have been set aside is still there.
    SetAsideFailed(u32, FileKind, io::ErrorKind),
    /// A new pair could not be created; the tier goes on with the datafiles it has.
    PairNotCreated(u32, io::ErrorKind),
    JournalV2Rejected(u32, Rejected),
    /// A journal v2 is there but cannot be read; `InvalidData` when it is not a file of a possible size.
    JournalV2Unreadable(u32, io::ErrorKind),
    JournalDamaged(u32, Damage),
    /// The journal could not be read to its end.
    JournalReadFailed(u32, io::ErrorKind),
    /// Pages with times later than the clock were kept: it may be behind.
    PagesAhead {
        fileno: u32,
        count: u64,
    },
    /// Replay left out pages that failed validation. One event per journal keeps the list short.
    PagesRejected {
        fileno: u32,
        count: u64,
        first: PageDescriptor,
    },
    JournalV2Written(u32),
    /// Indexing failed; the pages stay pending and a later attempt can write the file.
    JournalV2NotWritten(u32, String),
    /// A rejected journal v2 could not be rebuilt from its journal v1.
    NotRebuilt(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairError {
    DatafileUnreadable(io::ErrorKind),
    DatafileInvalid,
    JournalUnreadable(io::ErrorKind),
    JournalInvalid,
}

impl PairError {
    /// Whether the files may be good, and only the system could not read them.
    fn may_pass(self) -> bool {
        let kind = match self {
            Self::DatafileUnreadable(kind) | Self::JournalUnreadable(kind) => kind,
            Self::DatafileInvalid | Self::JournalInvalid => return false,
        };
        !matches!(kind, io::ErrorKind::NotFound | io::ErrorKind::IsADirectory)
    }
}

/// The journal v2 of a datafile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexFile {
    pub size: u64,
    pub first_time_s: Seconds,
    pub last_time_s: Seconds,
}

/// A datafile after recovery.
#[derive(Clone, Debug, Default)]
pub struct RecoveredDatafile {
    pub fileno: u32,
    /// Where its next extent would go.
    pub position: u64,
    /// The disk space charged for its journal v1: where its next transaction would go.
    pub journal_position: u64,
    pub journal_v2: Option<IndexFile>,
    /// The size of a journal v2 that is on disk but cannot be used.
    pub rejected_v2_size: u64,
    /// Pages replayed from the journal v1 that no journal v2 covers: the content of the open cache.
    pub open_pages: Vec<IndexPage>,
    pub samples: u64,
    pub samples_estimated: bool,
    /// Its journal v1 was replayed in this run.
    pub replayed: bool,
    /// Not all of its pages are known, because a journal could not be read for now. An index of those that are known
    /// would hide the others for good.
    pub incomplete: bool,
    /// Times of the replayed pages, 0 when there were none.
    pub first_time_s: Seconds,
    pub last_time_s: Seconds,
}

impl RecoveredDatafile {
    /// An indexed datafile takes no more extents: its journal v2 records the size of the journal v1. C has that
    /// journal closed, so a first write to such a last datafile fails and rotates to a new pair.
    pub fn is_sealed(&self) -> bool {
        self.journal_v2.is_some()
    }

    /// Whether it may take new extents and be indexed later.
    pub fn may_index(&self) -> bool {
        self.rejected_v2_size == 0 && !self.incomplete
    }

    pub fn disk_space(&self) -> u64 {
        self.position
            + self.journal_position
            + self.journal_v2.map_or(0, |v| v.size)
            + self.rejected_v2_size
    }
}

/// The state of a tier directory after recovery.
#[derive(Debug, Default)]
pub struct Recovered {
    /// In file number order. The last one takes new extents.
    pub datafiles: Vec<RecoveredDatafile>,
    /// The highest file number of a datafile seen or created, or of a file that could not be set aside.
    pub last_fileno: u32,
    pub next_transaction_id: u64,
    /// The oldest time of the tier, if anything is stored.
    pub first_time_s: Option<Seconds>,
    pub events: Vec<Event>,
}

impl Recovered {
    pub fn disk_space(&self) -> u64 {
        self.datafiles
            .iter()
            .map(RecoveredDatafile::disk_space)
            .sum()
    }

    fn lower_first_time(&mut self, time: Seconds) {
        if self.first_time_s.is_none_or(|old| time < old) {
            self.first_time_s = Some(time);
        }
    }
}

struct Recovery<'a, R> {
    dir: &'a TierDir,
    options: Options,
    registry: &'a mut R,
    state: Recovered,
    /// Datafiles whose journal v2 on disk was found invalid.
    invalid_v2: BTreeSet<u32>,
    /// Those of them whose invalid journal v2 could not be renamed.
    stuck_v2: BTreeSet<u32>,
    /// Datafiles whose journal v2 is there and cannot be read for now.
    unread_v2: BTreeSet<u32>,
    /// The highest number of a file that could not be renamed or read, 0 when there is none.
    stuck_fileno: u32,
}

/// What [`Recovery::set_aside`] did.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Aside {
    Moved,
    Absent,
    /// The file is still under its name.
    Stuck,
}

/// Brings a tier directory, which must exist, to the state the engine runs from. A directory without datafiles
/// gets its first pair.
pub fn recover<R: Registry>(
    dir: &TierDir,
    options: Options,
    registry: &mut R,
) -> io::Result<Recovered> {
    let mut recovery = Recovery {
        dir,
        options,
        registry,
        state: Recovered {
            next_transaction_id: 1,
            ..Recovered::default()
        },
        invalid_v2: BTreeSet::new(),
        stuck_v2: BTreeSet::new(),
        unread_v2: BTreeSet::new(),
        stuck_fileno: 0,
    };
    recovery.run()?;
    Ok(recovery.state)
}

impl<R: Registry> Recovery<'_, R> {
    fn run(&mut self) -> io::Result<()> {
        let filenos = self.scan()?;
        let mut create = filenos.is_empty();
        self.state.last_fileno = filenos.last().copied().unwrap_or(0);
        for fileno in filenos {
            create |= self.load(fileno);
        }
        if self.state.datafiles.is_empty() {
            self.state.last_fileno = 0;
            create = true;
        }
        // a new pair must not write over a file that is still under its name
        self.state.last_fileno = self.state.last_fileno.max(self.stuck_fileno);
        if create {
            self.create_pair()?;
        }
        self.populate();
        Ok(())
    }

    /// The numbers of the datafiles, after setting aside journals that have none. C leaves them when there is no
    /// datafile at all, and then truncates one with the journal of its first pair.
    fn scan(&mut self) -> io::Result<Vec<u32>> {
        let mut names: Vec<_> = fs::read_dir(self.dir.path())?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<io::Result<_>>()?;
        names.sort();

        let mut datafiles = BTreeSet::new();
        let mut journals = BTreeSet::new();
        for name in names {
            // C stops listing at the limit
            if datafiles.len() == MAX_DATAFILES {
                break;
            }
            match name.to_str().and_then(FileKind::parse) {
                Some((FileKind::Datafile, fileno)) => {
                    datafiles.insert(fileno);
                }
                Some((_, fileno)) => {
                    journals.insert(fileno);
                }
                None => self
                    .state
                    .events
                    .push(Event::UnknownFile(name.to_string_lossy().into_owned())),
            }
        }

        for &fileno in journals.difference(&datafiles) {
            for kind in [FileKind::Journal, FileKind::JournalV2] {
                if self.set_aside(fileno, kind) == Aside::Moved {
                    self.state
                        .events
                        .push(Event::OrphanJournalSetAside(fileno, kind));
                }
            }
        }
        Ok(datafiles.into_iter().collect())
    }

    /// Sets a file aside if it is there.
    fn set_aside(&mut self, fileno: u32, kind: FileKind) -> Aside {
        match self.dir.set_aside(kind, fileno) {
            Ok(_) => Aside::Moved,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Aside::Absent,
            Err(e) => {
                self.stuck_fileno = self.stuck_fileno.max(fileno);
                self.state
                    .events
                    .push(Event::SetAsideFailed(fileno, kind, e.kind()));
                Aside::Stuck
            }
        }
    }

    fn create_pair(&mut self) -> io::Result<()> {
        let fileno = self
            .state
            .last_fileno
            .checked_add(1)
            .ok_or_else(|| io::Error::other("out of file numbers"))?;
        let created = files::create_pair(self.dir, fileno);
        match created {
            Ok((datafile, journal)) => {
                self.state.last_fileno = fileno;
                self.state.datafiles.push(RecoveredDatafile {
                    fileno,
                    position: Datafile::position(&datafile),
                    journal_position: Journal::position(&journal),
                    ..RecoveredDatafile::default()
                });
                Ok(())
            }
            // C goes on with the datafiles it has
            Err(error) if self.state.datafiles.is_empty() => Err(error),
            Err(error) => {
                self.state
                    .events
                    .push(Event::PairNotCreated(fileno, error.kind()));
                Ok(())
            }
        }
    }

    fn set_pair_aside(&mut self, fileno: u32, error: PairError) {
        for kind in [FileKind::JournalV2, FileKind::Journal, FileKind::Datafile] {
            self.set_aside(fileno, kind);
        }
        self.state.events.push(Event::PairSetAside(fileno, error));
    }

    /// Goes on without a pair. Returns true when new extents need a new pair.
    fn leave_out(&mut self, fileno: u32, error: PairError) -> bool {
        if error.may_pass() || self.unread_v2.contains(&fileno) {
            self.stuck_fileno = self.stuck_fileno.max(fileno);
            self.state.events.push(Event::PairLeftOut(fileno, error));
            return fileno == self.state.last_fileno;
        }
        self.set_pair_aside(fileno, error);
        false
    }

    /// Loads one pair. Returns true when new extents need a new pair.
    fn load(&mut self, fileno: u32) -> bool {
        let mut datafile = RecoveredDatafile {
            fileno,
            ..RecoveredDatafile::default()
        };
        match self.datafile_position(fileno) {
            Ok(position) => datafile.position = position,
            Err(error) => return self.leave_out(fileno, error),
        }
        match self.load_journal(&mut datafile) {
            Ok(create) => {
                self.state.datafiles.push(datafile);
                create
            }
            Err(error) => self.leave_out(fileno, error),
        }
    }

    fn datafile_position(&self, fileno: u32) -> Result<u64, PairError> {
        let unreadable = |e: io::Error| PairError::DatafileUnreadable(e.kind());
        let file = self
            .dir
            .open(&self.dir.file(FileKind::Datafile, fileno), false)
            .map_err(unreadable)?;
        let metadata = file.metadata().map_err(unreadable)?;
        if !metadata.is_file() || metadata.len() < BLOCK_SIZE as u64 {
            return Err(PairError::DatafileInvalid);
        }
        if !files::has_superblock(&file, FileKind::Datafile).map_err(unreadable)? {
            return Err(PairError::DatafileInvalid);
        }
        Ok(block_ceil(metadata.len()))
    }

    fn load_journal(&mut self, datafile: &mut RecoveredDatafile) -> Result<bool, PairError> {
        let fileno = datafile.fileno;
        // the newest datafile is always replayed
        if fileno != self.state.last_fileno
            && let Some(journal) = self.open_journal_v2(fileno)
        {
            datafile.journal_v2 = Some(IndexFile {
                size: journal.len() as u64,
                first_time_s: journal.first_time_s(),
                last_time_s: journal.last_time_s(),
            });
        }

        let loaded = datafile.journal_v2.is_some();
        let unreadable = |e: io::Error| PairError::JournalUnreadable(e.kind());
        let path = self.dir.file(FileKind::Journal, fileno);
        let file = match self.dir.open(&path, false) {
            Ok(file) => file,
            Err(_) if loaded => return Ok(false),
            Err(error) => return Err(unreadable(error)),
        };
        let metadata = file.metadata().map_err(unreadable)?;
        if !metadata.is_file() || metadata.len() < BLOCK_SIZE as u64 {
            return Err(PairError::JournalInvalid);
        }
        if loaded {
            datafile.journal_position = metadata.len();
            return Ok(false);
        }
        drop(file);

        self.replay(datafile)?;

        let is_last = fileno == self.state.last_fileno;
        let old = self.options.tier == 0
            && datafile.last_time_s > 0
            && self.options.now_s - datafile.last_time_s > 86400;
        if is_last && datafile.position <= self.options.target_datafile_size / 3 && !old {
            return Ok(false);
        }
        self.index(datafile);
        Ok(is_last)
    }

    /// Loads and validates a journal v2, without looking at its metric list.
    fn open_journal_v2(&mut self, fileno: u32) -> Option<JournalV2<Vec<u8>>> {
        let v1_size = fs::metadata(self.dir.file(FileKind::Journal, fileno)).map_or(0, |m| m.len());
        let bytes = match self.read_journal_v2(fileno) {
            Ok(bytes) => bytes,
            Err(error) => {
                // a datafile that was never indexed has no journal v2
                if error.kind() != io::ErrorKind::NotFound {
                    self.cannot_read_v2(fileno, error.kind());
                }
                return None;
            }
        };
        match JournalV2::parse(bytes, v1_size, self.options.journal_integrity_check) {
            Ok(journal) => Some(journal),
            Err(reason) => {
                self.reject_v2(fileno, reason);
                None
            }
        }
    }

    fn cannot_read_v2(&mut self, fileno: u32, error: io::ErrorKind) {
        // what is no file at all will never be read
        if error != io::ErrorKind::InvalidData {
            self.unread_v2.insert(fileno);
        }
        self.state
            .events
            .push(Event::JournalV2Unreadable(fileno, error));
    }

    fn reject_v2(&mut self, fileno: u32, reason: Rejected) {
        if reason == Rejected::Invalid {
            self.invalid_v2.insert(fileno);
        }
        self.state
            .events
            .push(Event::JournalV2Rejected(fileno, reason));
    }

    /// Keeps an invalid journal v2 that is about to be replaced or removed. False when it is still under its name:
    /// it must then be left alone.
    fn set_invalid_v2_aside(&mut self, fileno: u32) -> bool {
        if self.invalid_v2.remove(&fileno) {
            match self.set_aside(fileno, FileKind::JournalV2) {
                Aside::Moved => self.state.events.push(Event::JournalV2SetAside(fileno)),
                Aside::Absent => {}
                Aside::Stuck => {
                    self.stuck_v2.insert(fileno);
                }
            }
        }
        !self.stuck_v2.contains(&fileno)
    }

    /// The whole file, when its size can be that of a journal v2.
    fn read_journal_v2(&self, fileno: u32) -> io::Result<Vec<u8>> {
        let path = self.dir.file(FileKind::JournalV2, fileno);
        let metadata = fs::metadata(&path)?;
        if !metadata.is_file() || metadata.len() > u64::from(u32::MAX) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::read(path)
    }

    /// Replays the journal v1 into the open pages and the registry.
    fn replay(&mut self, datafile: &mut RecoveredDatafile) -> Result<(), PairError> {
        let fileno = datafile.fileno;
        let unreadable = |e: io::Error| PairError::JournalUnreadable(e.kind());
        let file = self
            .dir
            .open(&self.dir.file(FileKind::Journal, fileno), false)
            .map_err(unreadable)?;
        let size = block_floor(file.metadata().map_err(unreadable)?.len());
        datafile.journal_position = size;
        if !files::has_superblock(&file, FileKind::Journal).map_err(unreadable)? {
            return Err(PairError::JournalInvalid);
        }

        let mut open = OpenPages::default();
        let registry = &mut *self.registry;
        let latest_s = latest_acceptable_time_s(self.options.now_s);
        let mut rejected = None;
        let mut ahead = 0;
        let replayed = journal_v1::replay(
            size,
            |position, out| {
                let mut block = Aligned::zeroed(out.len());
                let read = files::read_blocks(&file, position, &mut block)?;
                out.copy_from_slice(block.bytes());
                Ok(read)
            },
            |transaction| {
                apply(
                    transaction,
                    datafile,
                    &mut open,
                    registry,
                    latest_s,
                    &mut rejected,
                    &mut ahead,
                )
            },
        );
        self.state.next_transaction_id = self
            .state
            .next_transaction_id
            .max(replayed.max_id.wrapping_add(1));
        for damage in replayed.damage {
            self.state
                .events
                .push(Event::JournalDamaged(fileno, damage));
        }
        if let Some(error) = replayed.read_error {
            datafile.incomplete = true;
            self.state
                .events
                .push(Event::JournalReadFailed(fileno, error));
        }

        if ahead > 0 {
            self.state.events.push(Event::PagesAhead {
                fileno,
                count: ahead,
            });
        }
        if let Some((count, first)) = rejected {
            self.state.events.push(Event::PagesRejected {
                fileno,
                count,
                first,
            });
        }

        datafile.open_pages = open.into_vec();
        datafile.replayed = true;
        if datafile.first_time_s > 0 {
            self.state.lower_first_time(datafile.first_time_s);
        }
        Ok(())
    }

    /// Writes the journal v2 from the open pages. On failure they stay open.
    fn index(&mut self, datafile: &mut RecoveredDatafile) {
        if self.unread_v2.contains(&datafile.fileno) {
            datafile.incomplete = true;
        }
        if datafile.incomplete {
            return;
        }
        let mut builder = IndexBuilder::new();
        for page in &datafile.open_pages {
            builder.add(*page);
        }
        let Some(index) = builder.finish() else {
            datafile.samples = 0;
            datafile.samples_estimated = false;
            return;
        };
        let fileno = datafile.fileno;
        if !self.set_invalid_v2_aside(fileno) {
            let path = self.dir.file(FileKind::JournalV2, fileno);
            datafile.rejected_v2_size = fs::metadata(path).map_or(0, |m| m.len());
            self.state.events.push(Event::JournalV2NotWritten(
                fileno,
                "the invalid file in its place could not be set aside".into(),
            ));
            return;
        }
        let written = index
            .encode(datafile.journal_position)
            .map_err(io::Error::other)
            .and_then(|encoded| {
                files::write_journal_v2(self.dir, fileno, &encoded.bytes, &mut || ())?;
                Ok(encoded)
            });
        match written {
            Ok(encoded) => {
                let journal = JournalV2::parse(encoded.bytes, datafile.journal_position, false)
                    .expect("a journal just encoded is valid");
                datafile.journal_v2 = Some(IndexFile {
                    size: journal.len() as u64,
                    first_time_s: journal.first_time_s(),
                    last_time_s: journal.last_time_s(),
                });
                datafile.open_pages.clear();
                if let Some(samples) = encoded.samples {
                    datafile.samples = samples;
                    datafile.samples_estimated = false;
                }
                self.state.events.push(Event::JournalV2Written(fileno));
            }
            Err(error) => self
                .state
                .events
                .push(Event::JournalV2NotWritten(fileno, error.to_string())),
        }
    }

    /// Fills the registry from the journals v2, and rebuilds those whose metric list turns out damaged.
    fn populate(&mut self) {
        let mut datafiles = std::mem::take(&mut self.state.datafiles);
        let mut rejected = Vec::new();
        for (i, datafile) in datafiles.iter_mut().enumerate() {
            if datafile.journal_v2.is_some() && !self.populate_one(datafile) {
                rejected.push(i);
            }
        }
        for i in rejected {
            // a journal v1 replayed in this run has given its pages already
            if !datafiles[i].replayed {
                self.rebuild(&mut datafiles[i]);
            }
        }
        self.state.datafiles = datafiles;
    }

    fn populate_one(&mut self, datafile: &mut RecoveredDatafile) -> bool {
        let fileno = datafile.fileno;
        let Some(loaded) = datafile.journal_v2 else {
            return true;
        };
        let read = self.read_journal_v2(fileno);
        if let Err(error) = &read
            && error.kind() != io::ErrorKind::InvalidData
        {
            self.cannot_read_v2(fileno, error.kind());
            datafile.journal_v2 = None;
            datafile.samples_estimated = true;
            datafile.incomplete = true;
            return false;
        }
        let journal = read
            .ok()
            .and_then(|bytes| JournalV2::parse(bytes, 0, false).ok())
            .filter(JournalV2::metric_list_is_intact);
        let Some(journal) = journal else {
            datafile.journal_v2 = None;
            datafile.rejected_v2_size = loaded.size;
            datafile.samples_estimated = true;
            if !datafile.replayed {
                datafile.samples = 0;
            }
            self.reject_v2(fileno, Rejected::Invalid);
            return false;
        };

        let base = journal.first_time_s();
        let latest_s = latest_acceptable_time_s(self.options.now_s);
        for metric in journal.metrics() {
            let (first, last) = clamp(
                base.wrapping_add(Seconds::from(metric.delta_start_s)),
                base.wrapping_add(Seconds::from(metric.delta_end_s)),
                latest_s,
            );
            self.registry
                .expand_retention(&metric.uuid, first, last, metric.update_every_s);
        }
        (datafile.samples, datafile.samples_estimated) = journal.total_samples();
        // a header without a start time says nothing about the age of the tier
        if base > 0 {
            self.state.lower_first_time(base);
        }
        true
    }

    fn rebuild(&mut self, datafile: &mut RecoveredDatafile) {
        let fileno = datafile.fileno;
        let rejected_size = datafile.rejected_v2_size;
        let position = datafile.journal_position;
        let usable = fs::metadata(self.dir.file(FileKind::Journal, fileno))
            .is_ok_and(|m| m.is_file() && m.len() >= BLOCK_SIZE as u64);
        // unlike at load, a journal that cannot be replayed here moves nothing
        let replayed = match usable {
            true => self.replay(datafile),
            false => Err(PairError::JournalInvalid),
        };
        if let Err(error) = replayed {
            if let PairError::JournalUnreadable(kind) = error {
                self.state
                    .events
                    .push(Event::JournalReadFailed(fileno, kind));
            }
            datafile.journal_position = position;
            self.state.events.push(Event::NotRebuilt(fileno));
            return;
        }
        self.index(datafile);
        if datafile.journal_v2.is_some() {
            datafile.rejected_v2_size = 0;
            return;
        }
        if datafile.incomplete {
            return;
        }
        // move the bad file away, so that the next start replays the journal v1
        self.state.events.push(Event::NotRebuilt(fileno));
        if !self.set_invalid_v2_aside(fileno) {
            datafile.rejected_v2_size = rejected_size;
            return;
        }
        match fs::remove_file(self.dir.file(FileKind::JournalV2, fileno)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                datafile.rejected_v2_size = rejected_size
            }
            _ => datafile.rejected_v2_size = 0,
        }
    }
}

/// C's `mrg_update_metric_retention_and_granularity_by_uuid`: no time in the future, first not after last.
fn clamp(first: Seconds, last: Seconds, latest_s: Seconds) -> (Seconds, Seconds) {
    let last = last.min(latest_s);
    (first.min(last), last)
}

/// The open pages of one datafile: one per metric and start time. A longer page replaces a shorter one.
#[derive(Default)]
struct OpenPages {
    pages: BTreeMap<u64, IndexPage>,
    by_key: HashMap<(Uuid, Seconds), u64>,
    next: u64,
}

impl OpenPages {
    fn add(&mut self, page: IndexPage) {
        let key = (page.uuid, page.start_time_s);
        if let Some(&old) = self.by_key.get(&key) {
            if page.end_time_s <= self.pages[&old].end_time_s {
                return;
            }
            self.pages.remove(&old);
        }
        self.by_key.insert(key, self.next);
        self.pages.insert(self.next, page);
        self.next += 1;
    }

    fn into_vec(self) -> Vec<IndexPage> {
        self.pages.into_values().collect()
    }
}

fn apply<R: Registry>(
    transaction: Transaction,
    datafile: &mut RecoveredDatafile,
    open: &mut OpenPages,
    registry: &mut R,
    latest_s: Seconds,
    rejected: &mut Option<(u64, PageDescriptor)>,
    ahead: &mut u64,
) {
    for descriptor in &transaction.descriptors {
        let known = registry.update_every_s(&descriptor.uuid);
        // A page that is only ahead of the clock is kept, unlike in C. Nothing tells a clock that was ahead when the page
        // was written from one that is behind now, by any distance: a dead battery puts it decades back. What no index
        // can hold is damage.
        let Some(valid) = validate(descriptor, known, Seconds::from(u32::MAX)) else {
            rejected.get_or_insert((0, *descriptor)).0 += 1;
            continue;
        };
        if valid.end_time_s > latest_s {
            *ahead += 1;
        }
        datafile.samples = datafile.samples.saturating_add(valid.entries);
        let (first, last) = clamp(valid.start_time_s, valid.end_time_s, latest_s);
        registry.expand_retention(&descriptor.uuid, first, last, valid.update_every_s);
        open.add(IndexPage {
            uuid: descriptor.uuid,
            start_time_s: valid.start_time_s,
            end_time_s: valid.end_time_s,
            update_every_s: valid.update_every_s,
            extent_offset: transaction.extent_offset,
            extent_size: transaction.extent_size,
        });
        if datafile.first_time_s == 0 || valid.start_time_s < datafile.first_time_s {
            datafile.first_time_s = valid.start_time_s;
        }
        datafile.last_time_s = datafile.last_time_s.max(valid.end_time_s);
    }
}
