use std::collections::HashMap;
use std::time::Duration;

use super::*;

fn id(seq: u64) -> file_registry::FileId {
    file_registry::FileId::new(file_registry::test_identity(), 0, seq, 7)
}

fn sealed(seq: u64, min_s: u32, max_s: u32) -> FileDesc {
    FileDesc {
        id: id(seq),
        min_s,
        max_s,
        bytes: seq * 100,
        kind: FileKind::Sealed,
    }
}

fn wal(seq: u64, min_s: u32, max_s: u32) -> FileDesc {
    FileDesc {
        kind: FileKind::Wal {
            min_ns: u64::from(min_s) * 1_000_000_000,
            max_ns: u64::from(max_s) * 1_000_000_000 + 5,
        },
        ..sealed(seq, min_s, max_s)
    }
}

struct Case {
    files: Vec<FileDesc>,
    window: Range<u32>,
    n: usize,
    expected: Selection,
}

#[test]
fn select_newest_takes_the_newest_files_and_covers_what_they_make_exact() {
    let cases: HashMap<&str, Case> = HashMap::from([
        (
            "no files: the window is covered whole",
            Case {
                files: Vec::new(),
                window: 100..200,
                n: 4,
                expected: Selection {
                    taken: Vec::new(),
                    covered: 100..200,
                    remaining: Remaining::default(),
                },
            },
        ),
        (
            "every file fits: all taken, newest first, complete",
            Case {
                files: vec![sealed(1, 100, 120), sealed(2, 130, 150), wal(3, 150, 199)],
                window: 100..200,
                n: 8,
                expected: Selection {
                    taken: vec![2, 1, 0],
                    covered: 100..200,
                    remaining: Remaining::default(),
                },
            },
        ),
        (
            "the newest file only: the edge is one second past the next",
            Case {
                files: vec![sealed(1, 100, 120), sealed(2, 130, 150), wal(3, 160, 199)],
                window: 100..200,
                n: 1,
                expected: Selection {
                    taken: vec![2],
                    covered: 151..200,
                    remaining: Remaining {
                        files: 2,
                        bytes: 300,
                    },
                },
            },
        ),
        (
            "a file of late records is taken by its newest record and stays remaining",
            Case {
                files: vec![
                    sealed(1, 100, 190),
                    sealed(2, 150, 160),
                    sealed(3, 170, 180),
                ],
                window: 100..200,
                n: 1,
                expected: Selection {
                    taken: vec![0],
                    covered: 181..200,
                    remaining: Remaining {
                        files: 3,
                        bytes: 600,
                    },
                },
            },
        ),
        (
            "files ending in the same second are taken together",
            Case {
                files: vec![
                    sealed(1, 100, 150),
                    sealed(2, 140, 190),
                    sealed(3, 160, 190),
                ],
                window: 100..200,
                n: 1,
                expected: Selection {
                    taken: vec![1, 2],
                    covered: 151..200,
                    remaining: Remaining {
                        files: 2,
                        bytes: 300,
                    },
                },
            },
        ),
        (
            "files reaching past the window order by their newest second inside it",
            Case {
                files: vec![sealed(1, 50, 500), sealed(2, 150, 300), sealed(3, 100, 120)],
                window: 100..200,
                n: 1,
                expected: Selection {
                    taken: vec![0, 1],
                    covered: 121..200,
                    remaining: Remaining {
                        files: 2,
                        bytes: 400,
                    },
                },
            },
        ),
        (
            "files outside the window are not part of it",
            Case {
                files: vec![sealed(1, 10, 99), sealed(2, 100, 110), sealed(3, 200, 300)],
                window: 100..200,
                n: 1,
                expected: Selection {
                    taken: vec![1],
                    covered: 100..200,
                    remaining: Remaining::default(),
                },
            },
        ),
        (
            "zero is read as one",
            Case {
                files: vec![sealed(1, 100, 110), sealed(2, 120, 130)],
                window: 100..200,
                n: 0,
                expected: Selection {
                    taken: vec![1],
                    covered: 111..200,
                    remaining: Remaining {
                        files: 1,
                        bytes: 100,
                    },
                },
            },
        ),
        (
            "an empty window takes nothing",
            Case {
                files: vec![sealed(1, 100, 110)],
                window: 150..150,
                n: 4,
                expected: Selection {
                    taken: Vec::new(),
                    covered: 150..150,
                    remaining: Remaining::default(),
                },
            },
        ),
    ]);

    for (name, case) in cases {
        let selection = select_newest(&case.files, case.window, case.n);
        assert_eq!(selection, case.expected, "{name}");
    }
}

// Calls that follow each other's edges cover the window once: every file
// overlapping a call's part is taken by that call or left for a later one,
// the parts join without a gap or an overlap, and each file has one home.
#[test]
fn successive_calls_cover_the_window_once_and_read_every_file_where_it_matters() {
    let files = vec![
        sealed(1, 100, 190),
        sealed(2, 150, 160),
        sealed(3, 170, 180),
        wal(4, 185, 199),
        sealed(5, 101, 105),
        sealed(6, 101, 105),
    ];
    let window = 100..200;
    let mut before = window.end;
    let mut parts = Vec::new();
    let mut homes = Vec::new();
    loop {
        let part = window.start..before;
        let selection = select_newest(&files, part.clone(), 2);
        for (i, file) in files.iter().enumerate() {
            let reaches = file.overlaps(&selection.covered);
            assert_eq!(
                selection.taken.contains(&i),
                reaches && file.overlaps(&part),
                "file {i} in part {part:?}"
            );
        }
        let home: Vec<usize> = selection
            .taken
            .iter()
            .zip(selection.home(&files, &window))
            .filter_map(|(&i, home)| home.then_some(i))
            .collect();
        homes.push(home);
        parts.push(selection.covered.clone());
        if selection.complete(&part) {
            break;
        }
        before = selection.covered.start;
    }
    assert_eq!(parts, vec![181..200, 161..181, 106..161, 100..106]);
    // Each file has one home: the part of its newest record. The file of
    // late records (0) is opened by three parts and at home in the first.
    assert_eq!(homes, vec![vec![3, 0], vec![2], vec![1], vec![4, 5]]);
}

#[test]
fn files_for_budget_scales_the_pace_of_a_call() {
    let cases: HashMap<&str, (usize, Duration, usize)> = HashMap::from([
        (
            "half the target: twice the files",
            (10, Duration::from_millis(750), 20),
        ),
        (
            "twice the target: half the files",
            (10, Duration::from_secs(3), 5),
        ),
        ("never below one", (1, Duration::from_secs(60), 1)),
        (
            "never above the maximum",
            (10, Duration::from_micros(1), 1000),
        ),
        (
            "nothing read: the maximum",
            (0, Duration::from_millis(1), 1000),
        ),
    ]);
    for (name, (taken, elapsed, expected)) in cases {
        let files = files_for_budget(taken, elapsed, Duration::from_millis(1500), 1000);
        assert_eq!(files, expected, "{name}");
    }
}
