use super::Log;
use crate::Result;
use journal_core::error::JournalError;
use journal_core::file::mmap::MemoryMap;
use journal_core::file::{JournalFile, Mmap};
use journal_registry::repository::Status;
use std::cmp::Reverse;
use std::num::NonZeroU64;
use uuid::Uuid;

pub(super) fn boot_id_payload(boot_id: Uuid) -> [u8; 41] {
    let mut payload = *b"_BOOT_ID=00000000000000000000000000000000";
    boot_id
        .simple()
        .encode_lower(&mut payload[b"_BOOT_ID=".len()..]);
    payload
}

impl Log {
    pub(super) fn clamp_boot_monotonic(&self, boot_id: Uuid, monotonic: u64) -> Result<u64> {
        match self.boot_monotonic_floor(boot_id)? {
            // Out-of-range values, which earlier releases could write, are no
            // floor: they would push every new entry out of range.
            Some(floor) if journal_core::file::valid_monotonic(floor) && monotonic <= floor => {
                Ok(floor.checked_add(1).ok_or(JournalError::InvalidField)?)
            }
            _ => Ok(monotonic),
        }
    }

    fn boot_monotonic_floor(&self, boot_id: Uuid) -> Result<Option<u64>> {
        match self.last_boot_clock {
            Some((tail_boot, floor)) if tail_boot == boot_id => return Ok(Some(floor)),
            None => return Ok(None),
            _ => {}
        }

        // The active segment is newest. Look up only the requested boot's
        // posting so ordinary appends need neither a scan nor a boot cache.
        if let Some(active) = &self.active_file {
            if let Some(floor) = indexed_boot_monotonic(&active.journal_file, boot_id)? {
                return Ok(Some(floor));
            }
        }
        let mut archives: Vec<_> = self
            .chain
            .file_sizes
            .keys()
            .filter_map(|file| match file.status() {
                Status::Archived {
                    seqnum_id,
                    head_seqnum,
                    head_realtime,
                } if *seqnum_id == self.seqnum_id && Some(file.as_path()) != self.active_path() => {
                    Some((Reverse((*head_seqnum, *head_realtime)), file))
                }
                _ => None,
            })
            .collect();
        archives.sort_unstable_by_key(|(key, _)| *key);
        for (_, file) in archives {
            // Startup tail discovery already tolerates unreadable archives.
            let Ok(file) = JournalFile::<Mmap>::open(file, 4096) else {
                continue;
            };
            let header = file.journal_header_ref();
            if header.seqnum_id == *self.seqnum_id.as_bytes()
                && header.machine_id == *self.chain.machine_id.as_bytes()
            {
                if let Some(floor) = indexed_boot_monotonic(&file, boot_id)? {
                    return Ok(Some(floor));
                }
            }
        }
        Ok(None)
    }
}

fn indexed_boot_monotonic<M: MemoryMap>(
    file: &JournalFile<M>,
    boot_id: Uuid,
) -> Result<Option<u64>> {
    let header = file.journal_header_ref();
    if header.n_entries == 0 {
        return Ok(None);
    }
    if header.tail_entry_boot_id == *boot_id.as_bytes() {
        return Ok(Some(header.tail_entry_monotonic));
    }

    let payload = boot_id_payload(boot_id);
    let Some(data) = file.find_data_offset(file.hash(&payload), &payload)? else {
        return Ok(None);
    };
    let Some(posting) = file.reader_data_cursor(data)? else {
        return Ok(None);
    };
    let mut cursor = posting.tail(file)?;
    let mut upper = NonZeroU64::MAX;
    while let Some(offset) = cursor.previous_until(file, upper)? {
        let entry = file.entry_ref(offset)?;
        if entry.header.boot_id == *boot_id.as_bytes() {
            return Ok(Some(entry.header.monotonic));
        }
        // Older files may have indexed metadata that disagrees with ENTRY.
        let Some(previous) = NonZeroU64::new(offset.get() - 1) else {
            break;
        };
        upper = previous;
    }
    Ok(None)
}
