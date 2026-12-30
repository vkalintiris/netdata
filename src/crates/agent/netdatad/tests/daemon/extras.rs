// SPDX-License-Identifier: GPL-3.0-or-later
//! What is off by default or needs a system around it: the load for measurements, the chart of the allocator, and the
//! announcements of `logind`.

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

#[test]
fn a_load_for_measurements_is_made_with_its_past() {
    let agent = Agent::new();
    agent.configure(
        "[plugins]\n profile = yes\n\
         [plugin:profile]\n number of threads = 2\n number of charts = 3\n number of dimensions per chart = 4\n \
         seconds to backfill = 120\n",
    );
    let running = agent.start();
    let of = |id: &str, points: &str| {
        agent.json(&format!(
            "/api/v1/data?chart=profile.chart_{id}&format=json&options=unaligned&{points}"
        ))
    };
    wait_for("the past", || {
        let answer = of("101000003", "after=-110&before=-10&points=100");
        let rows = answer["data"].as_array()?;
        let all = |row: &serde_json::Value| {
            let row = row.as_array().unwrap();
            let values = row[1..].iter().map(|value| value.as_f64());
            row.len() == 5 && values.flatten().filter(|v| v.abs() <= 16.0).count() == 4
        };
        (rows.len() >= 99 && rows.iter().all(all)).then_some(())
    });
    let charts = agent.json("/api/v1/charts");
    let made = charts["charts"].as_object().unwrap();
    let made = made.keys().filter(|id| id.starts_with("profile.")).count();
    // the others of each thread are hidden, but they are collected
    assert_eq!(made, 2);
    let conf = agent.get("/netdata.conf").1;
    assert!(conf.contains("seconds to backfill = 120"), "{conf}");
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
#[cfg(target_env = "gnu")]
fn the_allocator_has_a_chart_when_pulse_is_extended() {
    let agent = Agent::new();
    agent.configure("[pulse]\n extended = yes\n glibc mallinfo update every = 2s\n");
    let running = agent.start();
    let chart = wait_for("the chart", || {
        let chart = agent.json("/api/v1/chart?chart=netdata.glibc_mallinfo2");
        chart["dimensions"].is_object().then_some(chart)
    });
    assert_eq!(chart["update_every"], 2);
    assert_eq!(chart["dimensions"].as_object().unwrap().len(), 4);
    wait_for("used memory", || {
        let path = "/api/v1/data?chart=netdata.glibc_mallinfo2&points=1&format=json&after=-4";
        let answer = agent.json(path);
        let row = answer["data"][0].as_array()?.clone();
        (row.get(3)?.as_f64()? > 100_000.0).then_some(())
    });
    assert!(running.stop(Signal::SIGTERM).success());
}

/// The ids of the charts of exporting, once an exporter has sent for a while.
fn charts_of_exporting(pulse: &str) -> BTreeSet<String> {
    let receiver = TcpListener::bind("127.0.0.1:0").unwrap();
    let agent = Agent::new();
    agent.configure(&format!("[plugins]\n netdata pulse = {pulse}\n"));
    let conf = format!(
        "[exporting:global]\n enabled = yes\n[json:mine]\n enabled = yes\n update every = 1\n destination = {}\n",
        receiver.local_addr().unwrap()
    );
    fs::write(agent.at("etc/exporting.conf"), conf).unwrap();
    let running = agent.start();
    let (mut sent, _) = receiver.accept().unwrap();
    sent.set_read_timeout(Some(PATIENCE)).unwrap();
    // two rounds, and the charts of the first are there at the second
    let (mut text, mut buffer) = (Vec::new(), [0; 65536]);
    let lines = |text: &[u8]| {
        let times = String::from_utf8_lossy(text);
        let times = times
            .lines()
            .filter_map(|line| line.split("\"timestamp\":").nth(1));
        times
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    };
    while lines(&text) < 4 {
        let read = sent.read(&mut buffer).unwrap();
        assert!(read > 0);
        text.extend(&buffer[..read]);
    }
    let charts = agent.json("/api/v1/charts");
    let ids = charts["charts"].as_object().unwrap().keys();
    let ids = ids.filter(|id| id.starts_with("netdata.exporting_"));
    let ids = ids.cloned().collect();
    assert!(running.stop(Signal::SIGTERM).success());
    ids
}

#[test]
fn exporters_have_charts_of_their_own_only_with_pulse() {
    let ids = [
        "netdata.exporting_main_thread_cpu",
        "netdata.exporting_mine_metrics",
        "netdata.exporting_mine_bytes",
        "netdata.exporting_mine_ops",
        "netdata.exporting_mine_thread_cpu",
    ];
    assert_eq!(charts_of_exporting("yes"), ids.map(str::to_owned).into());
    assert_eq!(charts_of_exporting("no"), BTreeSet::new());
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
