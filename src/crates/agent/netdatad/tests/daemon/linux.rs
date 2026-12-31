// SPDX-License-Identifier: GPL-3.0-or-later
//! What only Linux has: the announcements of `logind`, and the helpers of the collectors for traffic control and
//! containers.

use std::collections::BTreeSet;
use std::os::unix::net::UnixListener;

use super::*;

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
    let (mut bus, _) = listener.accept().unwrap();
    bus.set_read_timeout(Some(PATIENCE)).unwrap();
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
        assert!(running.wait().success());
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
        assert!(running.stop(Signal::SIGTERM).success());
        assert!(!agent.reasons().contains("system-shutdown"));
    });
}

/// The names of the `NETDATA_*` variables that a script wrote to a file.
fn variables(agent: &Agent, file: &str) -> BTreeSet<String> {
    let text = agent.text(file);
    let names = text.lines().filter_map(|line| line.split_once('='));
    names
        .map(|(name, _)| name.to_owned())
        .filter(|name| name.starts_with("NETDATA_"))
        .collect()
}

#[test]
fn helpers_of_collectors_have_the_environment_of_plugins() {
    let agent = Agent::new();
    let dump = |name: &str| {
        let file = agent.at(name).display().to_string();
        format!("env > '{file}.new' && mv '{file}.new' '{file}'\nsleep 60")
    };
    agent.program("test.plugin", &dump("of-plugin"));
    agent.program("tc-qos-helper.sh", &dump("of-tc"));
    let running = agent.start();
    let [plugin, tc] = ["of-plugin", "of-tc"].map(|file| {
        wait_for("the script", || {
            Some(variables(&agent, file)).filter(|names| !names.is_empty())
        })
    });
    for name in ["NETDATA_USER_CONFIG_DIR", "NETDATA_CGROUP_NAME_TIMEOUT_MS"] {
        assert!(plugin.contains(name), "{name}: {plugin:?}");
    }
    let missing: Vec<_> = plugin.difference(&tc).collect();
    assert!(missing.is_empty(), "{missing:?}");
    assert!(running.stop(Signal::SIGTERM).success());
}
