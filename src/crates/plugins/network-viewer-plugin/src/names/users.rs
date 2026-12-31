// SPDX-License-Identifier: GPL-3.0-or-later
//! Names for the numbers of users.
//!
//! The system may ask a server for them, which takes as long as it takes. So a thread of its own asks, one number after the
//! other, and calls wait for it only for a moment: then they show the number, and the name is there for a later call. The
//! thread ends when there is nothing to ask. One that hangs is not joined by a second one.

use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use indexmap::IndexSet;

/// Names are asked again after this time, for they may change.
const KEPT: Duration = Duration::from_secs(600);
/// How long a call waits for a name.
const PATIENCE: Duration = Duration::from_secs(1);

/// The names of users: those of the host when its `/` is elsewhere, and those that this system knows.
pub struct Users {
    /// Of the file of the host.
    host: HashMap<u32, Arc<str>>,
    system: Arc<System>,
    patience: Duration,
}

/// The names that this system knows.
struct System {
    known: Mutex<Known>,
    answered: Condvar,
    ask: fn(u32) -> Option<String>,
}

#[derive(Default)]
struct Known {
    names: HashMap<u32, Arc<str>>,
    since: Option<Instant>,
    /// What is still to be asked, with what is being asked now in front.
    open: IndexSet<u32>,
    /// Since when the thread waits for one name. None: there is no thread.
    asking: Option<Instant>,
}

impl System {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The thread: asks until nothing is open.
    fn answer(&self) {
        let mut known = self.known();
        while let Some(uid) = known.open.first().copied() {
            known.asking = Some(Instant::now());
            // nobody waits for the lock while the system looks
            drop(known);
            let name = (self.ask)(uid).filter(|name| !name.is_empty());
            let name = name.unwrap_or_else(|| uid.to_string());
            known = self.known();
            known.names.insert(uid, name.into());
            known.open.shift_remove(&uid);
            self.answered.notify_all();
        }
        known.asking = None;
    }

    /// None when it takes longer than `patience`. A name for which the thread already waits for so long is not waited for.
    fn name(self: &Arc<Self>, uid: u32, patience: Duration) -> Option<Arc<str>> {
        let start = Instant::now();
        let mut known = self.known();
        if known.since.is_none_or(|since| since.elapsed() > KEPT) {
            known.names.clear();
            known.since = Some(start);
        }
        loop {
            if let Some(name) = known.names.get(&uid) {
                return Some(name.clone());
            }
            known.open.insert(uid);
            if known.asking.is_none() {
                let system = self.clone();
                let thread = std::thread::Builder::new().name("USERNAMES".into());
                thread.spawn(move || system.answer()).ok()?;
                known.asking = Some(Instant::now());
            }
            let since = known.asking.map_or(start, |asking| asking.min(start));
            let left = patience.saturating_sub(since.elapsed());
            if left.is_zero() {
                return None;
            }
            let waited = self.answered.wait_timeout(known, left);
            known = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

fn ask_system(uid: u32) -> Option<String> {
    let user = nix::unistd::User::from_uid(uid.into()).ok().flatten()?;
    Some(user.name)
}

impl Users {
    fn with(
        host: HashMap<u32, Arc<str>>,
        ask: fn(u32) -> Option<String>,
        patience: Duration,
    ) -> Self {
        let system = System {
            known: Mutex::default(),
            answered: Condvar::new(),
            ask,
        };
        Self {
            host,
            system: Arc::new(system),
            patience,
        }
    }

    pub fn new(host_prefix: &Path) -> Self {
        let host = match host_prefix.as_os_str().is_empty() {
            true => HashMap::new(),
            false => {
                let file = fs::read(host_prefix.join("etc/passwd")).unwrap_or_default();
                parse_passwd(&String::from_utf8_lossy(&file))
            }
        };
        Self::with(host, ask_system, PATIENCE)
    }

    /// For tests: only these.
    #[cfg(test)]
    pub fn of(names: &[(u32, &str)]) -> Self {
        let names = names.iter().map(|(uid, name)| (*uid, (*name).into()));
        Self::with(names.collect(), |_| None, PATIENCE)
    }

    /// The name of a user. Its number when it has none, or when the name does not come soon.
    pub fn name(&self, uid: u32) -> Arc<str> {
        let known = self.host.get(&uid).cloned();
        known
            .or_else(|| self.system.name(uid, self.patience))
            .unwrap_or_else(|| uid.to_string().into())
    }
}

/// The names by the numbers of the users. The first line of a number counts.
fn parse_passwd(text: &str) -> HashMap<u32, Arc<str>> {
    let mut names = HashMap::new();
    for line in text.lines() {
        let mut fields = line.split(':');
        if let (Some(name), Some(uid)) = (fields.next(), fields.nth(1))
            && let Ok(uid) = uid.parse()
            && !name.is_empty()
        {
            names.entry(uid).or_insert_with(|| name.into());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_of_the_host_come_first() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("etc")).unwrap();
        let passwd = "root:x:0:0:r:/root:/bin/sh\nchief:x:0:0::/:\n\nbad\n:x:7:7::/:\nweb:x:4000000000:1::/:\n";
        fs::write(dir.path().join("etc/passwd"), passwd).unwrap();
        let users = Users::new(dir.path());
        assert_eq!(&*users.name(0), "root");
        assert_eq!(&*users.name(4_000_000_000), "web");
        // nobody has it here or there
        assert_eq!(&*users.name(3_999_999_999), "3999999999");
    }

    #[test]
    fn a_system_that_hangs_holds_up_nobody_for_long() {
        fn ask(uid: u32) -> Option<String> {
            if uid == 1 {
                loop {
                    std::thread::park();
                }
            }
            Some(format!("user{uid}"))
        }
        let patience = Duration::from_millis(300);
        let users = Arc::new(Users::with(HashMap::new(), ask, patience));
        assert_eq!(&*users.name(2), "user2");
        let start = Instant::now();
        assert_eq!(&*users.name(1), "1");
        assert!(start.elapsed() >= patience);
        // it is known by now that the system hangs
        let start = Instant::now();
        for uid in 3..1000 {
            assert_eq!(*users.name(uid), *uid.to_string());
        }
        assert!(start.elapsed() < patience * 20);
        assert_eq!(&*users.name(2), "user2");
    }

    #[test]
    fn many_calls_get_all_names() {
        let ask = |uid: u32| Some(format!("user{uid}"));
        let users = Users::with(HashMap::new(), ask, Duration::from_secs(60));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for uid in 0..200 {
                        assert_eq!(*users.name(uid), format!("user{uid}"));
                    }
                });
            }
        });
    }
}
