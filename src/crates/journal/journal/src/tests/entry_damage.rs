use super::*;

const OBJECT_HEADER_TO_PAYLOAD: usize = 64;

fn write_entry(path: &Path, payloads: &[&[u8]]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let repo_file = RepoFile::from_path(path).expect("journal path");
    let mut file = JournalFile::<MmapMut>::create(
        &repo_file,
        JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3)),
    )
    .expect("create journal");
    let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).expect("writer");
    writer
        .add_entry(&mut file, payloads, 1_700_000_000_000_000, 1)
        .expect("write entry");
    file.sync().expect("sync");
}

fn damage(path: &Path, patch: fn(&mut [u8], usize)) {
    let mut bytes = std::fs::read(path).unwrap();
    let needle = b"BROKEN=1";
    let at = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("payload in file");
    patch(&mut bytes, at);
    std::fs::write(path, bytes).unwrap();
}

fn journal_path(dir: &Path) -> PathBuf {
    dir.join(format!("{}/system.journal", test_uuid(1).simple()))
}

#[test]
fn damaged_data_object_costs_the_field_not_the_entry() {
    type Patch = fn(&mut [u8], usize);
    let cases: [(&str, Patch, bool); 3] = [
        ("no-separator", |b, at| b[at + 6] = b'_', true),
        (
            "wrong-type",
            |b, at| b[at - OBJECT_HEADER_TO_PAYLOAD] = 3,
            false,
        ),
        (
            "oversized",
            |b, at| {
                let size = at - OBJECT_HEADER_TO_PAYLOAD + 8;
                b[size..size + 8].copy_from_slice(&(1u64 << 40).to_le_bytes());
            },
            false,
        ),
    ];
    for (name, patch, payload_kept) in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = journal_path(dir.path());
        write_entry(&path, &[b"MESSAGE=kept", b"BROKEN=1"]);
        damage(&path, patch);

        let mut reader = DirectoryReader::open_files([&path]).unwrap();
        assert!(reader.next().unwrap(), "{name}");
        let entry = reader
            .get_entry()
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(entry.fields["MESSAGE"], b"kept", "{name}");
        assert!(!entry.fields.contains_key("BROKEN"), "{name}");
        assert_eq!(
            entry.payloads.len(),
            1 + usize::from(payload_kept),
            "{name}"
        );

        let want = 1 + usize::from(payload_kept);
        let check = |api: &str, got: &[Vec<u8>]| {
            assert_eq!(got.len(), want, "{name} {api}");
            assert!(
                got.iter().any(|p| p == b"MESSAGE=kept"),
                "{name} {api}: MESSAGE missing"
            );
            assert!(
                !got.iter().any(|p| p.starts_with(b"BROKEN=")),
                "{name} {api}: damaged field returned"
            );
        };
        check("get_entry", &entry.payloads);

        let mut collected = Vec::new();
        reader.collect_entry_payloads(&mut collected).unwrap();
        check("collect_entry_payloads", &collected);
        reader.entry_data_restart().unwrap();
        let mut enumerated = Vec::new();
        while let Some(payload) = reader.enumerate_entry_payload().unwrap() {
            enumerated.push(payload.to_vec());
        }
        check("enumerate_entry_payload", &enumerated);
    }
}

#[test]
fn repeated_field_keeps_the_first_value() {
    let dir = tempfile::tempdir().unwrap();
    let path = journal_path(dir.path());
    write_entry(&path, &[b"KEY=a", b"KEY=b"]);
    let mut reader = DirectoryReader::open_files([&path]).unwrap();
    assert!(reader.next().unwrap());
    let entry = reader.get_entry().unwrap();
    let first = entry.field_values["KEY"][0].clone();
    assert_eq!(entry.fields["KEY"], first);
    assert_eq!(entry.field_values["KEY"].len(), 2);
}

#[test]
fn open_files_opens_a_repeated_path_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = journal_path(dir.path());
    write_entry(&path, &[b"MESSAGE=once"]);
    let mut reader = DirectoryReader::open_files([&path, &path]).unwrap();
    assert!(reader.next().unwrap());
    assert!(!reader.next().unwrap(), "the same file was read twice");
}

#[test]
fn missing_main_entry_array_hides_every_entry() {
    for filtered in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = journal_path(dir.path());
        write_entry(&path, &[b"MESSAGE=hidden"]);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[176..184].fill(0);
        std::fs::write(&path, bytes).unwrap();

        let mut reader = DirectoryReader::open_files([&path]).unwrap();
        if filtered {
            reader.add_match(b"MESSAGE=hidden");
        }
        assert!(!reader.next().unwrap(), "filtered={filtered}");
    }
}

#[test]
fn damaged_compressed_data_costs_the_field() {
    use journal_core::file::Compression;

    for compression in [Compression::Zstd, Compression::Xz, Compression::Lz4] {
        let dir = tempfile::tempdir().unwrap();
        let path = journal_path(dir.path());
        let broken = [b"BROKEN=".as_slice(), &[b'z'; 512]].concat();
        write_damaged_compressed_entry(&path, compression, &[b"MESSAGE=kept", &broken]);

        let mut reader = DirectoryReader::open_files([&path]).unwrap();
        assert!(reader.next().unwrap(), "{compression:?}");
        let entry = reader
            .get_entry()
            .unwrap_or_else(|e| panic!("{compression:?}: {e:?}"));
        assert_eq!(entry.fields["MESSAGE"], b"kept", "{compression:?}");
        assert_eq!(entry.payloads.len(), 1, "{compression:?}");
        let mut collected = Vec::new();
        reader.collect_entry_payloads(&mut collected).unwrap();
        assert_eq!(collected.len(), 1, "{compression:?}");
        assert!(
            crate::verify_file(&path).is_err(),
            "{compression:?}: verification accepted damaged DATA"
        );
    }
}

#[test]
fn explorer_skips_damaged_compressed_data() {
    use journal_core::file::Compression;

    let dir = tempfile::tempdir().unwrap();
    let path = journal_path(dir.path());
    let large = [b"MESSAGE=".as_slice(), &[b'z'; 512]].concat();
    write_damaged_compressed_entry(&path, Compression::Zstd, &[b"PRIORITY=3", &large]);

    let mut reader = FileReader::open(&path).expect("open reader");
    let query = ExplorerQuery {
        facets: vec![b"PRIORITY".to_vec(), b"MESSAGE".to_vec()],
        use_source_realtime: false,
        limit: 10,
        ..ExplorerQuery::default()
    };
    let result = reader.explore(&query).expect("explore");
    let priority = result
        .facets
        .get(b"PRIORITY".as_slice())
        .expect("priority facet");
    assert_eq!(priority.get(b"3".as_slice()), Some(&1));
    let message = result
        .facets
        .get(b"MESSAGE".as_slice())
        .expect("message facet");
    assert_eq!(message.len(), 1, "MESSAGE facet must hold only unset");
    assert_eq!(message.get(b"-".as_slice()), Some(&1));
    assert_eq!(result.rows.len(), 1);
    assert!(
        !result.rows[0]
            .payloads
            .iter()
            .any(|payload| payload.starts_with(b"MESSAGE=")),
        "row kept the damaged MESSAGE payload"
    );
}

/// Writes one entry whose large field is compressed, then damages that DATA.
fn write_damaged_compressed_entry(
    path: &Path,
    compression: journal_core::file::Compression,
    payloads: &[&[u8]],
) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let repo_file = RepoFile::from_path(path).expect("journal path");
    let mut file = JournalFile::<MmapMut>::create(
        &repo_file,
        JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3))
            .with_compression(compression)
            .with_compress_threshold(16),
    )
    .expect("create journal");
    let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).expect("writer");
    writer
        .add_entry(&mut file, payloads, 1_700_000_000_000_000, 1)
        .expect("write entry");
    file.sync().expect("sync");
    drop(file);
    let lz4 = matches!(compression, journal_core::file::Compression::Lz4);
    corrupt_compressed_data(path, lz4);
}

/// Breaks the only compressed DATA object: lz4 by its stored size, the others
/// by their trailing checksum or footer.
fn corrupt_compressed_data(path: &Path, lz4: bool) {
    let mut bytes = std::fs::read(path).unwrap();
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let mut offset = u64_at(&bytes, 88) as usize;
    let tail = u64_at(&bytes, 136) as usize;
    while offset != 0 && offset <= tail {
        let size = u64_at(&bytes, offset + 8) as usize;
        if bytes[offset] == 1 && bytes[offset + 1] & 7 != 0 {
            let (start, end) = (offset + OBJECT_HEADER_TO_PAYLOAD, offset + size);
            if lz4 {
                let stored = u64_at(&bytes, start) + 1;
                bytes[start..start + 8].copy_from_slice(&stored.to_le_bytes());
            } else {
                bytes[end - 8..end].fill(0);
            }
            std::fs::write(path, bytes).unwrap();
            return;
        }
        offset += (size + 7) & !7;
    }
    panic!("no compressed DATA object");
}

/// An ENTRY_ARRAY link that starts inside the current array makes two arrays
/// share storage; the walk rejects it instead of collecting the shared bytes
/// as entry offsets (systemd requires every link to move forward).
#[test]
fn entry_array_link_inside_current_array_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = journal_path(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    {
        let repo_file = RepoFile::from_path(&path).expect("journal path");
        let mut file = JournalFile::<MmapMut>::create(
            &repo_file,
            JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3)),
        )
        .expect("create journal");
        let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).expect("writer");
        for i in 0..6u64 {
            let message = format!("MESSAGE={i}");
            writer
                .add_entry(
                    &mut file,
                    &[message.as_bytes()],
                    1_700_000_000_000_000 + i,
                    i + 1,
                )
                .expect("write entry");
        }
        file.sync().expect("sync");
    }
    let mut bytes = std::fs::read(&path).unwrap();
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let head = usize::try_from(u64_at(&bytes, 176)).unwrap(); // entry_array_offset
    let capacity = (u64_at(&bytes, head + 8) - 24) / 8;
    assert!(capacity >= 4, "head array capacity {capacity}");
    // A fake one-item ENTRY_ARRAY over the head array's last two items.
    let fake = head + 24 + 8 * (usize::try_from(capacity).unwrap() - 2);
    bytes[head + 16..head + 24].copy_from_slice(&u64::try_from(fake).unwrap().to_le_bytes());
    bytes[fake..fake + 8].copy_from_slice(&[6, 0, 0, 0, 0, 0, 0, 0]);
    bytes[fake + 8..fake + 16].copy_from_slice(&32u64.to_le_bytes());
    // The header count ends the walk inside the fake array.
    bytes[152..160].copy_from_slice(&(capacity + 1).to_le_bytes()); // n_entries
    bytes[16] = 1; // state = ONLINE
    std::fs::write(&path, bytes).unwrap();

    let repo_file = RepoFile::from_path(&path).expect("journal path");
    let file = JournalFile::<Mmap>::open(&repo_file, 4096).expect("open");
    let mut offsets = Vec::new();
    let result = file.entry_offsets(&mut offsets);
    assert!(
        matches!(result, Err(JournalError::InvalidOffsetArrayOffset)),
        "{result:?} after collecting {} offsets: {offsets:?}",
        offsets.len()
    );
}

/// A backward ENTRY_ARRAY link is rejected, also if its target is a valid array that extends
/// over the current one.
#[test]
fn backward_entry_array_link_over_current_array_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = journal_path(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let marker = format!("MESSAGE={}", "m".repeat(64));
    {
        let repo_file = RepoFile::from_path(&path).expect("journal path");
        let mut file = JournalFile::<MmapMut>::create(
            &repo_file,
            JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3)),
        )
        .expect("create journal");
        let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).expect("writer");
        for i in 0..6u64 {
            let message = if i == 0 {
                marker.clone()
            } else {
                format!("MESSAGE={i}")
            };
            writer
                .add_entry(
                    &mut file,
                    &[message.as_bytes()],
                    1_700_000_000_000_000 + i,
                    i + 1,
                )
                .expect("write entry");
        }
        file.sync().expect("sync");
    }
    let mut bytes = std::fs::read(&path).unwrap();
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let mut last = usize::try_from(u64_at(&bytes, 176)).unwrap(); // entry_array_offset
    let mut before_last = 0;
    while u64_at(&bytes, last + 16) != 0 {
        before_last += (u64_at(&bytes, last + 8) - 24) / 8;
        last = usize::try_from(u64_at(&bytes, last + 16)).unwrap();
    }
    // Shrink the last array to its used slots, so the walk leaves it through
    // its link instead of reading an empty slot.
    let used = u64_at(&bytes, 152) - before_last;
    bytes[last + 8..last + 16].copy_from_slice(&(24 + 8 * used).to_le_bytes());
    // A fake ENTRY_ARRAY inside the marker DATA payload, sized to reach past
    // the last real array.
    let payload = bytes
        .windows(marker.len())
        .position(|window| window == marker.as_bytes())
        .unwrap();
    let fake = (payload + 7) & !7;
    assert!(fake + 24 <= payload + marker.len() && fake < last);
    let size = u64::try_from(last - fake + 32).unwrap();
    bytes[fake..fake + 8].copy_from_slice(&[6, 0, 0, 0, 0, 0, 0, 0]);
    bytes[fake + 8..fake + 16].copy_from_slice(&size.to_le_bytes());
    bytes[fake + 16..fake + 24].fill(0);
    bytes[last + 16..last + 24].copy_from_slice(&u64::try_from(fake).unwrap().to_le_bytes());
    // One more entry than the real arrays hold, so the walk follows the link.
    let n_entries = u64_at(&bytes, 152);
    bytes[152..160].copy_from_slice(&(n_entries + 1).to_le_bytes());
    bytes[16] = 1; // state = ONLINE
    std::fs::write(&path, bytes).unwrap();

    let repo_file = RepoFile::from_path(&path).expect("journal path");
    let file = JournalFile::<Mmap>::open(&repo_file, 4096).expect("open");
    let mut offsets = Vec::new();
    let result = file.entry_offsets(&mut offsets);
    assert!(
        matches!(result, Err(JournalError::InvalidOffsetArrayOffset)),
        "{result:?} after collecting {} offsets",
        offsets.len()
    );
}

#[test]
fn a_time_search_reads_the_entries_before_a_missing_item() {
    use journal_core::file::{JournalCursor, JournalReader};

    let dir = tempfile::tempdir().unwrap();
    let path = journal_path(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let (start, count) = (1_700_000_000_000_000_u64, 1500_u64);
    let repo_file = RepoFile::from_path(&path).unwrap();
    let options = JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3));
    let mut file = JournalFile::<MmapMut>::create(&repo_file, options).unwrap();
    let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).unwrap();
    for index in 0..count {
        writer
            .add_entry(&mut file, &[b"KEY=a"], start + index, index + 1)
            .unwrap();
    }
    file.sync().unwrap();
    drop(file);

    let healthy = std::fs::read(&path).unwrap();
    let number = |at: usize| u64::from_le_bytes(healthy[at..at + 8].try_into().unwrap());
    let (mut array, mut left) = (number(176) as usize, count as usize);
    let mut items = Vec::new();
    while left > 0 {
        let used = ((number(array + 8) as usize - 24) / 8).min(left);
        items.extend((0..used).map(|item| array + 24 + item * 8));
        left -= used;
        array = number(array + 16) as usize;
    }

    for missing in [1499..1500_usize, 1400..1500] {
        let mut damaged = healthy.clone();
        for item in &items[missing.clone()] {
            damaged[*item..item + 8].fill(0);
        }
        std::fs::write(&path, damaged).unwrap();
        for filter in [false, true] {
            for after in [100, 1200, 1390] {
                let file = JournalFile::<Mmap>::open_path(&path, 1 << 20).unwrap();
                let mut cursor = JournalCursor::new();
                if filter {
                    let mut reader = JournalReader::default();
                    reader.add_match(b"KEY=a");
                    cursor.set_filter(reader.build_filter(&file).unwrap().unwrap());
                }
                cursor.set_location(Location::Realtime(start + after));
                let mut read = 0;
                while cursor.step(&file, Direction::Forward).unwrap_or(false) {
                    read += 1;
                }
                // The list of the value is complete.
                let end = if filter { count } else { missing.start as u64 };
                assert_eq!(read, end - after, "{missing:?} {filter} {after}");
            }
        }
        // The wanted entry can be a missing one.
        let file = JournalFile::<Mmap>::open_path(&path, 1 << 20).unwrap();
        let mut cursor = JournalCursor::new();
        cursor.set_location(Location::Realtime(start + count - 1));
        assert!(cursor.step(&file, Direction::Forward).is_err());
    }

    // A damaged first entry of the value is far from the wanted ones.
    let first = u64::from_le_bytes(healthy[items[0]..items[0] + 8].try_into().unwrap()) as usize;
    let mut damaged = healthy.clone();
    damaged[first..first + 64].fill(0);
    std::fs::write(&path, damaged).unwrap();
    for direction in [Direction::Forward, Direction::Backward] {
        let file = JournalFile::<Mmap>::open_path(&path, 1 << 20).unwrap();
        let mut reader = JournalReader::default();
        reader.add_match(b"KEY=a");
        let mut cursor = JournalCursor::new();
        cursor.set_filter(reader.build_filter(&file).unwrap().unwrap());
        cursor.set_location(Location::Realtime(start + 1200));
        assert!(cursor.step(&file, direction).unwrap(), "{direction:?}");
        let entry = file.entry_ref(cursor.position().unwrap()).unwrap();
        assert_eq!(entry.header.realtime, start + 1200, "{direction:?}");
    }
}
