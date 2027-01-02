// SPDX-License-Identifier: GPL-3.0-or-later
use std::{panic::catch_unwind, process::Stdio};

use super::*;

mod deeper {
    #[test]
    fn a_test_knows_its_name() {
        let name = format!("{:?}", crate::this_test!());
        assert!(
            name.contains("\"tests::deeper::a_test_knows_its_name\""),
            "{name}"
        );
        let same = crate::the_test!(a_test_knows_its_name);
        assert_eq!(format!("{same:?}"), name);
    }
}

#[test]
fn a_test_runs_alone() {
    const PARENT: &str = "PARENT";
    let here = std::process::id().to_string();
    this_test!().alone(
        |command| {
            command.env(PARENT, &here);
        },
        || assert_ne!(std::env::var(PARENT).unwrap(), here),
    );
}

#[tokio::test]
async fn a_test_of_tasks_runs_alone() {
    alone!(|| assert_eq!(part().as_deref(), Some("alone")));
}

/// A failure in the other process is one here.
#[test]
fn what_fails_alone_fails() {
    let test = this_test!();
    if part().is_some() {
        panic!("on purpose");
    }
    assert!(catch_unwind(|| test.alone(|_| {}, || {})).is_err());
}

/// So that a wrong name cannot pass for a test.
#[test]
fn no_test_is_a_failure() {
    let nobody = ThisTest::around("nd_test::tests::there_is_no_such_test::here");
    assert!(catch_unwind(|| nobody.alone(|_| {}, || {})).is_err());
}

#[test]
fn a_child_does_not_outlive_its_guard() {
    const LAST_WORDS: &str = "nobody ended this";
    if part().is_some() {
        std::thread::sleep(LIMIT);
        println!("{LAST_WORDS}");
        return;
    }
    let mut command = this_test!().as_part("hangs");
    command.stdin(Stdio::null()).stdout(Stdio::piped());
    let mut child = Running::start(&mut command);
    let output = child.stdout.take().unwrap();
    drop(child);
    let text = std::io::read_to_string(output).unwrap();
    assert!(!text.contains(LAST_WORDS), "{text}");
}

#[test]
fn waiting_ends_with_the_value() {
    let mut looks = 0;
    let found = wait_for("the third look", || {
        looks += 1;
        (looks == 3).then_some(looks)
    });
    assert_eq!(found, 3);
}

#[test]
fn files_come_with_their_directories() {
    let directory = tempfile::tempdir().unwrap();
    write_files(
        directory.path(),
        &[("proc/1/stat", "1 (init)"), ("proc/uptime", "5")],
    );
    let text = std::fs::read_to_string(directory.path().join("proc/1/stat")).unwrap();
    assert_eq!(text, "1 (init)");
}

#[test]
fn the_log_has_the_level_the_message_and_the_fields() {
    Log::of_this_thread(|log| {
        tracing::warn!(name = "x", count = 2, shown = %"y", "a message");
        assert_eq!(log.take(), ["WARN a message name=\"x\" count=2 shown=y"]);
        assert_eq!(log.lines(), Vec::<String>::new());
    });
}

/// Another test may come first to a line that this one wants to see.
#[test]
fn a_line_that_another_thread_said_before_is_in_the_log() {
    alone!(|| {
        let say = || tracing::info!("here");
        Log::of_this_thread(|log| {
            std::thread::spawn(say).join().unwrap();
            assert_eq!(log.lines(), Vec::<String>::new());
            say();
            assert_eq!(log.lines(), ["INFO here"]);
        });
    });
}

#[test]
fn requests_are_read_one_by_one() {
    let mut sent =
        &b"POST / HTTP/1.1\r\ncontent-length: 3\r\n\r\nabcGET /x HTTP/1.1\r\n\r\nPOST"[..];
    let first = HttpRequest::read(&mut sent).unwrap();
    assert!(first.head.ends_with(": 3\r\n\r\n"), "{first:?}");
    assert_eq!(first.body, b"abc");
    let second = HttpRequest::read(&mut sent).unwrap();
    assert_eq!(second.head, "GET /x HTTP/1.1\r\n\r\n");
    assert!(HttpRequest::read(&mut sent).is_none());
}

#[test]
fn random_numbers_stay_in_their_range_and_are_the_same_again() {
    let draw = |seed| {
        let mut random = Random::new(seed);
        (0..1000).map(|_| random.of(10..20)).collect::<Vec<_>>()
    };
    let numbers = draw(0);
    assert!((10..20).all(|n| numbers.contains(&n)) && numbers.iter().all(|n| (10..20).contains(n)));
    assert_eq!(numbers, draw(0));
    assert_ne!(numbers, draw(1));
}

#[test]
fn a_part_that_runs_into_the_code_of_its_parent_ends() {
    let output = this_test!().as_part("parent").output().unwrap();
    // the child comes here too, and asks for itself
    assert!(!output.status.success());
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(errors.contains("a part starts itself again"), "{errors}");
}
