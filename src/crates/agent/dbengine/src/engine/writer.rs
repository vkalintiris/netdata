// SPDX-License-Identifier: GPL-3.0-or-later
//! The writer of a tier: the only one that changes its files.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use nd_base::Seconds;
use nd_storage::Priority;
use nd_sys::DirLock;
use tracing::{error, info, warn};

use super::aging::Aging;
use super::cache::{Key, Value};
use super::file::{DataFile, FileParts};
use super::guard::contain;
use super::live::{MetricRef, PageData};
use super::queue::{BatchId, Dirty, Work};
use super::sync::lock;
use super::tier::TierState;
use crate::Uuid;
use crate::format::extent::{Extent, StoredPage};
use crate::format::files::{create_pair, write_journal_v2};
use crate::format::index::IndexPage;
use crate::format::journal_v1::Transaction;
use crate::format::{Compression, Datafile, FileKind, Journal};

/// One write takes extents until it has this much: large enough for a disk, and short enough for those that wait for it.
const MAX_WRITE: u64 = 1 << 20;

/// The pair that takes new extents.
pub struct Active {
    pub(crate) file: Arc<DataFile>,
    pub(crate) data: Datafile,
    pub(crate) journal: Journal,
}

pub struct Writer {
    pub(crate) tier: Arc<TierState>,
    /// `None` after a failed write: the next extent goes to a new pair.
    pub(crate) active: Option<Active>,
    pub(crate) last_fileno: u32,
    pub(crate) next_transaction: u64,
    /// Metrics whose first sample could not be determined, because a file could not be read, sorted. It is tried again.
    pub(crate) unsure: Vec<Uuid>,
    /// The numbers of pairs that could not be deleted, because another program holds them. It is tried again.
    pub(crate) undeleted: Vec<u32>,
    pub(crate) aging: Aging,
    /// Another thread takes pages that were written out of memory.
    pub(crate) settling: Option<Receiver<()>>,
    /// Nobody else changes the files as long as this lives.
    pub(crate) _lock: DirLock,
}

/// The pages of an extent on their way through the hands of the writer.
struct Prepared {
    batch: BatchId,
    /// See [`Dirty::is_apart`].
    is_apart: bool,
    dirty: Vec<Dirty>,
    /// What the metrics hold of them.
    pages: Vec<PageData>,
    /// `None` when all pages were deleted. An error is for pages that cannot be stored anywhere.
    extent: Result<Option<Extent>, String>,
    panicked: bool,
}

/// A metric whose first sample on disk is looked for.
struct Wanted {
    uuid: Uuid,
    first: Option<Seconds>,
    /// A file that cannot be read may have an earlier one.
    is_unsure: bool,
}

impl From<Uuid> for Wanted {
    fn from(uuid: Uuid) -> Self {
        Self {
            uuid,
            first: None,
            is_unsure: false,
        }
    }
}

impl Wanted {
    fn found(&mut self, first: Seconds) {
        self.first = Some(self.first.map_or(first, |before| before.min(first)));
    }
}

/// Extents that are being built, oldest first.
type Building = VecDeque<Receiver<Prepared>>;

/// Tells the others that no writer is left, whatever has ended it.
struct Leaving<'a>(&'a TierState);

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl Writer {
    /// Extents are built by several threads, and written here in order. The next ones are built during a write.
    pub fn run(mut self) {
        let tier = Arc::clone(&self.tier);
        let _leaving = Leaving(&tier);
        let ahead = 4 * tier.shared.builders.threads();
        let mut building = Building::new();
        loop {
            match tier.next_work(building.len(), ahead) {
                Work::Check(number) => {
                    // a panic is logged
                    let _ = self.contained(|writer| {
                        writer.sync();
                        writer.delete_again();
                        writer.index_closed_files();
                        writer.rotate();
                        writer.settle_retention();
                    });
                    tier.checked(number);
                }
                Work::Pages(batch, pages) => building.push_back(prepare(&tier, batch, pages)),
                Work::Nothing => self.store(&mut building),
                Work::End => return,
            }
        }
    }

    /// Runs a part of the work. After a panic in it the writer goes on, with a new pair.
    fn contained<T>(&mut self, work: impl FnOnce(&mut Self) -> T) -> Result<T, String> {
        let result = contain(|| work(self));
        if let Err(panic) = &result {
            self.active = None;
            self.tier.counters.writer_panics.fetch_add(1, Relaxed);
            error!(
                tier = self.tier.number,
                "DBENGINE: the writer panicked, and goes on: {panic}"
            );
        }
        result
    }

    /// Writes the oldest extents that are ready, at least one.
    fn store(&mut self, building: &mut Building) {
        let tier = Arc::clone(&self.tier);
        let mut bytes = 0;
        let mut ready = Vec::new();
        while let Some(first) = building.front() {
            let prepared = match first.try_recv() {
                Err(TryRecvError::Empty) if !ready.is_empty() => break,
                Err(TryRecvError::Empty) => first.recv().ok(),
                prepared => prepared.ok(),
            };
            building.pop_front();
            // the builders end before the writer only when nobody waits for it any more
            let Some(prepared) = prepared else {
                continue;
            };
            match &prepared.extent {
                Ok(Some(extent)) => {
                    bytes += extent.padded_len();
                    ready.push(prepared);
                }
                Ok(None) => tier.batch_done(prepared.batch),
                Err(error) => {
                    if prepared.panicked {
                        tier.counters.writer_panics.fetch_add(1, Relaxed);
                    }
                    error!(
                        tier = tier.number,
                        "DBENGINE: cannot build an extent: {error}"
                    );
                    tier.lose_all(prepared.batch, prepared.dirty);
                }
            }
            if bytes >= MAX_WRITE {
                break;
            }
        }
        if ready.is_empty() {
            return;
        }
        let batches: Vec<_> = ready.iter().map(|prepared| prepared.batch).collect();
        let mut most = ready.len();
        while !ready.is_empty() {
            match self.contained(|writer| writer.write(&mut ready, most)) {
                Ok(Ok(())) => return,
                Ok(Err(error)) => {
                    // in order, so that the oldest are the first to be tried again
                    ready.extend(
                        building
                            .drain(..)
                            .filter_map(|prepared| prepared.recv().ok()),
                    );
                    let refused = ready
                        .into_iter()
                        .map(|refused| (refused.batch, refused.dirty));
                    tier.refused(refused.collect(), &error);
                    return;
                }
                // The panic is logged. One of them has caused it: the others can be stored one by one.
                Err(_) if most > 1 => most = 1,
                Err(_) => {
                    let first = ready.remove(0);
                    tier.lose_all(first.batch, first.dirty);
                }
            }
        }
        // a panic must not leave one behind that a flush waits for
        for batch in batches {
            tier.batch_done(batch);
        }
    }

    /// Writes extents, and takes out those that are stored.
    fn write(&mut self, ready: &mut Vec<Prepared>, mut most: usize) -> io::Result<()> {
        while !ready.is_empty() {
            // what fails on the pair that is there can work on a new one
            let try_again = self.active.is_some();
            match self.append(ready.get(..most).unwrap_or(ready)) {
                Ok((file, offsets)) => {
                    self.tier.disk_works();
                    let written = ready.drain(..offsets.len()).zip(offsets).collect();
                    self.publish(&file, written);
                }
                Err(error) => {
                    self.tier.counters.write_errors.fetch_add(1, Relaxed);
                    if !try_again {
                        return Err(error);
                    }
                    // there may be a place for a little
                    most = 1;
                }
            }
        }
        Ok(())
    }

    /// Writes the first extents, as many as fit into the pair, and their journal records. Returns where they are. After a
    /// failure the pair takes no more.
    fn append(&mut self, ready: &[Prepared]) -> io::Result<(Arc<DataFile>, Vec<u64>)> {
        let extents: Vec<_> = ready
            .iter()
            .filter_map(|prepared| prepared.extent.as_ref().ok()?.as_ref())
            .collect();
        let target = self.tier.target_file_bytes;
        let fitting = |active: &Active| {
            let mut position = active.data.position();
            let fits = |(number, prepared): &(usize, &Prepared)| {
                let extent = prepared.extent.as_ref().ok().and_then(Option::as_ref);
                position += extent.map_or(0, Extent::padded_len);
                // a page that waits to be written may be the one that it overlaps
                position <= target
                    && (*number == 0 || !prepared.is_apart)
                    && !active.file.has_any(prepared.starts())
            };
            ready.iter().enumerate().take_while(fits).count()
        };
        let mut count = self.active.as_ref().map_or(0, fitting);
        if count == 0 {
            if let Err(e) = self.new_pair()
                // better too large a file than no file
                && self.active.is_none()
            {
                return Err(e);
            }
            count = self.active.as_ref().map_or(0, fitting);
        }
        let Some(active) = &mut self.active else {
            return Err(io::Error::other("there is no datafile"));
        };
        let extents = &extents[..count.max(1).min(extents.len())];
        let count = extents.len();
        let first_transaction = self.next_transaction;
        // ids are only counted: after a damaged journal they may start near the end of their range
        self.next_transaction = first_transaction.wrapping_add(count as u64);
        let tier = &self.tier;
        let mut progress = || tier.progress();
        // the journal only after the extents that it names
        let written = active
            .data
            .append(extents, &mut progress)
            .and_then(|offsets| {
                let transactions: Vec<_> = (0u64..)
                    .zip(extents.iter().zip(&offsets))
                    .map(|(n, (extent, &offset))| Transaction {
                        id: first_transaction.wrapping_add(n),
                        extent_offset: offset,
                        extent_size: extent.bytes().len() as u32,
                        descriptors: extent.descriptors().to_vec(),
                    })
                    .collect();
                active.journal.append(&transactions, &mut progress)?;
                Ok(offsets)
            });
        active
            .file
            .data_bytes
            .store(active.data.position(), Relaxed);
        active
            .file
            .journal_bytes
            .store(active.journal.position(), Relaxed);
        let file = Arc::clone(&active.file);
        match written {
            Ok(offsets) => Ok((file, offsets)),
            Err(e) => {
                self.active = None;
                // a full disk must not collect pairs without content
                if file.first_time().is_none() {
                    self.tier
                        .change_files(|files| files.retain(|f| f.fileno != file.fileno));
                    self.delete(&file);
                }
                Err(e)
            }
        }
    }

    /// The pages of these extents are on disk: readers find them there from now on. Another thread takes them out of memory.
    fn publish(&mut self, file: &DataFile, written: Vec<(Prepared, u64)>) {
        let mut stored = Vec::with_capacity(written.len());
        for (prepared, offset) in written {
            match self.contained(|writer| writer.add_to_file(file, &prepared, offset)) {
                Ok(()) => stored.push(prepared),
                // the panic is logged
                Err(_) => self.tier.lose_all(prepared.batch, prepared.dirty),
            }
        }
        // one after the other, so that the pages of a metric leave its memory in their order
        self.settle();
        // whoever waits for these pages finds the disk within its quota
        let _ = self.contained(|writer| writer.rotate());
        let (done, settling) = mpsc::sync_channel(1);
        self.settling = Some(settling);
        let tier = Arc::clone(&self.tier);
        let key = file.key_maker();
        let release = move || {
            for prepared in stored {
                let batch = prepared.batch;
                // the pages are safe whatever happens here, and a flush must not wait for ever
                let _ = contain(|| prepared.release(&tier, &key));
                tier.batch_done(batch);
            }
            let _ = done.send(());
        };
        self.tier
            .shared
            .builders
            .submit(Priority::Internal, release);
    }

    fn add_to_file(&self, file: &DataFile, prepared: &Prepared, offset: u64) {
        let Ok(Some(extent)) = &prepared.extent else {
            return;
        };
        #[cfg(test)]
        crate::format::files::faults::on_publish(self.tier.dir.path());
        let size = extent.bytes().len() as u32;
        let pages = &prepared.pages;
        let index: Vec<_> = prepared
            .dirty
            .iter()
            .zip(pages)
            .map(|(dirty, page)| IndexPage {
                uuid: dirty.metric.entry.uuid,
                start_time_s: page.start,
                end_time_s: page.end,
                update_every_s: page.update_every,
                extent_offset: offset,
                extent_size: size,
            })
            .collect();
        let samples = pages.iter().map(|page| u64::from(page.slots())).sum();
        file.add(&index, samples);
        let before: usize = pages.iter().map(|page| page.page.disk_len()).sum();
        let counters = &self.tier.counters;
        counters.extents_written.fetch_add(1, Relaxed);
        counters
            .bytes_written
            .fetch_add(extent.padded_len(), Relaxed);
        counters
            .bytes_before_compression
            .fetch_add(before as u64, Relaxed);
        counters
            .bytes_after_compression
            .fetch_add(u64::from(size), Relaxed);
    }

    /// Waits until the metrics know what was written. Before that, rotation cannot tell them what is gone.
    fn settle(&mut self) {
        if let Some(settling) = self.settling.take() {
            // an error is the end of the engine
            let _ = settling.recv();
        }
    }

    fn new_pair(&mut self) -> io::Result<()> {
        let fileno = self
            .last_fileno
            .checked_add(1)
            .ok_or_else(|| io::Error::other("out of file numbers"))?;
        let counters = &self.tier.counters;
        let (data, journal) = create_pair(&self.tier.dir, fileno).inspect_err(|_| {
            counters.open_errors.fetch_add(1, Relaxed);
        })?;
        self.last_fileno = fileno;
        counters.files_created.fetch_add(1, Relaxed);
        let file = Arc::new(DataFile::new(
            &self.tier.dir,
            self.tier.number,
            counters,
            FileParts {
                fileno,
                data_bytes: data.position(),
                journal_bytes: journal.position(),
                rejected_index_bytes: 0,
                may_index: true,
                sealed: None,
                open_pages: Vec::new(),
                samples: 0,
            },
        ));
        self.tier
            .change_files(|files| files.push(Arc::clone(&file)));
        info!(
            tier = self.tier.number,
            "DBENGINE: created datafile {fileno}"
        );
        // the pair that is left gets nothing more
        self.sync();
        self.active = Some(Active {
            file,
            data,
            journal,
        });
        self.tier.progress();
        self.index_closed_files();
        Ok(())
    }

    /// Writes the journal v2 of every file but the newest that has none. What fails is tried again at the next check.
    fn index_closed_files(&self) {
        // Pages wait to be written, and there may be little time. The next start does it, as with C.
        if self.tier.closing.load(Relaxed) {
            return;
        }
        let files = self.tier.files();
        let Some((_, closed)) = files.split_last() else {
            return;
        };
        for file in closed {
            if file.is_sealed() || !file.may_index {
                continue;
            }
            let builder = file.index_builder(|uuid| self.tier.registry.has_samples(uuid));
            let Some(index) = builder.finish() else {
                continue;
            };
            // a start of the daemon compares the size in the index with that of the file
            let journal = self.tier.dir.file(FileKind::Journal, file.fileno);
            let written = fs::metadata(journal)
                .and_then(|journal| index.encode(journal.len()).map_err(io::Error::other))
                .and_then(|encoded| {
                    let mut progress = || self.tier.progress();
                    write_journal_v2(&self.tier.dir, file.fileno, &encoded.bytes, &mut progress)
                        .inspect_err(|_| {
                            self.tier.counters.open_errors.fetch_add(1, Relaxed);
                        })?;
                    Ok(encoded)
                });
            self.tier.progress();
            match written {
                Ok(encoded) => {
                    file.seal(encoded.bytes.len() as u64, encoded.samples);
                    info!(
                        tier = self.tier.number,
                        "DBENGINE: indexed datafile {}: {} metrics, {} pages",
                        file.fileno,
                        index.metric_count(),
                        index.page_count()
                    );
                }
                Err(e) if self.tier.logs.index.ready() => warn!(
                    tier = self.tier.number,
                    "DBENGINE: cannot write the journal v2 of datafile {}: {e}", file.fileno
                ),
                Err(_) => {}
            }
        }
    }

    /// Deletes the oldest pairs while the tier is over its limits. At least two pairs stay.
    fn rotate(&mut self) {
        self.aging.look(self.tier.shared.look());
        loop {
            let files = self.tier.files();
            let (Some(oldest), true) = (files.first(), files.len() > 2) else {
                return;
            };
            let Some(reason) = self.exceeded(&files) else {
                return;
            };
            info!(
                tier = self.tier.number,
                "DBENGINE: deleting datafile {}: {reason}", oldest.fileno
            );
            self.settle();
            let tier = Arc::clone(&self.tier);
            let settling = lock(&tier.settling_times);
            self.update_retention(oldest, files.get(1..).unwrap_or_default());
            // Readers see the new retention first: a page that they do not find any more is then known to be deleted.
            oldest.keep_readable();
            oldest.retire();
            self.tier.change_files(|files| {
                files.remove(0);
            });
            drop(settling);
            self.delete(oldest);
            self.tier.progress();
            if let Some(notifier) = &self.tier.shared.notifier {
                notifier.rotated(self.tier.number);
            }
        }
    }

    fn exceeded(&mut self, files: &[Arc<DataFile>]) -> Option<&'static str> {
        if let Some(limit) = self.tier.config.max_retention {
            let now = self.tier.shared.now_s();
            // A file with samples of the future, from a clock that was ahead, is not newer than those after it.
            let last = files
                .iter()
                .map(|file| file.last_time())
                // nor one without any time, of which nothing could be read
                .find(|&last| last != 0 && last <= now);
            if last.is_some_and(|last| last <= now - limit) && self.aging.take(files.len(), limit) {
                return Some("it is older than the retention");
            }
        }
        let limit = self.tier.config.max_disk_bytes;
        // the space that the newest file will take is reserved
        let active = self
            .active
            .as_ref()
            .map_or(0, |active| active.data.position());
        let reserved = self.tier.target_file_bytes.saturating_sub(active);
        (limit != 0 && self.tier.disk_used() + reserved > limit).then_some("the disk quota is used")
    }

    /// Raises the first time of the metrics of a file that goes, to what the other files have.
    pub fn update_retention(&mut self, going: &DataFile, remaining: &[Arc<DataFile>]) {
        let mut metrics = std::mem::take(&mut self.unsure);
        match going.metrics() {
            Ok(list) => metrics.extend(list.into_iter().map(|(uuid, _)| uuid)),
            Err(e) => {
                warn!(
                    tier = self.tier.number,
                    "DBENGINE: the metrics of the deleted datafile {} are looked for in all others: {e}",
                    going.fileno
                );
                metrics.extend(self.tier.registry.stored_until(going.last_time()));
            }
        }
        metrics.sort_unstable();
        metrics.dedup();
        self.look_for(metrics, remaining, going.last_time());
    }

    /// Looks again for the metrics that a file which could not be read may have.
    pub fn settle_retention(&mut self) {
        let unsure = std::mem::take(&mut self.unsure);
        if !unsure.is_empty() {
            self.settle();
            let tier = Arc::clone(&self.tier);
            let _settling = lock(&tier.settling_times);
            self.look_for(unsure, &self.tier.files(), 0);
        }
    }

    /// Finds the first sample on disk of each metric. A damaged file has nothing to offer. One that cannot be read for now
    /// may have older samples, so the metrics are not forgotten, and are looked for again later. `gone` is the last time of the
    /// file that goes.
    fn look_for(&mut self, missing: Vec<Uuid>, files: &[Arc<DataFile>], gone: Seconds) {
        let mut missing: Vec<_> = missing.into_iter().map(Wanted::from).collect();
        for (number, file) in files.iter().enumerate() {
            if missing.is_empty() {
                break;
            }
            match file.metrics() {
                Ok(metrics) => {
                    // both lists are sorted
                    let mut metrics = metrics.into_iter().peekable();
                    for wanted in &mut missing {
                        while metrics.next_if(|(uuid, _)| *uuid < wanted.uuid).is_some() {}
                        if let Some((_, first)) = metrics.next_if(|(uuid, _)| *uuid == wanted.uuid)
                        {
                            wanted.found(first);
                        }
                    }
                }
                Err(e) => {
                    warn!(
                        tier = self.tier.number,
                        "DBENGINE: retention is updated without a file: {e}"
                    );
                    if e.may_pass()
                        && let Some(first) = file.first_time()
                    {
                        for wanted in &mut missing {
                            wanted.found(first);
                            wanted.is_unsure = true;
                        }
                    }
                }
            }
            // a clock that was wrong can have left earlier samples in a later file
            let later = files.iter().skip(number + 1);
            let earliest = later.filter_map(|file| file.first_time()).min();
            let earliest = earliest.unwrap_or(Seconds::MAX);
            let is_done = |wanted: &mut Wanted| wanted.first.is_some_and(|first| first <= earliest);
            missing
                .extract_if(.., is_done)
                .for_each(|wanted| self.cut(&wanted, files, gone));
        }
        missing
            .iter()
            .for_each(|wanted| self.cut(wanted, files, gone));
        self.unsure.sort_unstable();
    }

    fn cut(&mut self, wanted: &Wanted, files: &[Arc<DataFile>], gone: Seconds) {
        if let Some(metric) = MetricRef::find(&self.tier, &wanted.uuid) {
            let may_have_lost_end = {
                let times = &mut metric.state().times;
                times.cut(wanted.first);
                times.has_end_up_to(gone)
            };
            if may_have_lost_end {
                let clock = self.tier.shared.now_s();
                let entry = &metric.entry;
                self.tier.settle_times(entry, files, clock, wanted.first);
            }
        }
        if wanted.is_unsure {
            self.unsure.push(wanted.uuid);
        }
    }

    pub(crate) fn delete(&mut self, file: &DataFile) {
        if let Err((path, e)) = self.delete_pair(file.fileno) {
            error!("DBENGINE: cannot delete {}: {e}", path.display());
            self.undeleted.push(file.fileno);
        }
        self.tier.counters.files_deleted.fetch_add(1, Relaxed);
    }

    /// The datafile goes first: what an interrupted deletion leaves are journals, which mean nothing without it. When it
    /// stays, so do they, and the next start finds a whole pair.
    fn delete_pair(&self, fileno: u32) -> Result<(), (PathBuf, io::Error)> {
        for kind in [FileKind::Datafile, FileKind::Journal, FileKind::JournalV2] {
            let path = self.tier.dir.file(kind, fileno);
            match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err((path, e)),
                _ => {}
            }
        }
        Ok(())
    }

    /// Tries again to delete what could not be deleted.
    pub(crate) fn delete_again(&mut self) {
        let mut undeleted = std::mem::take(&mut self.undeleted);
        undeleted.retain(|&fileno| self.delete_pair(fileno).is_err());
        self.undeleted = undeleted;
    }

    /// Once a minute, and when a pair is left, as in C: see [`Datafile::sync`]. So a loss of power takes the last minute.
    fn sync(&mut self) {
        // the journal after the extents that it names
        if let Some(active) = &mut self.active
            && let Err(e) = active.data.sync().and_then(|()| active.journal.sync())
        {
            // a disk with a fault refuses the next write too, and then it is counted
            warn!(
                tier = self.tier.number,
                "DBENGINE: datafile {} may not be on the disk yet: {e}", active.file.fileno
            );
        }
    }
}

/// Lets another thread build the extent of these pages.
fn prepare(tier: &Arc<TierState>, batch: BatchId, pages: Vec<Dirty>) -> Receiver<Prepared> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let of_job = Arc::clone(tier);
    tier.shared.builders.submit(Priority::Normal, move || {
        // nobody waits for it when the writer has ended
        let _ = sender.send(Prepared::new(&of_job, batch, pages));
    });
    receiver
}

impl Prepared {
    fn starts(&self) -> impl Iterator<Item = (Uuid, Seconds)> {
        let uuids = self.dirty.iter().map(|dirty| dirty.metric.entry.uuid);
        uuids.zip(self.pages.iter().map(|page| page.start))
    }

    fn new(tier: &TierState, batch: BatchId, pages: Vec<Dirty>) -> Self {
        let is_apart = pages.first().is_some_and(|page| page.is_apart);
        let mut dirty = Vec::with_capacity(pages.len());
        let mut data = Vec::with_capacity(pages.len());
        for page in pages {
            let held = page.metric.state().closed(&page.page).cloned();
            if let Some(held) = held {
                data.push(held);
                dirty.push(page);
            } else {
                // it was deleted
                tier.release([page]);
            }
        }
        let built = contain(|| build(&dirty, &data, tier.shared.config.compression));
        Self {
            batch,
            is_apart,
            dirty,
            pages: data,
            panicked: built.is_err(),
            extent: built.flatten(),
        }
    }

    /// Takes pages that are on disk out of memory.
    fn release(self, tier: &TierState, key: impl Fn(Uuid, Seconds) -> Key) {
        let shared = &tier.shared;
        // those that come behind them would push them out at once
        let is_cached =
            shared.dirty_total() < shared.cache.capacity() && !tier.closing.load(Relaxed);
        for (dirty, page) in self.dirty.iter().zip(self.pages) {
            if is_cached {
                let key = key(dirty.metric.entry.uuid, page.start);
                shared.cache.insert(key, Value::Page(page));
            }
            let clock = || shared.now_s();
            dirty.metric.state().stored(&dirty.page, clock);
        }
        tier.release(self.dirty);
    }
}

fn build(
    dirty: &[Dirty],
    pages: &[PageData],
    compression: Compression,
) -> Result<Option<Extent>, String> {
    if pages.is_empty() {
        return Ok(None);
    }
    let micros = |time: Seconds| time.unsigned_abs() * 1_000_000;
    let stored: Vec<_> = dirty
        .iter()
        .zip(pages)
        .map(|(dirty, page)| StoredPage {
            uuid: dirty.metric.entry.uuid,
            start_time_ut: micros(page.start),
            end_time_ut: micros(page.end),
            update_every_s: page.update_every,
            page: &page.page,
        })
        .collect();
    Extent::build(&stored, compression)
        .map(Some)
        .map_err(|error| error.to_string())
}
