// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

const MANIFEST: &str = include_str!("../../event-log/wevt_netdata_manifest.xml");
const MESSAGES: &str = include_str!("../../event-log/wevt_netdata.mc");

const ALL_MESSAGES: [(Message, &str); 11] = [
    (Message::Plain, "MESSAGE_ONLY"),
    (Message::WithError, "MESSAGE_ERRNO"),
    (Message::Request, "REQUEST_ONLY"),
    (Message::Alert, "ALERT_TRANSITION"),
    (Message::Access, "ACCESS"),
    (Message::AccessForwarded, "ACCESS_FORWARDER"),
    (Message::AccessOfUser, "ACCESS_USER"),
    (Message::AccessForwardedOfUser, "ACCESS_FORWARDER_USER"),
    (Message::AccessNote, "ACCESS_MESSAGE"),
    (Message::AccessNoteWithRequest, "ACCESS_MESSAGE_REQUEST"),
    (Message::AccessNoteOfUser, "ACCESS_MESSAGE_USER"),
];

/// By number: the name in symbols, the level in the manifest, the severity of the message.
const PRIORITIES: [(&str, &str, &str); 8] = [
    ("EMERG", "win:Critical", "Error"),
    ("ALERT", "win:Critical", "Error"),
    ("CRIT", "win:Critical", "Error"),
    ("ERR", "win:Error", "Error"),
    ("WARN", "win:Warning", "Warning"),
    ("NOTICE", "win:Informational", "Informational"),
    ("INFO", "win:Informational", "Informational"),
    ("DEBUG", "win:Verbose", "Informational"),
];

/// The values of an attribute of all elements with a name, in their order.
fn attributes(element: &str, attribute: &str) -> Vec<&'static str> {
    let (element, attribute) = (format!("<{element} "), format!("{attribute}=\""));
    let elements = MANIFEST.split(element.as_str()).skip(1);
    elements
        .map(|text| text.split_once(attribute.as_str()).unwrap().1)
        .map(|text| text.split_once('"').unwrap().0)
        .collect()
}

/// An event that there can be.
struct Possible {
    id: u16,
    source: Source,
    priority: usize,
    message: &'static str,
}

impl Possible {
    fn channel(&self) -> &'static str {
        let mut channels = CHANNELS.iter();
        channels.find(|(s, _)| *s == self.source).unwrap().1
    }

    fn symbol(&self) -> String {
        let source = self.channel().to_uppercase();
        format!("{source}_{}_{}", PRIORITIES[self.priority].0, self.message)
    }
}

fn all_events() -> Vec<Possible> {
    let mut all = Vec::new();
    for source in Source::ALL {
        for priority in 0..8 {
            for (message, name) in ALL_MESSAGES {
                all.push(Possible {
                    id: number(source, Priority::from_number(priority), message),
                    source,
                    priority: priority as usize,
                    message: name,
                });
            }
        }
    }
    all.sort_unstable_by_key(|event| event.id);
    all
}

#[test]
fn the_publisher_and_its_channels_are_those_of_the_manifest() {
    assert_eq!(attributes("provider", "name"), ["Netdata"]);
    assert_eq!(attributes("provider", "guid"), [publisher_id()]);
    let names = CHANNELS.map(|(_, name)| format!("Netdata/{name}"));
    assert_eq!(attributes("channel", "name"), names);
    // no number and no keyword is given there, so the compiler gives them
    let channels = MANIFEST.split_once("<channels>").unwrap().1;
    let channels = channels.split_once("</channels>").unwrap().0;
    assert!(!channels.contains("value=") && !MANIFEST.contains("keywords"));
    assert_eq!(channel(Source::Daemon), (16, 0x8000_0000_0000_0000));
    assert_eq!(channel(Source::Aclk), (20, 0x0800_0000_0000_0000));
}

#[test]
fn the_fields_are_those_of_the_manifest() {
    assert_eq!(attributes("data", "name"), FIELDS.map(|(name, _)| name));
    let types = attributes("data", "inType");
    assert!(types.iter().all(|t| *t == "win:UnicodeString"));
}

#[test]
fn the_events_are_those_of_the_manifest() {
    let events = all_events();
    let same = |attribute, expected: &dyn Fn(&Possible) -> String| {
        let expected: Vec<String> = events.iter().map(expected).collect();
        assert_eq!(attributes("event", attribute), expected, "{attribute}");
    };
    same("value", &|event| format!("0x{:x}", event.id));
    same("symbol", &|event| format!("ED_{}", event.symbol()));
    same("channel", &|event| format!("Netdata/{}", event.channel()));
    same("message", &|event| {
        format!("$(string.msg.MAN_{})", event.message)
    });
    // the numbers of these three are in winmeta.xml of Microsoft: 0, 0, and 1 to 5
    same("task", &|_| "win:None".to_owned());
    same("opcode", &|_| "win:Info".to_owned());
    same("level", &|event| {
        let level = level(Priority::from_number(event.priority as u64));
        let names = ["Critical", "Error", "Warning", "Informational", "Verbose"];
        format!("win:{}", names[usize::from(level) - 1])
    });
    same("level", &|event| PRIORITIES[event.priority].1.to_owned());
}

#[test]
fn the_messages_are_those_of_the_manifest() {
    let mut messages = MESSAGES.split("MessageId=0x").skip(1);
    for event in all_events() {
        let text = MANIFEST.split_once(&format!("\"msg.MAN_{}\" value=\"", event.message));
        let text = text.unwrap().1.split_once("\"/>").unwrap().0;
        let expected = format!(
            "{:x}\nSeverity={}\nFacility=Netdata\nSymbolicName=MC_{}\nLanguage=English\n{text}.\n\n",
            event.id,
            PRIORITIES[event.priority].2,
            event.symbol()
        );
        assert_eq!(messages.next(), Some(expected.as_str()));
    }
    assert_eq!(messages.next(), None);
}

fn record(fields: &[(Field, &str)]) -> Record {
    let mut record = Record::default();
    for (field, value) in fields {
        record.text(*field, *value);
    }
    record
}

#[test]
fn the_message_shows_what_is_there() {
    use Field::{Code, Errno, Msg, Permissions, Request, Role, SrcForwardedFor, User};
    let of = |source, fields: &[(Field, &str)]| Message::of(source, &record(fields));
    assert_eq!(of(Source::Daemon, &[(Msg, "x")]), Message::Plain);
    assert_eq!(
        of(Source::Aclk, &[(Msg, "x"), (Errno, "5")]),
        Message::WithError
    );
    assert_eq!(of(Source::Health, &[(Msg, "x")]), Message::Alert);

    let access = |fields: &[(Field, &str)]| of(Source::Access, fields);
    assert_eq!(access(&[(Request, "/")]), Message::Request);
    let nobody = [(Role, "none"), (Permissions, "0x0")];
    let by_nobody = |more: &[(Field, &str)]| access(&[&nobody, more].concat());
    let (code, forwarded) = ((Code, "200"), (SrcForwardedFor, "a"));
    assert_eq!(by_nobody(&[code]), Message::Access);
    assert_eq!(by_nobody(&[code, (User, "u")]), Message::AccessOfUser);
    assert_eq!(by_nobody(&[code, forwarded]), Message::AccessForwarded);
    assert_eq!(
        access(&[code, forwarded, (Role, "admin")]),
        Message::AccessForwardedOfUser
    );
    let (note, request) = ((Msg, "m"), (Request, "/"));
    assert_eq!(by_nobody(&[note]), Message::AccessNote);
    assert_eq!(by_nobody(&[note, request]), Message::AccessNoteWithRequest);
    assert_eq!(
        access(&[note, request, (Permissions, "0x1")]),
        Message::AccessNoteOfUser
    );
}

#[test]
fn a_line_as_an_event() {
    let mut line = record(&[
        (Field::Comm, "netdata"),
        (Field::Source, "collector"),
        (Field::Msg, "100%2 é\0x"),
        (Field::Request, &"r".repeat(20_000)),
        (Field::Instance, &"i".repeat(3000)),
        (Field::Context, &"c".repeat(300)),
        // the last unit that fits is the first half of a character
        (Field::Node, &format!("{}\u{1F600}", "n".repeat(254))),
        (Field::User, &format!("{}%1", "u".repeat(254))),
    ]);
    line.number(Field::Level, 4);
    line.number(Field::CodeLine, 7);
    let event = Event::new(Source::Collector, &line);
    assert_eq!((event.id, event.level, event.channel), (0x3401, 3, 17));
    assert_eq!(event.keyword, 0x4000_0000_0000_0000);

    let fields: Vec<String> = event
        .fields()
        .map(|field| {
            let (end, text) = field.split_last().unwrap();
            assert_eq!(*end, 0);
            assert!(!text.contains(&0));
            String::from_utf16(text).unwrap()
        })
        .collect();
    assert_eq!(fields.len(), 65);
    let get = |name: &str| {
        let place = FIELDS.iter().position(|(n, _)| *n == name).unwrap();
        fields[place].as_str()
    };
    assert_eq!(get("Program"), "netdata");
    assert_eq!(get("Level"), "warning");
    assert_eq!(get("CodeLine"), "7");
    assert_eq!(get("Message"), "100℅2 é\u{FFFD}x");
    assert_eq!(get("Timestamp"), "");
    assert_eq!(get("Request").len(), 16383);
    assert_eq!(get("Instance").len(), 2047);
    assert_eq!(get("Context").len(), 255);
    assert_eq!(get("Node"), "n".repeat(254));
    assert_eq!(get("UserName"), format!("{}%", "u".repeat(254)));
}

#[test]
fn fields_of_the_journal_make_the_event_of_their_source() {
    let of = |fields: &[(&str, &str)]| Event::of_journal_fields(fields.iter().copied(), 1);
    let text = |event: &Event| -> Vec<String> {
        let decode = |f: &[u16]| String::from_utf16_lossy(f.strip_suffix(&[0]).unwrap_or(f));
        event.fields().map(decode).collect()
    };

    let alert = of(&[
        ("ND_LOG_SOURCE", "health"),
        ("PRIORITY", "4"),
        ("SYSLOG_IDENTIFIER", "alarm-notify.sh"),
        ("ND_ALERT_NAME", "disk_full"),
        ("NO_SUCH_FIELD", "x"),
        ("MESSAGE", "sent"),
    ]);
    let plain = of(&[("MESSAGE", "sent")]);
    let mut expected = Record::default();
    expected.number(Field::Time, 1);
    expected.text(Field::Source, "health");
    expected.number(Field::Level, 4);
    expected.text(Field::Comm, "alarm-notify.sh");
    expected.text(Field::Alert, "disk_full");
    expected.text(Field::Msg, "sent");
    assert_eq!(alert, Event::new(Source::Health, &expected));
    assert!(!text(&alert).contains(&"x".to_owned()));
    assert_eq!(plain.channel, channel(Source::Collector).0);
    assert_eq!(plain.level, level(Priority::Info));
}
