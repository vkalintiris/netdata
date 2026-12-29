// SPDX-License-Identifier: GPL-3.0-or-later
//! The persons, the machines and the URLs that link them, and what a request does to them.
//!
//! URL lists are kept oldest first and shown, and saved, newest first: a person's in the order of use.

use indexmap::IndexMap;
use nd_text::uuid::Uuid;

use crate::Statistics;

/// The person that stands for a browser whose cookie support is being checked
/// (`REGISTRY_VERIFY_COOKIES_GUID`).
pub(crate) const COOKIE_CHECK_PERSON: Uuid = [
    0x11, 0x11, 0x11, 0x11, 0x22, 0x22, 0x33, 0x33, 0x44, 0x44, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55,
];

/// Makes a name or a URL fit for the tab separated files (`registry_fix_string()`): trimmed, every white
/// space a space, at most `max` bytes.
pub(crate) fn clean(value: &str, max: usize) -> String {
    // the vertical tab is white space to C
    let blank = |c: char| c.is_ascii_whitespace() || c == '\u{b}';
    let mut out: String = value
        .trim_matches(blank)
        .chars()
        .map(|c| if blank(c) { ' ' } else { c })
        .collect();
    if out.len() > max {
        out.truncate(out.floor_char_boundary(max));
        out.truncate(out.trim_end_matches(' ').len());
    }
    out
}

/// When something was first and last seen, and how often.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    pub first: u32,
    pub last: u32,
    pub usages: u32,
}

impl Seen {
    pub fn new(when: u32) -> Self {
        Self {
            first: when,
            last: when,
            usages: 0,
        }
    }

    fn again(&mut self, when: u32) {
        self.usages = self.usages.wrapping_add(1);
        self.last = self.last.max(when);
    }
}

pub(crate) struct PersonUrl {
    pub url: String,
    /// The name the person's browser knows the machine by.
    pub name: String,
    pub machine: Uuid,
    pub seen: Seen,
}

pub(crate) struct MachineUrl {
    pub url: String,
    pub seen: Seen,
}

pub(crate) struct Person {
    pub seen: Seen,
    pub urls: Vec<PersonUrl>,
}

impl Person {
    fn new(seen: Seen) -> Self {
        Self {
            seen,
            urls: Vec::new(),
        }
    }

    pub fn knows(&self, machine: &Uuid) -> bool {
        self.urls.iter().any(|u| u.machine == *machine)
    }
}

pub(crate) struct Machine {
    pub seen: Seen,
    pub urls: Vec<MachineUrl>,
}

/// One change, as the log records it.
pub(crate) enum Change {
    /// A browser saw a machine.
    Access { name: String },
    /// A person removed a URL from the list.
    Delete { url: String },
}

pub(crate) struct LogEntry {
    pub change: Change,
    pub time: u32,
    pub person: Uuid,
    pub machine: Uuid,
    /// Where the browser was.
    pub url: String,
}

/// How long a name and a URL may be.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub url: usize,
    pub name: usize,
}

/// How many entries the URL lists of one side hold, and the memory they take.
#[derive(Default, Clone, Copy)]
struct Size {
    urls: u64,
    bytes: u64,
}

impl Size {
    fn add(&mut self, bytes: usize) {
        self.urls += 1;
        self.bytes += bytes as u64;
    }
}

/// Persons and machines in the order they appeared, which is the order they are saved in.
#[derive(Default)]
pub(crate) struct Store {
    pub persons: IndexMap<Uuid, Person>,
    pub machines: IndexMap<Uuid, Machine>,
    /// Accesses ever recorded.
    pub usages: u64,
    persons_urls: Size,
    machines_urls: Size,
}

impl Store {
    pub fn statistics(&self) -> Statistics {
        Statistics {
            sessions: self.usages,
            persons: self.persons.len() as u64,
            machines: self.machines.len() as u64,
            persons_urls: self.persons_urls.urls,
            machines_urls: self.machines_urls.urls,
            persons_bytes: (self.persons.len() * size_of::<(Uuid, Person)>()) as u64,
            machines_bytes: (self.machines.len() * size_of::<(Uuid, Machine)>()) as u64,
            persons_urls_bytes: self.persons_urls.bytes,
            machines_urls_bytes: self.machines_urls.bytes,
        }
    }

    pub fn person(&mut self, guid: Uuid, seen: Seen) -> &mut Person {
        self.persons
            .entry(guid)
            .or_insert_with(|| Person::new(seen))
    }

    pub fn machine(&mut self, guid: Uuid, seen: Seen) -> &mut Machine {
        self.machines.entry(guid).or_insert_with(|| Machine {
            seen,
            urls: Vec::new(),
        })
    }

    /// Adds a URL to a machine unless it has it.
    pub fn add_machine_url(&mut self, machine: Uuid, url: &str, seen: Seen) {
        let urls = &mut self.machine(machine, Seen::new(seen.first)).urls;
        if urls.iter().all(|u| u.url != url) {
            urls.push(MachineUrl {
                url: url.to_string(),
                seen,
            });
            self.machines_urls.add(size_of::<MachineUrl>() + url.len());
        }
    }

    /// Adds a URL to a person unless the person has it.
    pub fn add_person_url(&mut self, person: Uuid, url: PersonUrl) {
        let urls = &mut self.person(person, Seen::new(url.seen.first)).urls;
        if urls.iter().all(|u| u.url != url.url) {
            let bytes = person_url_bytes(&url);
            urls.push(url);
            self.persons_urls.add(bytes);
        }
    }

    /// Puts the URL lists, just read newest first, back in order.
    pub fn loaded(&mut self) {
        self.persons.values_mut().for_each(|p| p.urls.reverse());
        self.machines.values_mut().for_each(|m| m.urls.reverse());
    }

    /// Records that `person` saw `machine` at `url` (`registry_request_access()`). Without a known person
    /// GUID a new person is made.
    pub fn access(
        &mut self,
        person: Option<Uuid>,
        machine: Uuid,
        url: &str,
        name: &str,
        when: u32,
        limits: Limits,
    ) -> LogEntry {
        let checking_cookies = person == Some(COOKIE_CHECK_PERSON);
        let person = match person {
            Some(p) if checking_cookies || self.persons.contains_key(&p) => p,
            _ => self.new_person_guid(),
        };
        let name = clean(name, limits.name);
        let url = clean(url, limits.url);

        // the cookie check leaves no URL behind in the person
        if !checking_cookies {
            self.link_person(person, machine, &url, &name, when);
        }
        self.link_machine(machine, &url, when);
        self.usages += 1;

        LogEntry {
            time: self.person(person, Seen::new(when)).seen.last,
            change: Change::Access { name },
            person,
            machine,
            url,
        }
    }

    fn new_person_guid(&self) -> Uuid {
        loop {
            let guid = ::uuid::Uuid::new_v4().into_bytes();
            if !self.persons.contains_key(&guid) {
                return guid;
            }
        }
    }

    fn link_person(&mut self, person: Uuid, machine: Uuid, url: &str, name: &str, when: u32) {
        let p = self
            .persons
            .entry(person)
            .or_insert_with(|| Person::new(Seen::new(when)));
        p.seen.again(when);
        // the URL seen last goes to the end of the list
        let entry = match p.urls.iter().position(|u| u.url == url) {
            Some(at) => {
                let mut known = p.urls.remove(at);
                known.seen.again(when);
                known.machine = machine;
                self.persons_urls.bytes += name.len() as u64;
                self.persons_urls.bytes -= known.name.len() as u64;
                known.name = name.to_string();
                known
            }
            None => {
                let mut seen = Seen::new(when);
                seen.usages = 1;
                let entry = PersonUrl {
                    url: url.to_string(),
                    name: name.to_string(),
                    machine,
                    seen,
                };
                self.persons_urls.add(person_url_bytes(&entry));
                entry
            }
        };
        p.urls.push(entry);
    }

    fn link_machine(&mut self, machine: Uuid, url: &str, when: u32) {
        let m = self.machine(machine, Seen::new(when));
        m.seen.again(when);
        match m.urls.iter_mut().find(|u| u.url == url) {
            Some(known) => known.seen.again(when),
            None => {
                let mut seen = Seen::new(when);
                seen.usages = 1;
                self.add_machine_url(machine, url, seen);
            }
        }
    }

    /// Removes `delete_url` from a person who is known at `url` (`registry_request_delete()`). The error
    /// says why not.
    pub fn delete(
        &mut self,
        person: Uuid,
        machine: Uuid,
        url: &str,
        delete_url: &str,
        limits: Limits,
    ) -> Result<LogEntry, &'static str> {
        let url = clean(url, limits.url);
        let delete_url = clean(delete_url, limits.url);
        if !self.machines.contains_key(&machine) {
            return Err("machine not found");
        }
        let p = self.persons.get_mut(&person).ok_or("person not found")?;
        if p.urls.iter().all(|u| u.url != url) {
            return Err("URL not found for person");
        }
        let at = p.urls.iter().position(|u| u.url == delete_url);
        let removed = p
            .urls
            .remove(at.ok_or("URL to delete not found for person")?);
        self.persons_urls.urls -= 1;
        self.persons_urls.bytes -= person_url_bytes(&removed) as u64;

        Ok(LogEntry {
            change: Change::Delete { url: delete_url },
            time: p.seen.last,
            person,
            machine,
            url,
        })
    }

    /// The machine a person asks about, and the name the person knows it by
    /// (`registry_request_machine()`). `None` unless the person has been to it.
    pub fn search(&self, person: Uuid, machine: Uuid) -> Option<(&Machine, &str)> {
        let person = self.persons.get(&person)?;
        // the name of where the person saw it last
        let known = person.urls.iter().rev().find(|u| u.machine == machine)?;
        Some((self.machines.get(&machine)?, &known.name))
    }
}

fn person_url_bytes(u: &PersonUrl) -> usize {
    size_of::<PersonUrl>() + u.url.len() + u.name.len()
}
