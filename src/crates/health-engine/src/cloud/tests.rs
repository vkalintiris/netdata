// SPDX-License-Identifier: GPL-3.0-or-later
//! `tests/cloud.txt` has what the C++ functions of the Agent gave for the samples and for some messages of Cloud.

use super::*;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn bytes(hex: &str) -> Vec<u8> {
    let digits = hex.as_bytes().chunks(2);
    let byte = |two: &[u8]| digit(two[0]).unwrap() << 4 | digit(two[1]).unwrap();
    digits.map(byte).collect()
}

/// The lines of the file that start with this word, without it.
fn stored(word: &str) -> Vec<&'static str> {
    include_str!("../../tests/cloud.txt")
        .lines()
        .map(|line| line.split_once(' ').unwrap_or((line, "")))
        .filter(|(first, _)| *first == word)
        .map(|(_, rest)| rest)
        .collect()
}

fn check_messages(word: &str, messages: &[impl Message]) {
    let stored = stored(word);
    assert_eq!(stored.len(), messages.len(), "{word}");
    for (number, (message, stored)) in messages.iter().zip(stored).enumerate() {
        assert_eq!(hex(&message.encode_to_vec()), stored, "{word} {number}");
    }
}

#[test]
fn messages_have_the_bytes_of_cpp() {
    check_messages("entry", &samples::entries());
    check_messages("snapshot", &samples::snapshots());
    check_messages("definition", &samples::definitions());
}

#[test]
fn requests_are_read_as_in_cpp() {
    for kind in Kind::ALL {
        assert_eq!(Kind::named(kind.name().to_bytes()), Some(kind));
        let stored = stored(&format!("{kind:?}"));
        assert!(stored.len() > 15, "{kind:?}");
        for line in stored {
            let (message, expected) = line.split_once(' ').unwrap();
            let request = Request::read(kind, &bytes(message));
            let request = request.map_or("none".to_owned(), |request| format!("{request:?}"));
            assert_eq!(request, expected, "{kind:?} {message}");
        }
    }
}

/// C++ takes such a field as one that it does not know, and goes on. Cloud sends none.
#[test]
fn a_field_of_another_type_makes_a_request_unreadable() {
    let number_for_text = [1 << 3, 5];
    assert_eq!(
        Request::read(Kind::StartAlarmStreaming, &number_for_text),
        None
    );
}

#[test]
fn a_request_for_a_definition_can_be_read() {
    let hash = "ff000000-0000-4000-8000-0123456789ab".to_owned();
    let message = Request::for_definition(hash.clone());
    assert_eq!(
        Request::read(Kind::SendAlarmConfiguration, &message),
        Some(Request::Definition { hash })
    );
}

#[test]
fn ids_are_read_as_the_agent_does() {
    let id = [
        0xff, 0, 0, 0, 0, 0, 0x4a, 0xbc, 0x80, 0, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
    ];
    for text in [
        "ff000000-0000-4abc-8000-0123456789ab",
        "FF000000-0000-4ABC-8000-0123456789AB",
        "ff00000000004abc80000123456789ab",
        "-ff-00-00-0000004abc80000123456789ab",
        "ff000000-0000-4abc-8000-0123456789abcdef and more",
        "ff000000-0000-4abc-8000-0123456789ab-",
    ] {
        assert_eq!(read_id(text.as_bytes()), Some(id), "{text}");
    }
    assert_eq!(read_id(b"ff00000000004abc80000123456789ab\xff"), Some(id));
    for text in [
        "",
        "ff000000-0000-4abc-8000-0123456789a",
        "ff000000-00004abc80000123456789ab",
        "ff000000-0000-4abc-80000123456789ab",
        "f-f000000-0000-4abc-8000-0123456789ab",
        "ff000000--0000-4abc-80000123456789ab",
        "ff-00-0000-0000-4abc-80000123456789ab",
        "gf000000-0000-4abc-8000-0123456789ab",
        " ff000000-0000-4abc-8000-0123456789ab",
    ] {
        assert_eq!(read_id(text.as_bytes()), None, "{text}");
    }
}

#[test]
fn statuses_of_the_database_are_those_of_cloud() {
    let statuses = (-3..6).map(Status::of);
    let expected = [
        Status::Unknown,
        Status::Removed,
        Status::NotANumber,
        Status::Unknown,
        Status::Clear,
        Status::Unknown,
        Status::Warning,
        Status::Critical,
        Status::Unknown,
    ];
    assert!(statuses.eq(expected));
}

#[test]
fn a_change_that_another_one_may_follow_waits() {
    // from -3 to 5 both ways, as the C function of the Agent gave them
    let expected = [
        [0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 0, 0, 600, 10, 0, 0, 0, 0],
        [0, 600, 600, 600, 10, 0, 0, 0, 0],
        [0, 600, 600, 600, 10, 0, 0, 0, 0],
        [0, 600, 600, 600, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 10, 600, 600, 10, 0, 0, 0, 0],
        [0, 10, 600, 600, 10, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 0, 0, 0],
    ];
    for (from, row) in (-3..6).zip(expected) {
        assert!((-3..6).map(|to| delay(from, to)).eq(row), "from {from}");
    }
}

#[test]
fn values_are_numbers_that_cloud_can_store() {
    let values = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.5];
    assert_eq!(values.map(sendable), [0.0, f64::MAX, f64::MIN, -1.5]);
}
