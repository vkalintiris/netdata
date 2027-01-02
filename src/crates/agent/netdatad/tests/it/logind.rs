// SPDX-License-Identifier: GPL-3.0-or-later
//! The announcements of `logind`, over a system bus of the test.

use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
};

use nd_test::{LIMIT, in_time};

use crate::agent::{Agent, Running};

/// A D-Bus message with a serial number, from `:1.7`: a signal with a flag, or the answer to a call with a text.
enum Told<'a> {
    Signal(&'a str, bool),
    Answer(u32, &'a str),
}

fn field(fields: &mut Vec<u8>, code: u8, kind: u8, value: &[u8]) {
    fields.resize(fields.len().next_multiple_of(8), 0);
    fields.extend([code, 1, kind, 0]);
    fields.extend(value);
}

fn text(text: &str) -> Vec<u8> {
    let mut value = (text.len() as u32).to_le_bytes().to_vec();
    value.extend(text.as_bytes());
    value.push(0);
    value
}

fn message(told: Told<'_>) -> Vec<u8> {
    let mut fields = Vec::new();
    let (kind, body) = match told {
        Told::Signal(member, flag) => {
            field(&mut fields, 1, b'o', &text("/org/freedesktop/login1"));
            let manager = text("org.freedesktop.login1.Manager");
            field(&mut fields, 2, b's', &manager);
            field(&mut fields, 3, b's', &text(member));
            field(&mut fields, 8, b'g', b"\x01b\0");
            field(&mut fields, 7, b's', &text(":1.7"));
            (4, u32::from(flag).to_le_bytes().to_vec())
        }
        Told::Answer(serial, answer) => {
            field(&mut fields, 5, b'u', &serial.to_le_bytes());
            field(&mut fields, 8, b'g', b"\x01s\0");
            (2, text(answer))
        }
    };
    let mut message = vec![b'l', kind, 0, 1];
    message.extend((body.len() as u32).to_le_bytes());
    message.extend(9_u32.to_le_bytes());
    message.extend((fields.len() as u32).to_le_bytes());
    message.extend(&fields);
    message.resize(message.len().next_multiple_of(8), 0);
    message.extend(body);
    message
}

/// The serial of the next call and the call as text.
fn next_call(bus: &mut UnixStream) -> (u32, String) {
    let mut head = [0; 16];
    bus.read_exact(&mut head).unwrap();
    let number = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap());
    let mut rest = vec![0; number(12).next_multiple_of(8) as usize + number(4) as usize];
    bus.read_exact(&mut rest).unwrap();
    (number(8), String::from_utf8_lossy(&rest).into_owned())
}

/// The daemon on a bus where `:1.7` owns the name of `logind`, or another.
fn announced(owner: &str, signals: &[(&str, bool)], check: impl FnOnce(&Agent, Running<'_>)) {
    let agent = Agent::new();
    let listener = UnixListener::bind(agent.at("bus")).unwrap();
    let running = agent.start();
    let accept = move || (listener.accept().unwrap().0, listener);
    let (mut bus, _listener) = in_time("the daemon to come to the bus", accept);
    bus.set_read_timeout(Some(LIMIT)).unwrap();
    let mut login = Vec::new();
    while !login.ends_with(b"\r\n") {
        let mut byte = [0];
        bus.read_exact(&mut byte).unwrap();
        login.extend(byte);
    }
    assert!(login.starts_with(b"\0AUTH EXTERNAL 3"), "{login:?}");
    bus.write_all(b"OK 0123456789abcdef\r\n").unwrap();
    let mut begin = [0; 7];
    bus.read_exact(&mut begin).unwrap();
    assert_eq!(&begin, b"BEGIN\r\n");
    assert!(next_call(&mut bus).1.contains("Hello"));
    for member in ["PrepareForShutdown", "PrepareForSleep"] {
        let rule = next_call(&mut bus).1;
        assert!(rule.contains("AddMatch") && rule.contains(member), "{rule}");
    }
    for (member, flag) in signals {
        bus.write_all(&message(Told::Signal(member, *flag)))
            .unwrap();
        let (serial, question) = next_call(&mut bus);
        assert!(question.contains("GetNameOwner"), "{question}");
        bus.write_all(&message(Told::Answer(serial, owner)))
            .unwrap();
    }
    check(&agent, running);
}

#[test]
fn it_stops_when_logind_announces_the_end_of_the_system() {
    let signals = [
        ("PrepareForSleep", true),
        ("PrepareForSleep", false),
        ("PrepareForShutdown", false),
        ("PrepareForShutdown", true),
    ];
    announced(":1.7", &signals, |agent, running| {
        assert!(running.end().success());
        let reasons = agent.reasons();
        assert!(reasons.contains("system-shutdown"), "{reasons}");
        assert!(!reasons.contains("sigterm"), "{reasons}");
        let log = agent.log();
        for line in [
            "PrepareForSleep signal: suspend=true (suspending)",
            "PrepareForSleep signal: suspend=false (resuming)",
            "PrepareForShutdown signal: shutdown=false",
            "PrepareForShutdown signal: shutdown=true",
        ] {
            assert!(log.contains(line), "{line}\n{log}");
        }
    });
}

#[test]
fn nobody_but_logind_can_announce_the_end_of_the_system() {
    let signals = [("PrepareForShutdown", true), ("PrepareForShutdown", true)];
    announced(":1.8", &signals, |agent, running| {
        // the question about the second came after the first was judged
        assert!(!agent.log().contains("PrepareForShutdown signal"));
        running.stop();
        assert!(!agent.reasons().contains("system-shutdown"));
    });
}
