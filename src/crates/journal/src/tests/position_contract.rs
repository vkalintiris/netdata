//! Live position contract: next/previous
//! after one live append match stock libsystemd for file, directory and facade
//! readers, with and without an installed match.

use super::*;
use journal_core::file::{EntryField, EntryWriteOptions};

trait PositionCursor {
    fn step(&mut self) -> bool;
    fn step_back(&mut self) -> bool;
    fn head(&mut self);
    fn tail(&mut self);
    fn realtime(&self) -> u64;
    fn has_entry(&self) -> bool;
    fn add_match(&mut self, data: &[u8]);
    fn cursor(&self) -> String;
    fn seek_cursor_forward(&mut self, cursor: &str);
    fn seek_realtime(&mut self, usec: u64);
}

impl PositionCursor for FileReader {
    fn step(&mut self) -> bool {
        self.next().expect("next")
    }
    fn step_back(&mut self) -> bool {
        self.previous().expect("previous")
    }
    fn head(&mut self) {
        self.seek_head()
    }
    fn tail(&mut self) {
        self.seek_tail()
    }
    fn realtime(&self) -> u64 {
        self.get_realtime_usec().expect("realtime")
    }
    fn has_entry(&self) -> bool {
        self.get_realtime_usec().is_ok()
    }
    fn add_match(&mut self, data: &[u8]) {
        FileReader::add_match(self, data)
    }
    fn cursor(&self) -> String {
        self.get_cursor().expect("cursor")
    }
    fn seek_cursor_forward(&mut self, cursor: &str) {
        self.seek_cursor_direction(cursor, Direction::Forward)
            .expect("seek cursor")
    }
    fn seek_realtime(&mut self, usec: u64) {
        FileReader::seek_realtime(self, usec)
    }
}

impl PositionCursor for DirectoryReader {
    fn step(&mut self) -> bool {
        self.next().expect("next")
    }
    fn step_back(&mut self) -> bool {
        self.previous().expect("previous")
    }
    fn head(&mut self) {
        self.seek_head()
    }
    fn tail(&mut self) {
        self.seek_tail()
    }
    fn realtime(&self) -> u64 {
        self.get_realtime_usec().expect("realtime")
    }
    fn has_entry(&self) -> bool {
        self.get_realtime_usec().is_ok()
    }
    fn add_match(&mut self, data: &[u8]) {
        DirectoryReader::add_match(self, data)
    }
    fn cursor(&self) -> String {
        self.get_cursor().expect("cursor")
    }
    fn seek_cursor_forward(&mut self, cursor: &str) {
        self.seek_cursor_direction(cursor, Direction::Forward)
            .expect("seek cursor")
    }
    fn seek_realtime(&mut self, usec: u64) {
        DirectoryReader::seek_realtime(self, usec)
    }
}

impl PositionCursor for SdJournal {
    fn step(&mut self) -> bool {
        self.next().expect("next") > 0
    }
    fn step_back(&mut self) -> bool {
        self.previous().expect("previous") > 0
    }
    fn head(&mut self) {
        self.seek_head()
    }
    fn tail(&mut self) {
        self.seek_tail()
    }
    fn realtime(&self) -> u64 {
        self.get_realtime_usec().expect("realtime")
    }
    fn has_entry(&self) -> bool {
        self.get_realtime_usec().is_ok()
    }
    fn add_match(&mut self, data: &[u8]) {
        SdJournal::add_match(self, data)
    }
    fn cursor(&self) -> String {
        self.get_cursor().expect("cursor")
    }
    fn seek_cursor_forward(&mut self, cursor: &str) {
        self.seek_cursor_direction(cursor, Direction::Forward)
            .expect("seek cursor")
    }
    fn seek_realtime(&mut self, usec: u64) {
        self.seek_realtime_usec(usec)
    }
}

struct LiveJournal {
    file: JournalFile<MmapMut>,
    writer: JournalWriter,
}

impl LiveJournal {
    fn create(path: &Path, compact: bool, seqnum_seed: u8) -> Self {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
        let repo = RepoFile::from_path(path).expect("journal path");
        let mut file = JournalFile::<MmapMut>::create(
            &repo,
            JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(seqnum_seed))
                .with_compact(compact),
        )
        .expect("create journal");
        let writer = JournalWriter::new(&mut file, 1, test_uuid(4)).expect("writer");
        Self { file, writer }
    }

    fn append(&mut self, usec: u64, extra: Option<&[u8]>) {
        let message = format!("MESSAGE=row{usec}");
        let mut payloads = vec![message.as_bytes(), b"K=v".as_slice()];
        payloads.extend(extra);
        self.writer
            .add_entry(&mut self.file, &payloads, usec, usec)
            .expect("append");
        self.file.sync().expect("sync");
    }
}

fn result(cursor: &mut dyn PositionCursor, moved: bool) -> u64 {
    if moved { cursor.realtime() } else { 0 }
}

type Setup = fn(&mut dyn PositionCursor);

const STATES: &[(&str, u64, Setup, u64, u64)] = &[
    ("empty-open", 0, |_| {}, 1, 0),
    ("seek-head", 1, |c| c.head(), 1, 0),
    (
        "on-last-row",
        1,
        |c| {
            c.step();
        },
        2,
        0,
    ),
    (
        "forward-eof",
        1,
        |c| {
            c.step();
            c.step();
        },
        2,
        0,
    ),
    ("explicit-tail", 1, |c| c.tail(), 0, 2),
    (
        "backward-eof",
        1,
        |c| {
            c.step();
            c.step_back();
        },
        2,
        0,
    ),
];

#[test]
fn position_contract_matches_libsystemd() {
    type Open = fn(&Path) -> Box<dyn PositionCursor>;
    let openers: [(&str, Open); 3] = [
        ("file", |path| {
            Box::new(FileReader::open(path).expect("open file"))
        }),
        ("directory", |path| {
            Box::new(DirectoryReader::open(path.parent().unwrap()).expect("open directory"))
        }),
        ("facade", |path| {
            Box::new(SdJournalOpenFilePath(path, 0).expect("open facade"))
        }),
    ];
    for (reader, open) in openers {
        for compact in [false, true] {
            for filtered in [false, true] {
                for &(state, initial, setup, next, previous) in STATES {
                    for backward in [false, true] {
                        let dir = tempfile::tempdir().expect("temp dir");
                        let path = dir.path().join("journal/system.journal");
                        let mut live = LiveJournal::create(&path, compact, 3);
                        for usec in 1..=initial {
                            live.append(usec, None);
                        }
                        let mut cursor = open(&path);
                        if filtered {
                            cursor.add_match(b"K=v");
                        }
                        setup(cursor.as_mut());
                        live.append(initial + 1, None);
                        let (got, want) = if backward {
                            let moved = cursor.step_back();
                            (result(cursor.as_mut(), moved), previous)
                        } else {
                            let moved = cursor.step();
                            (result(cursor.as_mut(), moved), next)
                        };
                        assert_eq!(
                            got, want,
                            "{reader} compact={compact} filtered={filtered} {state} backward={backward}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn absent_match_observes_append() {
    for compact in [false, true] {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("journal/system.journal");
        let mut live = LiveJournal::create(&path, compact, 3);
        live.append(1, None);
        let mut reader = FileReader::open(&path).expect("open");
        reader.add_match(b"TARGET=new");
        assert!(!reader.next().expect("absent"));
        live.append(2, Some(b"TARGET=new"));
        assert!(reader.next().expect("appended"), "compact={compact}");
        assert_eq!(reader.get_realtime_usec().expect("realtime"), 2);
    }
}

#[test]
fn cursor_seek_observes_append() {
    type Open = fn(&Path) -> Box<dyn PositionCursor>;
    let openers: [(&str, Open); 3] = [
        ("file", |path| {
            Box::new(FileReader::open(path).expect("open file"))
        }),
        ("directory", |path| {
            Box::new(DirectoryReader::open(path.parent().unwrap()).expect("open directory"))
        }),
        ("facade", |path| {
            Box::new(SdJournalOpenFilePath(path, 0).expect("open facade"))
        }),
    ];
    for (kind, open) in openers {
        for filtered in [false, true] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("journal/system.journal");
            let mut live = LiveJournal::create(&path, false, 3);
            live.append(1, None);
            let mut first = open(&path);
            assert!(first.step(), "{kind}: first row");
            let cursor = first.cursor();
            let mut reader = open(&path);
            if filtered {
                reader.add_match(b"TARGET=new");
                assert!(!reader.step(), "{kind}: absent");
            } else {
                assert!(reader.step() && !reader.step(), "{kind}: one row then eof");
            }
            live.append(2, Some(b"TARGET=new"));
            reader.seek_cursor_forward(&cursor);
            assert_eq!(
                reader.realtime(),
                if filtered { 2 } else { 1 },
                "{kind}/filtered={filtered}"
            );
            if !filtered {
                assert!(reader.step() && reader.realtime() == 2, "{kind}: next row");
            }
        }
    }
}

#[test]
fn getters_keep_last_entry_after_failed_move() {
    for filtered in [false, true] {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("journal/system.journal");
        let mut live = LiveJournal::create(&path, false, 3);
        live.append(1, None);
        live.append(2, None);
        let mut reader = FileReader::open(&path).expect("open");
        if filtered {
            reader.add_match(b"K=v");
        }
        assert!(reader.next().unwrap() && reader.next().unwrap());
        assert!(!reader.next().unwrap());
        assert_eq!(reader.get_realtime_usec().expect("after EOF"), 2);
        reader.seek_tail();
        assert!(reader.get_realtime_usec().is_err(), "tail has no entry");
    }
}

#[test]
fn merged_directory_boundaries_and_eof() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut first = LiveJournal::create(&dir.path().join("journal/a.journal"), false, 3);
    let mut second = LiveJournal::create(&dir.path().join("journal/b.journal"), false, 5);
    first.append(1, None);
    second.append(2, None);
    first.append(3, None);
    let mut reader = DirectoryReader::open(dir.path().join("journal")).expect("open");
    let c: &mut dyn PositionCursor = &mut reader;
    let moved = c.step_back();
    assert_eq!(result(c, moved), 0, "previous at open");
    for want in [1, 2, 3] {
        let moved = c.step();
        assert_eq!(result(c, moved), want, "forward");
    }
    assert!(!c.step(), "forward EOF");
    assert_eq!(c.realtime(), 3, "getter after forward EOF keeps row 3");
    let moved = c.step_back();
    assert_eq!(result(c, moved), 2, "reverse after EOF");
    let moved = c.step();
    assert_eq!(result(c, moved), 3, "forward again");
    assert!(!c.step(), "forward EOF again");
    second.append(4, None);
    let moved = c.step();
    assert_eq!(result(c, moved), 4, "next after append");
    let moved = c.step_back();
    assert_eq!(result(c, moved), 3, "reverse");
    c.tail();
    assert!(!c.step(), "next at tail");
    let moved = c.step_back();
    assert_eq!(result(c, moved), 4, "previous at tail");
    for want in [3, 2, 1] {
        let moved = c.step_back();
        assert_eq!(result(c, moved), want, "backward");
    }
    assert!(!c.step_back(), "backward EOF");
    assert_eq!(c.realtime(), 1, "getter after backward EOF keeps row 1");
    c.head();
    assert!(!c.step_back(), "previous at head");
    let moved = c.step();
    assert_eq!(result(c, moved), 1, "next at head");
}

#[test]
fn directory_seek_realtime_clears_current_entry() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("journal/system.journal");
    let mut live = LiveJournal::create(&path, false, 3);
    live.append(1, None);
    live.append(2, None);
    let mut reader = DirectoryReader::open(path.parent().unwrap()).expect("open");
    assert!(reader.next().unwrap());
    reader.seek_realtime(2);
    assert!(reader.get_realtime_usec().is_err());
    assert!(reader.next().unwrap());
    assert_eq!(reader.get_realtime_usec().unwrap(), 2);
}

#[test]
fn directory_getters_keep_last_entry_after_failed_move() {
    for filtered in [false, true] {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("journal/system.journal");
        let mut live = LiveJournal::create(&path, false, 3);
        live.append(1, None);
        live.append(2, None);
        let mut reader = DirectoryReader::open(path.parent().unwrap()).expect("open");
        if filtered {
            reader.add_match(b"K=v");
        }
        assert!(reader.next().unwrap() && reader.next().unwrap());
        assert!(!reader.next().unwrap());
        assert_eq!(reader.get_realtime_usec().expect("after EOF"), 2);
        reader.get_cursor().expect("cursor after EOF");
        assert!(reader.previous().unwrap(), "reverse");
        assert_eq!(reader.get_realtime_usec().unwrap(), 1);
        assert!(!reader.previous().unwrap());
        assert_eq!(reader.get_realtime_usec().expect("after start"), 1);
        reader.seek_tail();
        assert!(reader.get_realtime_usec().is_err(), "tail has no entry");
    }
}

/// Sequential directory reading must still poll earlier files after EOF, so an
/// append to `a` after `b` (read last) reaches EOF is returned.
#[test]
fn sequential_directory_polls_earlier_file_after_eof() {
    for compact in [false, true] {
        let dir = tempfile::tempdir().expect("temp dir");
        let open = |name: &str, first_seqnum: u64| {
            let repo = RepoFile::from_path(&dir.path().join(name)).expect("journal path");
            let mut file = JournalFile::<MmapMut>::create(
                &repo,
                JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3))
                    .with_compact(compact),
            )
            .expect("create journal");
            let writer = JournalWriter::new(&mut file, first_seqnum, test_uuid(4)).expect("writer");
            LiveJournal { file, writer }
        };
        let mut a = open("a.journal", 1);
        let mut b = open("b.journal", 4);
        for usec in 1..=3 {
            a.append(usec, None);
        }
        for usec in 4..=5 {
            b.append(usec, None);
        }
        let mut reader = DirectoryReader::open(dir.path()).expect("open directory");
        assert!(reader.non_overlapping, "compact={compact}");
        for usec in 1..=5 {
            assert!(reader.next().unwrap(), "compact={compact}: row {usec}");
            assert_eq!(reader.get_realtime_usec().unwrap(), usec);
        }
        assert!(!reader.next().unwrap(), "compact={compact}: eof");
        // Seqnum 6 continues the shared sequence; a's writer would reuse 4.
        a.writer
            .add_entry_fields_with_options(
                &mut a.file,
                [EntryField::Raw(b"MESSAGE=row6")],
                6,
                6,
                EntryWriteOptions::default().seqnum(6),
            )
            .expect("append");
        a.file.sync().expect("sync");
        assert!(
            reader.next().unwrap(),
            "compact={compact}: append to earlier file"
        );
        assert_eq!(reader.get_realtime_usec().unwrap(), 6, "compact={compact}");
        assert!(
            reader.get_cursor().unwrap().contains(";i=6;"),
            "compact={compact}: {}",
            reader.get_cursor().unwrap()
        );
        assert!(
            !reader.next().unwrap(),
            "compact={compact}: eof after append"
        );
    }
}

/// A cursor seek past the last entry is a seek location, not a tail: rows
/// appended later are returned, for files and directories.
#[test]
fn future_cursor_seek_observes_append() {
    let mut failures = Vec::new();
    for directional in [false, true] {
        for directory in [false, true] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("journal/system.journal");
            let mut live = LiveJournal::create(&path, false, 3);
            live.append(1, None);
            let mut first = FileReader::open(&path).expect("open");
            assert!(first.next().unwrap());
            // The written row has seqnum 1; i=2 names the next, unwritten one.
            let cursor = first.get_cursor().unwrap().replace(";i=1;", ";i=2;");
            assert!(cursor.contains(";i=2;"), "{cursor}");
            let label = format!("directional={directional}/directory={directory}");
            let moved = if directory {
                let mut reader = DirectoryReader::open(path.parent().unwrap()).expect("open");
                if directional {
                    reader
                        .seek_cursor_direction(&cursor, Direction::Forward)
                        .unwrap();
                } else {
                    reader.seek_cursor(&cursor).unwrap();
                }
                live.append(2, None);
                reader.next().unwrap() && reader.get_realtime_usec().ok() == Some(2)
            } else {
                let mut reader = FileReader::open(&path).expect("open");
                if directional {
                    reader
                        .seek_cursor_direction(&cursor, Direction::Forward)
                        .unwrap();
                } else {
                    reader.seek_cursor(&cursor).unwrap();
                }
                live.append(2, None);
                reader.next().unwrap() && reader.get_realtime_usec().ok() == Some(2)
            };
            if !moved {
                failures.push(label);
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// Past a cursor beyond the last entry, failed moves keep no current entry and
/// backward movement returns the newest entry at the seek, as libsystemd does
/// for a cursor naming the next seqnum.
#[test]
fn future_cursor_seek_has_no_entry_until_moved_back() {
    let mut failures = Vec::new();
    for filtered in [false, true] {
        for directory in [false, true] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("journal/system.journal");
            let mut live = LiveJournal::create(&path, false, 3);
            live.append(1, None);
            live.append(2, None);
            let mut reader: Box<dyn PositionCursor> = if directory {
                Box::new(DirectoryReader::open(path.parent().unwrap()).expect("open"))
            } else {
                Box::new(FileReader::open(&path).expect("open"))
            };
            if filtered {
                reader.add_match(b"K=v");
            }
            assert!(reader.step());
            // i=3 names the next seqnum, so libsystemd's previous also returns
            // seqnum 2 after the append below.
            let cursor = reader.cursor().replace(";i=1;", ";i=3;");
            reader.seek_cursor_forward(&cursor);
            let label = format!("filtered={filtered}/directory={directory}");
            for _ in 0..2 {
                if reader.step() || reader.has_entry() {
                    failures.push(format!("{label}: entry after a failed move"));
                }
            }
            live.append(3, None);
            if !reader.step_back() || reader.realtime() != 2 {
                failures.push(format!("{label}: previous did not return the newest entry"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// A match added after a past-end cursor seek applies to the backward step
/// that resolves the seek location.
#[test]
fn match_added_after_past_end_seek_applies_to_previous() {
    let mut failures = Vec::new();
    for directory in [false, true] {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("journal/system.journal");
        let mut live = LiveJournal::create(&path, false, 3);
        live.append(1, Some(b"X=a"));
        live.append(2, Some(b"X=b"));
        for (filter, want) in [(b"X=a".as_slice(), Some(1)), (b"X=none".as_slice(), None)] {
            let mut reader: Box<dyn PositionCursor> = if directory {
                Box::new(DirectoryReader::open(path.parent().unwrap()).expect("open"))
            } else {
                Box::new(FileReader::open(&path).expect("open"))
            };
            assert!(reader.step());
            assert!(reader.step());
            let cursor = reader.cursor().replace(";i=2;", ";i=3;");
            reader.seek_cursor_forward(&cursor);
            reader.add_match(filter);
            let got = reader.step_back().then(|| reader.realtime());
            if got != want {
                failures.push(format!(
                    "directory={directory}: previous={got:?}, want {want:?}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

fn past_end_reader(directory: bool, path: &Path) -> Box<dyn PositionCursor> {
    if directory {
        Box::new(DirectoryReader::open(path.parent().unwrap()).expect("open"))
    } else {
        Box::new(FileReader::open(path).expect("open"))
    }
}

/// A match added after a past-end cursor seek keeps the seek location: next
/// returns nothing without appends, and previous after an append returns the
/// newest row visible at the seek.
#[test]
fn match_added_after_past_end_seek_keeps_location() {
    let mut failures = Vec::new();
    for directory in [false, true] {
        for append_first in [false, true] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("journal/system.journal");
            let mut live = LiveJournal::create(&path, false, 3);
            live.append(1, Some(b"X=x"));
            live.append(2, Some(b"X=x"));
            let mut reader = past_end_reader(directory, &path);
            assert!(reader.step());
            assert!(reader.step());
            let cursor = reader.cursor().replace(";i=2;", ";i=3;");
            reader.seek_cursor_forward(&cursor);
            reader.add_match(b"X=x");
            let (got, want) = if append_first {
                live.append(3, Some(b"X=x"));
                (reader.step_back().then(|| reader.realtime()), Some(2))
            } else {
                (reader.step().then(|| reader.realtime()), None)
            };
            if got != want {
                failures.push(format!(
                    "directory={directory} append={append_first}: got {got:?}, want {want:?}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// A filter installed before a past-end seek does not limit a later match:
/// previous resolves against every row before the seek.
#[test]
fn match_before_past_end_seek_does_not_limit_later_match() {
    let mut failures = Vec::new();
    for directory in [false, true] {
        for first in [b"X=a".as_slice(), b"X=none".as_slice()] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("journal/system.journal");
            let mut live = LiveJournal::create(&path, false, 3);
            live.append(1, Some(b"X=a"));
            live.append(2, Some(b"X=b"));
            let mut reader = past_end_reader(directory, &path);
            assert!(reader.step());
            assert!(reader.step());
            let cursor = reader.cursor().replace(";i=2;", ";i=3;");
            reader.add_match(first);
            reader.seek_cursor_forward(&cursor);
            reader.add_match(b"X=b");
            let got = reader.step_back().then(|| reader.realtime());
            if got != Some(2) {
                failures.push(format!(
                    "directory={directory} first={}: previous={got:?}, want Some(2)",
                    String::from_utf8_lossy(first)
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// previous after a realtime seek resolves against the current population,
/// so rows appended after the seek and at or before the seek time are returned.
#[test]
fn realtime_seek_previous_sees_live_appends() {
    let mut failures = Vec::new();
    for directory in [false, true] {
        for filtered in [false, true] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("journal/system.journal");
            let mut live = LiveJournal::create(&path, false, 3);
            live.append(1, Some(b"X=x"));
            live.append(2, Some(b"X=x"));
            let mut reader = past_end_reader(directory, &path);
            if filtered {
                reader.add_match(b"X=x");
            }
            reader.seek_realtime(100);
            live.append(3, Some(b"X=x"));
            let got = reader.step_back().then(|| reader.realtime());
            if got != Some(3) {
                failures.push(format!(
                    "directory={directory} filtered={filtered}: previous={got:?}, want Some(3)"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// After a sequential directory read reaches end-of-data, appends to several
/// files are returned in time order, as libsystemd merges every file.
#[test]
fn sequential_directory_appends_after_eof_merge() {
    let dir = tempfile::tempdir().expect("temp dir");
    let open = |name: &str, first_seqnum: u64| {
        let repo = RepoFile::from_path(&dir.path().join(name)).expect("journal path");
        let mut file = JournalFile::<MmapMut>::create(
            &repo,
            JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3)),
        )
        .expect("create journal");
        let writer = JournalWriter::new(&mut file, first_seqnum, test_uuid(4)).expect("writer");
        LiveJournal { file, writer }
    };
    let mut a = open("a.journal", 1);
    let mut b = open("b.journal", 4);
    for usec in 1..=3 {
        a.append(usec, None);
    }
    for usec in 4..=5 {
        b.append(usec, None);
    }
    let mut reader = DirectoryReader::open(dir.path()).expect("open directory");
    assert!(reader.non_overlapping);
    for usec in 1..=5 {
        assert!(reader.next().unwrap(), "row {usec}");
    }
    assert!(!reader.next().unwrap(), "eof");
    b.append(6, None);
    a.writer
        .add_entry_fields_with_options(
            &mut a.file,
            [EntryField::Raw(b"MESSAGE=row7")],
            7,
            7,
            EntryWriteOptions::default().seqnum(7),
        )
        .expect("append");
    a.file.sync().expect("sync");
    for want in [6, 7] {
        assert!(reader.next().unwrap(), "row {want}");
        assert_eq!(reader.get_realtime_usec().unwrap(), want);
    }
    assert!(!reader.next().unwrap(), "eof after appends");
}
