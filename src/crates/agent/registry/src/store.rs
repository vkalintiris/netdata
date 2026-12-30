// SPDX-License-Identifier: GPL-3.0-or-later
//! The persons, the machines and the URLs that link them, and what a request does to them.
//!
//! URL lists are kept oldest first and shown, and saved, newest first: a person's in the order of use.

use std::collections::HashSet;
use std::sync::Arc;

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
    pub(crate) first: u32,
    pub(crate) last: u32,
    pub(crate) usages: u32,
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

/// Keeps one copy of equal URLs and names: most persons share them.
#[derive(Default)]
struct Strings(HashSet<Arc<str>>);

impl Strings {
    fn get(&mut self, text: &str) -> Arc<str> {
        if let Some(known) = self.0.get(text) {
            return known.clone();
        }
        let text: Arc<str> = text.into();
        self.0.insert(text.clone());
        text
    }

    /// Takes back a string that is no longer needed, and forgets it when nothing else holds it.
    fn release(&mut self, text: Arc<str>) {
        // the two are `text` and the one in the set
        if Arc::strong_count(&text) == 2 {
            self.0.remove(&text);
        }
    }
}

pub(crate) struct PersonUrl {
    /// The name the person's browser knows the machine by.
    pub(crate) name: Arc<str>,
    pub(crate) machine: Uuid,
    pub(crate) seen: Seen,
}

pub(crate) struct Person {
    pub(crate) seen: Seen,
    /// By URL.
    pub(crate) urls: IndexMap<Arc<str>, PersonUrl>,
}

impl Person {
    fn new(seen: Seen) -> Self {
        Self {
            seen,
            urls: IndexMap::new(),
        }
    }

    pub fn knows(&self, machine: &Uuid) -> bool {
        self.urls.values().any(|u| u.machine == *machine)
    }
}

pub(crate) struct Machine {
    pub(crate) seen: Seen,
    /// By URL.
    pub(crate) urls: IndexMap<Arc<str>, Seen>,
}

impl Machine {
    fn new(seen: Seen) -> Self {
        Self {
            seen,
            urls: IndexMap::new(),
        }
    }
}

/// One change, as the log records it.
pub(crate) enum Change {
    /// A browser saw a machine.
    Access { name: String },
    /// A person removed a URL from the list.
    Delete { url: String },
}

pub(crate) struct LogEntry {
    pub(crate) change: Change,
    pub(crate) time: u32,
    pub(crate) person: Uuid,
    pub(crate) machine: Uuid,
    /// Where the browser was.
    pub(crate) url: String,
}

/// How long a name and a URL may be.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) url: usize,
    pub(crate) name: usize,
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
    pub(crate) persons: IndexMap<Uuid, Person>,
    pub(crate) machines: IndexMap<Uuid, Machine>,
    /// Accesses ever recorded.
    pub(crate) usages: u64,
    persons_urls: Size,
    machines_urls: Size,
    /// The URLs and names of all the lists.
    strings: Strings,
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
        self.machines
            .entry(guid)
            .or_insert_with(|| Machine::new(seen))
    }

    /// Adds a URL to a machine unless it has it.
    pub fn add_machine_url(&mut self, machine: Uuid, url: &str, seen: Seen) {
        let m = self
            .machines
            .entry(machine)
            .or_insert_with(|| Machine::new(Seen::new(seen.first)));
        let urls = &mut m.urls;
        if !urls.contains_key(url) {
            urls.insert(self.strings.get(url), seen);
            self.machines_urls.add(machine_url_bytes(url));
        }
    }

    /// Adds a URL to a person unless the person has it.
    pub fn add_person_url(
        &mut self,
        person: Uuid,
        url: &str,
        name: &str,
        machine: Uuid,
        seen: Seen,
    ) {
        let p = self
            .persons
            .entry(person)
            .or_insert_with(|| Person::new(Seen::new(seen.first)));
        let urls = &mut p.urls;
        if !urls.contains_key(url) {
            let (url, name) = (self.strings.get(url), self.strings.get(name));
            self.persons_urls.add(person_url_bytes(&url, &name));
            urls.insert(
                url,
                PersonUrl {
                    name,
                    machine,
                    seen,
                },
            );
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
        match p.urls.get_full_mut(url) {
            Some((at, _, known)) => {
                known.seen.again(when);
                known.machine = machine;
                if *known.name != *name {
                    self.persons_urls.bytes += name.len() as u64;
                    self.persons_urls.bytes -= known.name.len() as u64;
                    let old = std::mem::replace(&mut known.name, self.strings.get(name));
                    self.strings.release(old);
                }
                let last = p.urls.len() - 1;
                p.urls.move_index(at, last);
            }
            None => {
                let mut seen = Seen::new(when);
                seen.usages = 1;
                self.persons_urls.add(person_url_bytes(url, name));
                let (url, name) = (self.strings.get(url), self.strings.get(name));
                p.urls.insert(
                    url,
                    PersonUrl {
                        name,
                        machine,
                        seen,
                    },
                );
            }
        }
    }

    fn link_machine(&mut self, machine: Uuid, url: &str, when: u32) {
        let m = self
            .machines
            .entry(machine)
            .or_insert_with(|| Machine::new(Seen::new(when)));
        m.seen.again(when);
        match m.urls.get_mut(url) {
            Some(known) => known.again(when),
            None => {
                let mut seen = Seen::new(when);
                seen.usages = 1;
                m.urls.insert(self.strings.get(url), seen);
                self.machines_urls.add(machine_url_bytes(url));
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
        if !p.urls.contains_key(url.as_str()) {
            return Err("URL not found for person");
        }
        let (removed_url, removed) = p
            .urls
            .shift_remove_entry(delete_url.as_str())
            .ok_or("URL to delete not found for person")?;
        self.persons_urls.urls -= 1;
        self.persons_urls.bytes -= person_url_bytes(&removed_url, &removed.name) as u64;
        self.strings.release(removed_url);
        self.strings.release(removed.name);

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
        let known = person.urls.values().rev().find(|u| u.machine == machine)?;
        Some((self.machines.get(&machine)?, &known.name))
    }
}

/// The statistics count the strings of every entry, shared or not.
fn person_url_bytes(url: &str, name: &str) -> usize {
    size_of::<(Arc<str>, PersonUrl)>() + url.len() + name.len()
}

fn machine_url_bytes(url: &str) -> usize {
    size_of::<(Arc<str>, Seen)>() + url.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits { url: 100, name: 20 };

    fn strings(store: &Store) -> Vec<&str> {
        let mut all: Vec<&str> = store.strings.0.iter().map(|s| &**s).collect();
        all.sort_unstable();
        all
    }

    #[test]
    fn equal_strings_are_one_and_unused_ones_are_forgotten() {
        let mut store = Store::default();
        let machine = [1; 16];
        let one = store
            .access(None, machine, "http://a", "n", 1, LIMITS)
            .person;
        let two = store
            .access(None, machine, "http://a", "n", 2, LIMITS)
            .person;

        let entry = |store: &Store, person: Uuid| {
            let (url, u) = store.persons[&person].urls.first().expect("one URL");
            (url.clone(), u.name.clone())
        };
        let (a, b) = (entry(&store, one), entry(&store, two));
        assert!(Arc::ptr_eq(&a.0, &b.0) && Arc::ptr_eq(&a.1, &b.1));
        assert!(Arc::ptr_eq(
            &a.0,
            store.machines[&machine]
                .urls
                .keys()
                .next()
                .expect("one URL")
        ));
        drop((a, b));

        store.access(Some(one), machine, "http://a", "other", 3, LIMITS);
        assert_eq!(strings(&store), ["http://a", "n", "other"]);
        store.access(Some(two), machine, "http://a", "other", 4, LIMITS);
        assert_eq!(strings(&store), ["http://a", "other"]);

        // a name that equals its URL
        store.access(Some(one), machine, "http://b", "http://b", 5, LIMITS);
        assert!(
            store
                .delete(one, machine, "http://a", "http://b", LIMITS)
                .is_ok()
        );
        // the machine still has the URL
        assert_eq!(strings(&store), ["http://a", "http://b", "other"]);
        store.access(Some(one), machine, "http://a", "http://c", 6, LIMITS);
        store.access(Some(two), machine, "http://a", "http://c", 7, LIMITS);
        assert_eq!(strings(&store), ["http://a", "http://b", "http://c"]);
    }
}
