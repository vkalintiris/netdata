//! What a writer does when the disk is full.

use super::reserve::REFUSE_RESERVATION;
use super::*;
use crate::error::{JournalError, Result};
use crate::file::mmap::{Mmap, MmapMut};
use crate::repository;
use std::cell::Cell;
use std::io::ErrorKind;
use std::path::Path;
use std::rc::Rc;
use tempfile::TempDir;

const WINDOW: u64 = 8 * 1024 * 1024;

/// Refuses reservations while `refuse` returns true.
struct Reservations;

impl Reservations {
    fn refuse_when(refuse: impl FnMut() -> bool + 'static) -> Self {
        REFUSE_RESERVATION.with(|hook| *hook.borrow_mut() = Some(Box::new(refuse)));
        Self
    }
}

impl Drop for Reservations {
    fn drop(&mut self) {
        REFUSE_RESERVATION.with(|hook| *hook.borrow_mut() = None);
    }
}

fn uuid(seed: u8) -> uuid::Uuid {
    uuid::Uuid::from_bytes([seed; 16])
}

fn options() -> JournalFileOptions {
    JournalFileOptions::new(uuid(1), uuid(2), uuid(3))
}

fn repository_file(dir: &TempDir) -> repository::File {
    repository::File::from_path(&dir.path().join("system.journal")).unwrap()
}

fn assert_disk_full<T>(result: Result<T>) {
    match result {
        Err(JournalError::Io(error)) if error.kind() == ErrorKind::StorageFull => {}
        Err(error) => panic!("error = {error:?}, want a full disk"),
        Ok(_) => panic!("succeeded on a full disk"),
    }
}

fn assert_entries(path: &Path, want: usize) {
    let journal = JournalFile::<Mmap>::open_path(path, WINDOW).unwrap();
    let mut offsets = Vec::new();
    journal.entry_offsets(&mut offsets).unwrap();
    assert_eq!(offsets.len(), want);
    for entry in offsets {
        let mut fields = Vec::new();
        journal
            .entry_data_object_offsets(entry, &mut fields)
            .unwrap();
        assert!(!fields.is_empty());
        for field in fields {
            journal
                .visit_data_payload_at(field, &mut Vec::new(), |payload| {
                    assert!(payload.contains(&b'='));
                    Ok(())
                })
                .unwrap();
        }
    }
}

fn formats() -> Vec<(&'static str, JournalFileOptions)> {
    vec![
        ("regular", options()),
        ("compact", options().with_compact(true)),
        ("zstd", options().with_compression(Compression::Zstd)),
        (
            "sealed",
            options().with_seal(crate::seal::SealOptions::new([7; 12], 1_000_000, 1_000_000)),
        ),
    ]
}

/// Every growth fails once before it succeeds, whatever part of the entry
/// needs the space.
#[test]
fn append_survives_a_full_disk_at_every_growth() {
    const ENTRIES: u64 = 40_000;
    for (name, options) in formats() {
        let dir = TempDir::new().unwrap();
        let file = repository_file(&dir);
        let compression = options.compression;
        let mut journal = JournalFile::<MmapMut>::create(&file, options).unwrap();
        let mut writer =
            JournalWriter::new_with_compression(&mut journal, 1, uuid(4), compression, 512)
                .unwrap();
        let reservations = Rc::new(Cell::new(0));
        let counter = reservations.clone();
        let _full = Reservations::refuse_when(move || {
            counter.set(counter.get() + 1);
            counter.get() % 2 == 1
        });

        let mut refusals = 0;
        let mut random = 1u64;
        for i in 0..ENTRIES {
            random = random
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let unique = format!("UNIQUE={random:016x}{i:0480}");
            let fields = [b"SHARED=value".as_slice(), unique.as_bytes()];
            let arena = journal.journal_header_ref().arena_size;
            let append_offset = writer.append_offset;
            let Err(error) = writer.add_entry(&mut journal, &fields, 1_000_000 + i, i + 1) else {
                continue;
            };
            refusals += 1;
            assert_disk_full::<()>(Err(error));
            let header = journal.journal_header_ref();
            assert!(!writer.is_poisoned());
            assert_eq!(header.arena_size, arena, "{name}: entry {i}");
            assert_eq!(writer.append_offset, append_offset, "{name}: entry {i}");
            assert_eq!(
                std::fs::metadata(file.path()).unwrap().len(),
                header.header_size + arena,
                "{name}: entry {i}"
            );
            writer
                .add_entry(&mut journal, &fields, 1_000_000 + i, i + 1)
                .unwrap_or_else(|error| panic!("{name}: entry {i} after the refusal: {error:?}"));
        }
        assert!(
            refusals > 0 && reservations.get() > 2,
            "{name}: {refusals} refusals in {} reservations",
            reservations.get()
        );
        journal.sync().unwrap();
        drop(journal);
        assert_entries(file.as_path(), ENTRIES as usize);
    }
}

/// Entries go on as long as they fit, with small arrays where the doubled ones
/// have no space.
#[test]
fn append_uses_the_remaining_space_on_a_full_disk() {
    for compact in [false, true] {
        let dir = TempDir::new().unwrap();
        let file = repository_file(&dir);
        let mut journal =
            JournalFile::<MmapMut>::create(&file, options().with_compact(compact)).unwrap();
        let mut writer = JournalWriter::new(&mut journal, 1, uuid(4)).unwrap();
        let full = Rc::new(Cell::new(true));
        let refuse = full.clone();
        let _full = Reservations::refuse_when(move || refuse.get());
        let mut append = |journal: &mut JournalFile<MmapMut>, i: u64| {
            writer
                .add_entry(
                    journal,
                    &[b"SHARED=value", b"SECOND=value"],
                    1_000_000 + i,
                    i + 1,
                )
                .map(|()| writer.append_offset.get())
        };

        let mut stored = 0;
        let mut end = 0;
        let refused = loop {
            match append(&mut journal, stored) {
                Ok(offset) => end = offset,
                Err(error) => break error,
            }
            stored += 1;
            assert!(stored < 500_000, "the file grows on a full disk");
        };
        assert_disk_full::<()>(Err(refused));
        let header = journal.journal_header_ref();
        let left = header.header_size + header.arena_size - end;
        assert!(left <= 1024, "compact={compact}: {left} bytes left unused");

        full.set(false);
        for _ in 0..1000 {
            append(&mut journal, stored).unwrap();
            stored += 1;
        }
        journal.sync().unwrap();
        drop(journal);
        assert_entries(file.as_path(), stored as usize);
    }
}

#[test]
fn create_on_a_full_disk_leaves_no_file() {
    let dir = TempDir::new().unwrap();
    let file = repository_file(&dir);
    let _full = Reservations::refuse_when(|| true);
    assert_disk_full(JournalFile::<MmapMut>::create(&file, options()));
    assert!(!file.as_path().exists());
}

#[test]
fn open_on_a_full_disk_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let file = repository_file(&dir);
    let mut journal = JournalFile::<MmapMut>::create(&file, options()).unwrap();
    let mut writer = JournalWriter::new(&mut journal, 1, uuid(4)).unwrap();
    writer
        .add_entry(&mut journal, &[b"MESSAGE=one"], 1_000_000, 1)
        .unwrap();
    journal.sync().unwrap();
    drop(journal);
    let before = std::fs::read(file.as_path()).unwrap();

    let full = Reservations::refuse_when(|| true);
    assert_disk_full(JournalFile::<MmapMut>::open_for_append(&file, WINDOW));
    // Archiving needs no new space.
    drop(JournalFile::<MmapMut>::open_for_archive(&file, WINDOW).unwrap());
    drop(full);
    assert_eq!(std::fs::read(file.as_path()).unwrap(), before);
    JournalFile::<MmapMut>::open_for_append(&file, WINDOW).unwrap();
}

/// A crash or a copy can leave a file with holes; the writer fills them before
/// it writes there.
#[cfg(unix)]
#[test]
fn writable_files_have_storage() {
    use std::os::unix::fs::{FileExt, MetadataExt};

    let dir = TempDir::new().unwrap();
    let file = repository_file(&dir);
    let assert_allocated = |stage: &str| {
        let metadata = std::fs::metadata(file.as_path()).unwrap();
        assert!(
            metadata.blocks() * 512 >= metadata.len(),
            "{stage}: {} of {} bytes have storage",
            metadata.blocks() * 512,
            metadata.len()
        );
    };
    let mut journal = JournalFile::<MmapMut>::create(&file, options()).unwrap();
    let mut writer = JournalWriter::new(&mut journal, 1, uuid(4)).unwrap();
    assert_allocated("created");
    let mut payload = b"MESSAGE=".to_vec();
    payload.resize(9 * 1024 * 1024, b'x');
    writer
        .add_entry(&mut journal, &[&payload], 1_000_000, 1)
        .unwrap();
    assert_allocated("grown");
    journal.sync().unwrap();
    drop(journal);

    let content = std::fs::read(file.as_path()).unwrap();
    std::fs::remove_file(file.as_path()).unwrap();
    let sparse = std::fs::File::create(file.as_path()).unwrap();
    sparse.set_len(content.len() as u64).unwrap();
    for (index, block) in content.chunks(4096).enumerate() {
        if block.iter().any(|byte| *byte != 0) {
            sparse.write_all_at(block, index as u64 * 4096).unwrap();
        }
    }
    drop(sparse);
    drop(JournalFile::<MmapMut>::open_for_append(&file, WINDOW).unwrap());
    assert_allocated("opened");
    assert_eq!(std::fs::read(file.as_path()).unwrap(), content);
}

#[test]
fn only_accepted_fields_need_space() {
    let dir = TempDir::new().unwrap();
    let file = repository_file(&dir);
    let mut journal = JournalFile::<MmapMut>::create(&file, options()).unwrap();
    let mut writer = JournalWriter::new(&mut journal, 1, uuid(4)).unwrap();
    let mut large = b"bad=".to_vec();
    large.resize(10 << 20, b'x');
    let app = EntryWriteOptions::default().field_name_policy(FieldNamePolicy::JournalApp);
    let strict = EntryWriteOptions::default().field_name_policy(FieldNamePolicy::Journald);
    let good = EntryField::raw(b"MESSAGE=ok");
    let _full = Reservations::refuse_when(|| panic!("reserved space for a rejected field"));
    for (i, invalid) in [EntryField::raw(&large), EntryField::structured(b"", &large)]
        .into_iter()
        .enumerate()
    {
        let realtime = 1_000_000 + i as u64;
        for (fields, policy) in [
            (&[invalid][..], app),
            (&[good, invalid][..], strict),
            (&[good, EntryField::raw(b"=bad")][..], app),
        ] {
            assert!(matches!(
                writer.add_entry_fields_with_options(
                    &mut journal,
                    fields.iter().copied(),
                    realtime,
                    realtime,
                    policy
                ),
                Err(JournalError::InvalidField)
            ));
            assert!(!writer.is_poisoned());
        }
        writer
            .add_entry_fields_with_options(&mut journal, [good, invalid], realtime, realtime, app)
            .unwrap();
    }
    drop(journal);
    assert_entries(file.as_path(), 2);
}
