// SPDX-License-Identifier: GPL-3.0-or-later
//! The writer of a tier: the only one that changes its files.

use std::fs;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use nd_base::Seconds;
use tracing::{error, info, warn};

use super::cache::Value;
use super::file::{DataFile, FileParts};
use super::guard::contain;
use super::live::{MetricRef, PageData};
use super::now_s;
use super::queue::{Dirty, Work};
use super::tier::TierState;
use crate::Uuid;
use crate::format::extent::{Extent, StoredPage};
use crate::format::files::{DirLock, create_pair, write_journal_v2};
use crate::format::index::IndexPage;
use crate::format::journal_v1::Transaction;
use crate::format::{Datafile, FileKind, Journal};

/// The pair that takes new extents.
pub struct Active {
    pub file: Arc<DataFile>,
    pub data: Datafile,
    pub journal: Journal,
}

pub struct Writer {
    pub tier: Arc<TierState>,
    /// `None` after a failed write: the next extent goes to a new pair.
    pub active: Option<Active>,
    pub last_fileno: u32,
    pub next_transaction: u64,
    /// Metrics whose first sample could not be determined, because a file could not be read, sorted. It is tried again.
    pub unsure: Vec<Uuid>,
    /// Nobody else changes the files as long as this lives.
    pub _lock: DirLock,
}

/// The pages of an extent.
type Batch = [(MetricRef, PageData)];

enum Refused {
    /// The disk does not take the pages.
    Disk(io::Error),
    /// They cannot be stored anywhere.
    Pages(String),
}

/// Tells the others that no writer is left, whatever has ended it.
struct Leaving<'a>(&'a TierState);

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl Writer {
    pub fn run(mut self) {
        let tier = Arc::clone(&self.tier);
        let _leaving = Leaving(&tier);
        while let Some(work) = tier.next_work() {
            match work {
                Work::Check(number) => {
                    // a panic is logged
                    let _ = self.contained(|writer| {
                        writer.index_closed_files();
                        writer.rotate();
                        writer.settle_retention();
                    });
                    tier.checked(number);
                }
                Work::Pages(pages) => self.store(pages),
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

    fn store(&mut self, dirty: Vec<Dirty>) {
        let tier = Arc::clone(&self.tier);
        let mut batch = Vec::with_capacity(dirty.len());
        let mut wanted = Vec::with_capacity(dirty.len());
        let mut deleted = Vec::new();
        for dirty in dirty {
            let page = dirty.metric.state().closed(&dirty.page).cloned();
            if let Some(page) = page {
                batch.push((dirty.metric.clone(), page));
                wanted.push(dirty);
            } else {
                deleted.push(dirty);
            }
        }
        tier.release(deleted);
        if batch.is_empty() {
            tier.batch_done(false);
            return;
        }
        let refused = match self.contained(|writer| writer.write_batch(&batch)) {
            Ok(Ok(())) => {
                for dirty in &wanted {
                    dirty.metric.state().stored(&dirty.page);
                }
                tier.release(wanted);
                let _ = self.contained(|writer| writer.rotate());
                tier.batch_done(true);
                return;
            }
            Ok(Err(refused)) => refused,
            // the panic is logged
            Err(_) => return tier.batch_lost(wanted),
        };
        match refused {
            Refused::Disk(error) => tier.batch_refused(wanted, &error),
            Refused::Pages(error) => {
                error!(
                    tier = tier.number,
                    "DBENGINE: cannot build an extent: {error}"
                );
                tier.batch_lost(wanted);
            }
        }
    }

    fn write_batch(&mut self, batch: &Batch) -> Result<(), Refused> {
        let micros = |time: Seconds| time.unsigned_abs() * 1_000_000;
        let stored: Vec<_> = batch
            .iter()
            .map(|(metric, page)| StoredPage {
                uuid: metric.entry.uuid,
                start_time_ut: micros(page.start),
                end_time_ut: micros(page.end),
                update_every_s: page.update_every,
                page: &page.page,
            })
            .collect();
        let extent = Extent::build(&stored, self.tier.shared.config.compression)
            .map_err(|error| Refused::Pages(error.to_string()))?;
        loop {
            // what fails on the pair that is there can work on a new one
            let try_again = self.active.is_some();
            match self.append(&extent) {
                Ok((file, offset)) => {
                    self.publish(&file, offset, &extent, batch);
                    return Ok(());
                }
                Err(error) => {
                    self.tier.counters.write_errors.fetch_add(1, Relaxed);
                    if !try_again {
                        return Err(Refused::Disk(error));
                    }
                }
            }
        }
    }

    /// Writes the extent and its journal record, and returns where it is. After a failure the pair takes no more.
    fn append(&mut self, extent: &Extent) -> io::Result<(Arc<DataFile>, u64)> {
        let is_full = |active: &Active| {
            active.data.position() + extent.padded_len() > self.tier.target_file_bytes
        };
        if self.active.as_ref().is_none_or(is_full)
            && let Err(e) = self.new_pair()
            // better too large a file than no file
            && self.active.is_none()
        {
            return Err(e);
        }
        let transaction = self.next_transaction;
        let Some(active) = &mut self.active else {
            return Err(io::Error::other("there is no datafile"));
        };
        let written = active.data.append(extent).and_then(|offset| {
            active.journal.append(&Transaction {
                id: transaction,
                extent_offset: offset,
                extent_size: extent.bytes().len() as u32,
                descriptors: extent.descriptors().to_vec(),
            })?;
            Ok(offset)
        });
        active
            .file
            .data_bytes
            .store(active.data.position(), Relaxed);
        active
            .file
            .journal_bytes
            .store(active.journal.position(), Relaxed);
        self.next_transaction += 1;
        let file = Arc::clone(&active.file);
        match written {
            Ok(offset) => Ok((file, offset)),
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

    fn publish(&self, file: &DataFile, offset: u64, extent: &Extent, batch: &Batch) {
        let size = extent.bytes().len() as u32;
        let pages: Vec<_> = batch
            .iter()
            .map(|(metric, page)| IndexPage {
                uuid: metric.entry.uuid,
                start_time_s: page.start,
                end_time_s: page.end,
                update_every_s: page.update_every,
                extent_offset: offset,
                extent_size: size,
            })
            .collect();
        let samples = batch.iter().map(|(_, page)| u64::from(page.slots())).sum();
        file.add(&pages, samples);
        for (metric, page) in batch {
            let key = file.key(metric.entry.uuid, page.start);
            self.tier
                .shared
                .cache
                .insert(key, Value::Page(page.clone()));
        }
        let counters = &self.tier.counters;
        let before: usize = batch.iter().map(|(_, p)| p.page.disk_len()).sum();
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
        let files = self.tier.files();
        let Some((_, closed)) = files.split_last() else {
            return;
        };
        for file in closed {
            if file.is_sealed() || !file.may_index {
                continue;
            }
            let builder = file.index_builder(|uuid| self.tier.registry.retention(uuid).is_some());
            let Some(index) = builder.finish() else {
                continue;
            };
            // a start of the daemon compares the size in the index with that of the file
            let journal = self.tier.dir.file(FileKind::Journal, file.fileno);
            let written = fs::metadata(journal)
                .and_then(|journal| index.encode(journal.len()).map_err(io::Error::other))
                .and_then(|encoded| {
                    write_journal_v2(&self.tier.dir, file.fileno, &encoded.bytes).inspect_err(
                        |_| {
                            self.tier.counters.open_errors.fetch_add(1, Relaxed);
                        },
                    )?;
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
            self.update_retention(oldest, files.get(1..).unwrap_or_default());
            // Readers see the new retention first: a page that they do not find any more is then known to be deleted.
            oldest.retire();
            self.tier.change_files(|files| {
                files.remove(0);
            });
            self.delete(oldest);
            self.tier.progress();
            if let Some(notifier) = &self.tier.shared.notifier {
                notifier.rotated(self.tier.number);
            }
        }
    }

    fn exceeded(&self, files: &[Arc<DataFile>]) -> Option<&'static str> {
        if let Some(limit) = self.tier.config.max_retention {
            let now = now_s();
            // A file with samples of the future, from a clock that was ahead, is not newer than those after it.
            let last = files
                .iter()
                .map(|file| file.last_time())
                .find(|&last| last <= now);
            if last.is_some_and(|last| last != 0 && last <= now - limit) {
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
        self.look_for(metrics, remaining);
    }

    /// Looks again for the metrics that a file which could not be read may have.
    pub fn settle_retention(&mut self) {
        let unsure = std::mem::take(&mut self.unsure);
        if !unsure.is_empty() {
            self.look_for(unsure, &self.tier.files());
        }
    }

    /// Finds the first sample on disk of each metric. A damaged file has nothing to offer. One that cannot be read for now
    /// may have older samples, so the metrics are not forgotten, and are looked for again later.
    fn look_for(&mut self, mut missing: Vec<Uuid>, files: &[Arc<DataFile>]) {
        let update = |uuid: &Uuid, first| {
            if let Some(metric) = MetricRef::find(&self.tier, uuid) {
                metric.state().set_oldest_on_disk(first);
            }
        };
        let mut unread: Option<Seconds> = None;
        for file in files {
            if missing.is_empty() {
                break;
            }
            let metrics = match file.metrics() {
                Ok(metrics) => metrics,
                Err(e) => {
                    warn!(
                        tier = self.tier.number,
                        "DBENGINE: retention is updated without a file: {e}"
                    );
                    if e.may_pass() {
                        unread = unread.or(file.first_time());
                    }
                    continue;
                }
            };
            // both lists are sorted
            let mut metrics = metrics.into_iter().peekable();
            missing.retain(|uuid| {
                while metrics.next_if(|(other, _)| other < uuid).is_some() {}
                let Some((_, first)) = metrics.next_if(|(other, _)| other == uuid) else {
                    return true;
                };
                update(uuid, Some(unread.map_or(first, |unread| unread.min(first))));
                if unread.is_some() {
                    self.unsure.push(*uuid);
                }
                false
            });
        }
        for uuid in &missing {
            update(uuid, unread);
        }
        if unread.is_some() {
            self.unsure.append(&mut missing);
            self.unsure.sort_unstable();
        }
    }

    fn delete(&self, file: &DataFile) {
        // The datafile goes first: what an interrupted deletion leaves are journals, which mean nothing without it.
        for kind in [FileKind::Datafile, FileKind::Journal, FileKind::JournalV2] {
            let path = self.tier.dir.file(kind, file.fileno);
            if let Err(e) = fs::remove_file(&path)
                && e.kind() != io::ErrorKind::NotFound
            {
                error!("DBENGINE: cannot delete {}: {e}", path.display());
            }
        }
        self.tier.counters.files_deleted.fetch_add(1, Relaxed);
    }
}
