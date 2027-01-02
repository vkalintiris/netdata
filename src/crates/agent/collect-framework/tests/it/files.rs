// SPDX-License-Identifier: GPL-3.0-or-later
//! Files that are read each time, attributes that fail, and the words and numbers in them.

use std::{fs, time::Duration};

use nd_collect_framework::{Attribute, KeptFile, Key, Keys, Separators};

#[test]
fn files_are_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    assert!(KeptFile::open(&path).is_err());
    let long = "0123456789\n".repeat(5000);
    fs::write(&path, &long).unwrap();
    let mut file = KeptFile::open(&path).unwrap();
    assert_eq!(file.read().unwrap(), long);
    fs::write(&path, b"short \xff\n").unwrap();
    assert_eq!(file.read().unwrap(), "short \u{fffd}\n");
    fs::write(&path, "").unwrap();
    assert_eq!(file.read().unwrap(), "");
}

#[test]
fn an_attribute_that_fails_is_left_alone_for_a_minute() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("speed");
    let mut speed = Attribute::new(&path);
    let at = Duration::from_secs;
    assert_eq!(speed.number(at(5)), None);
    fs::write(&path, " 1000\n").unwrap();
    assert_eq!(speed.number(at(64)), None);
    assert_eq!(speed.number(at(65)), Some(1000));
    fs::write(&path, "-1\n").unwrap();
    assert_eq!(speed.number(at(66)), Some(0));
    let mut kept = Attribute::new(&path).keep_open(true);
    assert_eq!(kept.read(at(1), str::len), Some(2));
    fs::write(&path, "12345\n").unwrap();
    assert_eq!(kept.read(at(2), str::len), Some(5));
}

#[test]
fn an_attribute_that_worked_is_tried_again_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capacity");
    let mut capacity = Attribute::new(&path);
    let at = Duration::from_secs;
    fs::write(&path, "80").unwrap();
    assert_eq!(capacity.number(at(0)), Some(80));

    // one failure, or four in a row
    for failures in [1, 4] {
        fs::remove_file(&path).unwrap();
        for second in 1..=failures {
            assert_eq!(capacity.number(at(second)), None);
        }
        fs::write(&path, "79").unwrap();
        assert_eq!(capacity.number(at(failures + 1)), Some(79));
    }

    // the fifth in a row makes it wait, and each retry that fails waits again
    fs::remove_file(&path).unwrap();
    for second in [10, 11, 12, 13, 14, 74] {
        assert_eq!(capacity.number(at(second)), None);
    }
    fs::write(&path, "78").unwrap();
    assert_eq!(capacity.number(at(133)), None);
    assert_eq!(capacity.number(at(134)), Some(78));
    // and it starts over
    fs::remove_file(&path).unwrap();
    assert_eq!(capacity.number(at(135)), None);
    fs::write(&path, "77").unwrap();
    assert_eq!(capacity.number(at(136)), Some(77));
}

#[test]
fn a_line_is_split_into_words_at_the_separators() {
    let separators = Separators::new(":|");
    let words: Vec<_> = separators.words(" a:b| \tç,d\r").collect();
    assert_eq!(words, ["a", "b", "ç,d"]);
    assert_eq!(separators.words(" : ").next(), None);
    assert_eq!(separators.first(" x y z"), Some(["x", "y"]));
    assert_eq!(separators.first::<3>("x y"), None);
}

#[test]
fn numbers_are_read_by_the_names_before_them() {
    #[derive(Default, Debug, PartialEq)]
    struct Memory {
        free: u64,
        total: Option<u64>,
    }
    static KEYS: [Key<Memory>; 2] = [
        ("MemFree", |m, value| m.free = value),
        ("MemTotal", |m, value| m.total = Some(value)),
    ];
    let mut keys = Keys::new(&KEYS);
    let mut read = |text| {
        let mut memory = Memory::default();
        let found = keys.read_lines(&mut memory, text, &Separators::new(":"));
        (memory.free, memory.total, found)
    };
    for _ in 0..2 {
        let text = "MemTotal:  100 kB\nOther: 5 kB\nMemFree: 7 kB\n";
        assert_eq!(read(text), (7, Some(100), 2));
    }
    assert_eq!(read("MemFree: 8 kB\nMemTotal:\n"), (8, None, 1));
}
