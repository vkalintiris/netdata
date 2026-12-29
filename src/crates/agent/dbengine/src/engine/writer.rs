// SPDX-License-Identifier: GPL-3.0-or-later
//! The writer of a tier: the only one that changes its files.

use std::fs;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use nd_base::Seconds;
use tracing::{error, info, warn};

use super::cache::Value;
use super::error::ReadError;
use super::file::{DataFile, FileParts};
use super::live::{MetricRef, PageData};
use super::now_s;
use super::sync::{lock, wait};
use super::tier::{Dirty, TierState};
use crate::Uuid;
use crate::format::extent::{Extent, StoredPage};
use crate::format::files::{create_pair, write_journal_v2};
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
}

/// A batch that is not split: its pages and where they came from.
struct Batch {
    pages: Vec<(MetricRef, PageData)>,
    samples: u64,
}

/// Tells the others that no writer is left, also after a panic, so that nobody waits for it.
struct Leaving<'a>(&'a TierState);

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        lock(&self.0.queue).stop = true;
        self.0.written.notify_all();
    }
}

impl Writer {
    pub fn run(mut self) {
        let tier = Arc::clone(&self.tier);
        let _leaving = Leaving(&tier);
        let batch_size = tier.shared.config.pages_per_extent;
        let mut queue = lock(&tier.queue);
        loop {
            let partial = queue.stop || queue.flushing > 0;
            let count = queue.pages.len();
            if count >= batch_size || (partial && count > 0) {
                let batch: Vec<_> = queue.pages.drain(..count.min(batch_size)).collect();
                queue.busy = true;
                drop(queue);
                self.store(batch);
                queue = lock(&tier.queue);
                queue.busy = false;
                tier.written.notify_all();
            } else if std::mem::take(&mut queue.check) {
                queue.busy = true;
                drop(queue);
                self.index_closed_files();
                self.rotate();
                queue = lock(&tier.queue);
                queue.busy = false;
                tier.written.notify_all();
            } else if queue.stop {
                return;
            } else {
                queue = wait(&tier.work, queue);
            }
        }
    }

    fn store(&mut self, dirty: Vec<Dirty>) {
        let mut batch = Batch {
            pages: Vec::with_capacity(dirty.len()),
            samples: 0,
        };
        let bytes: u64 = dirty.iter().map(|dirty| dirty.bytes).sum();
        for Dirty { metric, start, .. } in dirty {
            // the page is not there when the metric was deleted in the meantime
            let page = metric
                .state()
                .live()
                .and_then(|live| live.closed.iter().find(|page| page.start == start).cloned());
            if let Some(page) = page {
                batch.samples += u64::from(page.slots());
                batch.pages.push((metric, page));
            }
        }
        if !batch.pages.is_empty() && !self.write_batch(&batch) {
            let count = batch.pages.len() as u64;
            self.tier.counters.pages_lost.fetch_add(count, Relaxed);
        }
        for (metric, page) in &batch.pages {
            let mut state = metric.state();
            if state.live().is_some() {
                state.live_mut().closed.retain(|p| p.start != page.start);
                state.tidy();
            }
        }
        self.tier.shared.dirty_bytes.fetch_sub(bytes, Relaxed);
        self.rotate();
    }

    /// False when the pages are lost.
    fn write_batch(&mut self, batch: &Batch) -> bool {
        let micros = |time: Seconds| time.unsigned_abs() * 1_000_000;
        let stored: Vec<_> = batch
            .pages
            .iter()
            .map(|(metric, page)| StoredPage {
                uuid: metric.entry.uuid,
                start_time_ut: micros(page.start),
                end_time_ut: micros(page.end),
                update_every_s: page.update_every,
                page: &page.page,
            })
            .collect();
        let tier = Arc::clone(&self.tier);
        let extent = match Extent::build(&stored, tier.shared.config.compression) {
            Ok(extent) => extent,
            Err(e) => {
                error!(tier = tier.number, "DBENGINE: cannot build an extent: {e}");
                return false;
            }
        };
        for first_try in [true, false] {
            let error = match self.append(&extent) {
                Ok((file, offset)) => {
                    self.publish(&file, offset, &extent, batch);
                    return true;
                }
                Err(e) => e,
            };
            tier.counters.write_errors.fetch_add(1, Relaxed);
            let outcome = if first_try {
                "it is written again to a new datafile"
            } else {
                "its samples are lost"
            };
            error!(
                tier = tier.number,
                "DBENGINE: cannot write an extent of {} pages: {error}; {outcome}",
                batch.pages.len()
            );
        }
        false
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
            .pages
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
        file.add(&pages, batch.samples);
        for (metric, page) in &batch.pages {
            let key = file.key(metric.entry.uuid, page.start);
            self.tier
                .shared
                .cache
                .insert(key, Value::Page(page.clone()));
        }
        let counters = &self.tier.counters;
        let before: usize = batch.pages.iter().map(|(_, p)| p.page.disk_len()).sum();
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
        let (data, journal) = create_pair(&self.tier.dir, fileno)?;
        self.last_fileno = fileno;
        self.tier.counters.files_created.fetch_add(1, Relaxed);
        let file = Arc::new(DataFile::new(
            &self.tier.dir,
            self.tier.number,
            FileParts {
                fileno,
                data_bytes: data.position(),
                journal_bytes: journal.position(),
                rejected_index_bytes: 0,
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
            if file.is_sealed() || file.rejected_index_bytes != 0 {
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
                    write_journal_v2(&self.tier.dir, file.fileno, &encoded.bytes)?;
                    Ok(encoded)
                });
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
                Err(e) => warn!(
                    tier = self.tier.number,
                    "DBENGINE: cannot write the journal v2 of datafile {}: {e}", file.fileno
                ),
            }
        }
    }

    /// Deletes the oldest pairs while the tier is over its limits. At least two pairs stay.
    fn rotate(&self) {
        loop {
            let files = self.tier.files();
            let (Some(oldest), true) = (files.first(), files.len() > 2) else {
                return;
            };
            let Some(reason) = self.exceeded(oldest) else {
                return;
            };
            info!(
                tier = self.tier.number,
                "DBENGINE: deleting datafile {}: {reason}", oldest.fileno
            );
            if let Err(e) = self.update_retention(oldest, files.get(1..).unwrap_or_default()) {
                warn!(
                    tier = self.tier.number,
                    "DBENGINE: retention is not updated: {e}"
                );
            }
            // Readers see the new retention first: a page that they do not find any more is then known to be deleted.
            oldest.retire();
            self.tier.change_files(|files| {
                files.remove(0);
            });
            self.delete(oldest);
            if let Some(on_rotation) = &self.tier.shared.config.on_rotation {
                on_rotation(self.tier.number);
            }
        }
    }

    fn exceeded(&self, oldest: &DataFile) -> Option<&'static str> {
        if let Some(limit) = self.tier.config.max_retention {
            let last = oldest.last_time();
            if last != 0 && last <= now_s() - limit {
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
    fn update_retention(
        &self,
        going: &DataFile,
        remaining: &[Arc<DataFile>],
    ) -> Result<(), ReadError> {
        let mut missing: Vec<Uuid> = going.metrics()?.into_iter().map(|(uuid, _)| uuid).collect();
        let update = |uuid: &Uuid, first| {
            if let Some(metric) = MetricRef::find(&self.tier, uuid) {
                metric.state().set_oldest_on_disk(first);
            }
        };
        for file in remaining {
            if missing.is_empty() {
                break;
            }
            // both lists are sorted; a file that cannot be read says nothing about the metrics
            let mut metrics = file.metrics()?.into_iter().peekable();
            missing.retain(|uuid| {
                while metrics.next_if(|(other, _)| other < uuid).is_some() {}
                match metrics.next_if(|(other, _)| other == uuid) {
                    Some((_, first)) => {
                        update(uuid, Some(first));
                        false
                    }
                    None => true,
                }
            });
        }
        for uuid in &missing {
            update(uuid, None);
        }
        Ok(())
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
