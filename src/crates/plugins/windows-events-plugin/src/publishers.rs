// SPDX-License-Identifier: GPL-3.0-or-later
//! The names that publishers have for the numbers of their events.
//!
//! An event has numbers for its level, task, opcode and keywords. Some have the same name everywhere, and the others are in
//! the files of the publisher. To open those takes milliseconds, so the names are remembered for all queries.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use crate::event_log::{Event, Guid, NameKind, Names};

/// Then names are read again, as the program may be installed or updated.
const KEPT: Duration = Duration::from_secs(3600);
const MOST: usize = 10_000;

const LEVELS: &[(u8, &str)] = &[
    (0, "None"),
    (1, "Critical"),
    (2, "Error"),
    (3, "Warning"),
    (4, "Information"),
    (5, "Verbose"),
];
const OPCODES: &[(u8, &str)] = &[
    (0, "Info"),
    (1, "Start"),
    (2, "Stop"),
    (3, "DC Start"),
    (4, "DC Stop"),
    (5, "Extension"),
    (6, "Reply"),
    (7, "Resume"),
    (8, "Suspend"),
    (9, "Send"),
    (240, "Receive"),
];
/// The upper 16 bits belong to Windows. Those that are not here say nothing to users.
const KEYWORDS: &[(u64, &str)] = &[
    (0x80 << 48, "Event Log Classic"),
    (0x40 << 48, "Correlation Hint"),
    (0x20 << 48, "Audit Success"),
    (0x10 << 48, "Audit Failure"),
    (0x08 << 48, "SQM (Software Quality Metrics)"),
    (0x04 << 48, "WDI Diagnostics"),
    (0x02 << 48, "WDI Context"),
    (0x01 << 48, "Response Time"),
];
const KEYWORDS_OF_PUBLISHERS: u64 = (1 << 48) - 1;

fn known(names: &[(u8, &str)], number: u8) -> Option<String> {
    let found = names.iter().find(|(one, _)| *one == number);
    found.map(|(_, name)| (*name).to_owned())
}

/// By name and id: classic ones have no id, and some share a name.
type Key = (String, Option<Guid>);

/// What is known of all publishers.
#[derive(Default)]
pub struct Publishers(Mutex<HashMap<Key, (Instant, Arc<Publisher>)>>);

impl Publishers {
    /// The publisher of an event. `names` reads its files; it gives `None` when there are none.
    pub fn of(&self, event: &Event, names: impl FnOnce() -> Option<Names>) -> Arc<Publisher> {
        let key = (event.provider.clone(), event.provider_id);
        if let Some((at, publisher)) = self.lock().get(&key)
            && at.elapsed() < KEPT
        {
            return publisher.clone();
        }
        // another query may do the same meanwhile, which does no harm
        let publisher = Arc::new(Publisher::new(event, names()));
        let mut all = self.lock();
        if all.len() >= MOST {
            all.clear();
        }
        all.insert(key, (Instant::now(), publisher.clone()));
        publisher
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Key, (Instant, Arc<Publisher>)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What is known of one publisher.
pub struct Publisher {
    /// The interface by which it writes.
    pub api: &'static str,
    names: Names,
    /// The names that were asked for already.
    found: Mutex<HashMap<(NameKind, u64), Arc<str>>>,
}

impl Publisher {
    fn new(event: &Event, names: Option<Names>) -> Self {
        let api = match (event.provider_id, &names) {
            _ if event.provider.is_empty() => "Unknown",
            (None, _) => "Windows Event Log",
            (Some(_), Some(names)) if !names.has_files => "TraceLogging",
            (Some(_), _) => "Event Tracing for Windows",
        };
        let mut names = names.unwrap_or_default();
        // Numbers that no event can have are a sign of a list of another kind, as opcodes together with their tasks.
        // The system understands them.
        for (list, largest) in [
            (&mut names.levels, u64::from(u8::MAX)),
            (&mut names.tasks, u64::from(u16::MAX)),
            (&mut names.opcodes, u64::from(u8::MAX)),
        ] {
            if list.iter().any(|(number, _)| *number > largest) {
                list.clear();
            }
        }
        Self {
            api,
            names,
            found: Mutex::default(),
        }
    }

    /// The name of a number of an event; `ask` asks the system.
    pub fn name(
        &self,
        event: &Event,
        kind: NameKind,
        ask: impl FnOnce() -> Option<String>,
    ) -> Arc<str> {
        static NONE: LazyLock<Arc<str>> = LazyLock::new(|| "None".into());
        let number = match kind {
            NameKind::Level => event.level.into(),
            NameKind::Task => event.task.into(),
            // an opcode of a publisher can mean something else in each task
            NameKind::Opcode => u64::from(event.task) << 8 | u64::from(event.opcode),
            NameKind::Keywords => event.keywords,
        };
        if number == 0 && kind != NameKind::Opcode {
            return NONE.clone();
        }
        let lock = || self.found.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(name) = lock().get(&(kind, number)) {
            return name.clone();
        }
        let names = &self.names;
        let name = match kind {
            NameKind::Level => known(LEVELS, event.level)
                .or_else(|| of_publisher(&names.levels, event.level, ask))
                .unwrap_or_else(|| format!("Level {}", event.level)),
            NameKind::Task => of_publisher(&names.tasks, event.task, ask)
                .unwrap_or_else(|| format!("Task {}", event.task)),
            NameKind::Opcode => known(OPCODES, event.opcode)
                .or_else(|| of_publisher(&names.opcodes, event.opcode, ask))
                .unwrap_or_else(|| format!("Opcode {}", event.opcode)),
            NameKind::Keywords => self.keywords(event.keywords, ask),
        };
        let name: Arc<str> = name.into();
        let mut found = lock();
        if found.len() >= MOST {
            found.clear();
        }
        found.insert((kind, number), name.clone());
        name
    }

    /// The names of all bits that have one.
    fn keywords(&self, value: u64, ask: impl FnOnce() -> Option<String>) -> String {
        let of_windows = KEYWORDS.iter().filter(|(bits, _)| value & bits != 0);
        let mut found: Vec<&str> = of_windows.map(|(_, name)| *name).collect();
        let mut left = value & KEYWORDS_OF_PUBLISHERS;
        if left == 0 && found.is_empty() {
            return "None".to_owned();
        }
        for (bits, name) in &self.names.keywords {
            if *bits != 0 && left & bits == *bits && !name.is_empty() {
                left &= !bits;
                found.push(name);
            }
        }
        if found.is_empty() {
            // the system names only one of them
            return ask()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("Keywords 0x{value:X}"));
        }
        found.join(", ")
    }
}

/// The name in the files of a publisher, or what the system makes of them.
fn of_publisher(
    names: &[(u64, String)],
    number: impl Into<u64>,
    ask: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let number = number.into();
    let found = names.iter().find(|(one, _)| *one == number);
    let found = found.map(|(_, name)| name.clone());
    let is_name = |name: &String| !name.is_empty();
    found.filter(is_name).or_else(|| ask().filter(is_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use NameKind::*;

    fn event() -> Event {
        Event {
            provider: "Test".into(),
            provider_id: Some(Guid(1, 2, 3, [4; 8])),
            ..Event::default()
        }
    }

    fn names() -> Names {
        let names = |all: &[(u64, &str)]| all.iter().map(|(n, s)| (*n, (*s).into())).collect();
        Names {
            levels: names(&[(4, "not used"), (16, "Loud")]),
            tasks: names(&[(1, "Logon"), (2, "")]),
            opcodes: names(&[(0x0001_000b, "with its task")]),
            keywords: names(&[(0x3, "Both"), (0x1, "First"), (0x4, "Third")]),
            has_files: true,
        }
    }

    #[test]
    fn numbers_have_the_names_of_windows_then_of_the_publisher() {
        let publisher = Publisher::new(&event(), Some(names()));
        let name = |kind, level, task, opcode| {
            let event = Event {
                level,
                task,
                opcode,
                ..event()
            };
            publisher.name(&event, kind, || None).to_string()
        };
        assert_eq!(name(Level, 0, 0, 0), "None");
        assert_eq!(name(Level, 4, 0, 0), "Information");
        assert_eq!(name(Level, 16, 0, 0), "Loud");
        assert_eq!(name(Level, 17, 0, 0), "Level 17");
        assert_eq!(name(Task, 0, 0, 0), "None");
        assert_eq!(name(Task, 0, 1, 0), "Logon");
        assert_eq!(name(Task, 0, 2, 0), "Task 2");
        assert_eq!(name(Opcode, 0, 0, 0), "Info");
        assert_eq!(name(Opcode, 0, 0, 240), "Receive");
        assert_eq!(name(Opcode, 0, 1, 11), "Opcode 11");
    }

    #[test]
    fn keywords_are_a_list() {
        let publisher = Publisher::new(&event(), Some(names()));
        let name = |keywords| {
            let event = Event {
                keywords,
                ..event()
            };
            publisher.name(&event, Keywords, || None).to_string()
        };
        assert_eq!(name(0), "None");
        assert_eq!(name(0x8000_0000_0000_0000), "None");
        assert_eq!(name(0x8020_0000_0000_0000), "Audit Success");
        assert_eq!(name(0x0080_0000_0000_0001), "Event Log Classic, First");
        assert_eq!(name(0x7), "Both, Third");
        assert_eq!(name(0x8000_0000_0000_00a0), "Keywords 0x80000000000000A0");
    }

    #[test]
    fn the_system_is_asked_once_and_for_each_task() {
        let publisher = Publisher::new(&event(), None);
        let asked = std::cell::Cell::new(0);
        let name = |task| {
            let event = Event {
                opcode: 11,
                task,
                ..event()
            };
            let ask = || {
                asked.set(asked.get() + 1);
                Some(format!("of {task}"))
            };
            publisher.name(&event, Opcode, ask).to_string()
        };
        assert_eq!([name(1), name(1), name(2)], ["of 1", "of 1", "of 2"]);
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn publishers_with_one_name_are_two_when_their_ids_differ() {
        let publishers = Publishers::default();
        let classic = Event {
            provider_id: None,
            ..event()
        };
        let without_files = || {
            Some(Names {
                has_files: false,
                ..names()
            })
        };
        assert_eq!(publishers.of(&classic, || None).api, "Windows Event Log");
        assert_eq!(publishers.of(&event(), without_files).api, "TraceLogging");
        let again = publishers.of(&event(), || panic!("it is known"));
        assert_eq!(again.api, "TraceLogging");
        let gone = Publisher::new(&event(), None);
        assert_eq!(gone.api, "Event Tracing for Windows");
        assert_eq!(Publisher::new(&Event::default(), None).api, "Unknown");
    }
}
