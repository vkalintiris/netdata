// SPDX-License-Identifier: GPL-3.0-or-later
//! The API and the file of the silencers. The answers are those that the Agent gave when this was C.

use netdata_health_engine::silencers::{Silence, Silencers, Subject};

fn read(text: &str) -> Silencers {
    Silencers::from_json(text.as_bytes()).expect("JSON")
}

fn run(silencers: &mut Silencers, query: &str) -> String {
    String::from_utf8(silencers.run(query.as_bytes()).text).expect("UTF-8")
}

fn written(silencers: &Silencers) -> String {
    String::from_utf8(silencers.to_json()).expect("UTF-8")
}

fn subject(alert: &str) -> Subject<'_> {
    Subject {
        alert: alert.as_bytes(),
        chart: b"system.load",
        context: b"",
        host: b"node",
    }
}

#[test]
fn the_file_reads_as_it_was_written() {
    let mut silencers = Silencers::default();
    run(
        &mut silencers,
        "alarm=a \"b\" \\c<é>&hosts=node*&cmd=SILENCE",
    );
    run(&mut silencers, "chart=x\ty&context=!disk.* *");
    let file = written(&silencers);
    let expected = r#"{
    "all":false,
    "type":"SILENCE",
    "silencers":[{
            "chart":"x\ty",
            "context":"!disk.* *"
        },{
            "alarm":"a \"b\" \\c<é>",
            "hosts":"node*"
        }]
}
"#;
    assert_eq!(file, expected);
    // the newest is the last after a restart
    let again = read(&written(&read(&file)));
    assert_eq!(written(&again), expected);
}

#[test]
fn files_that_people_wrote() {
    // any object in a list is a selector, `template` is no pattern, and a flag counts wherever it is
    let silencers = read(
        r#"{"type":"DISABLE","type":"SILENCE","x":[[{"ALARM":"a","on":true}],5,{"template":"t","z":{"type":"DISABLE"}}],"o":{"all":false}}"#,
    );
    assert_eq!(
        written(&silencers),
        "{\n    \"all\":true,\n    \"type\":\"DISABLE\",\n    \"silencers\":[{\n            \"alarm\":\"a\"\n        },{\n        }]\n}\n"
    );
    assert!(Silencers::from_json(br#"{"all":true"#).is_none());
    assert_eq!(read("[true]").kind, Silence::None);
}

#[test]
fn commands() {
    let mut silencers = Silencers::default();
    assert_eq!(
        run(&mut silencers, "cmd=SILENCE"),
        "Alarm notifications silenced for alarms matching the selectors\n\
         WARNING: SILENCE or DISABLE command is ineffective without defining any alarm selectors.\n"
    );
    assert_eq!(
        run(&mut silencers, "cmd=RESET&&==alarm==a&alarm=&x=1&cmd=OTHER"),
        "All health checks and notifications are enabled\nAlarm selector added\n\
         WARNING: Added alarm selector to silence/disable alarms without a SILENCE or DISABLE command.\n"
    );
    assert!(silencers.selectors[0].alerts.is_some());
    assert_eq!(silencers.silence(subject("=a")), Silence::None);
    run(&mut silencers, "cmd=DISABLE");
    assert_eq!(silencers.silence(subject("=a")), Silence::Alerts);
    assert_eq!(silencers.silence(subject("a")), Silence::None);

    assert!(!silencers.disable_all());
    assert_eq!(
        run(&mut silencers, "cmd=DISABLE ALL"),
        "All health checks are disabled\n"
    );
    assert!(silencers.disable_all());
    assert_eq!(silencers.silence(subject("a")), Silence::Alerts);

    // a selector that comes with LIST is added, but the file is not written
    let answer = silencers.run(b"cmd=LIST&alarm=b");
    assert!(answer.is_json && !answer.is_change);
    assert!(answer.text.ends_with(b"]\n}\nAlarm selector added\n"));
    assert_eq!(silencers.selectors.len(), 2);

    // a pattern without words is for all
    run(&mut silencers, "cmd=RESET");
    run(&mut silencers, "cmd=SILENCE&context=x&alarm=a");
    assert_eq!(silencers.silence(subject("a")), Silence::None);
    let any = read(r#"{"type":"SILENCE","silencers":[{"context":""}]}"#);
    assert_eq!(any.silence(subject("a")), Silence::Notifications);
}
