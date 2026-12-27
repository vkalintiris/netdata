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
    for kind in [
        Kind::StartAlarmStreaming,
        Kind::SendAlarmCheckpoint,
        Kind::SendAlarmSnapshot,
        Kind::SendAlarmConfiguration,
    ] {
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
        assert_eq!(read_id(text), Some(id), "{text}");
    }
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
        assert_eq!(read_id(text), None, "{text}");
    }
}
