// SPDX-License-Identifier: GPL-3.0-or-later
//! The names of users and of their groups.
//!
//! In a container our own system knows other ones than the host, whose files are then read from under its prefix.
//!
//! [`Names`] is for those who ask again each time they show a name, [`KeptNames`] for those who ask once and keep it.

#![forbid(unsafe_code)]

use std::{
    io,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use nix::{
    errno::Errno,
    unistd::{Gid, Group, Uid, User},
};

mod host;
mod system;

use host::HostFile;
pub use system::Ask;
use system::System;

/// How long a call waits for a name, and a round of calls for all of its names. A system that hangs costs it only once.
const PATIENCE: Duration = Duration::from_secs(1);

/// The names of users, or those of groups.
pub struct Names {
    host: HostFile,
    system: Arc<System>,
}

fn user(id: u32) -> io::Result<Option<String>> {
    let user = known(User::from_uid(Uid::from_raw(id)))?;
    Ok(user.map(|user| user.name))
}

fn group(id: u32) -> io::Result<Option<String>> {
    let group = known(Group::from_gid(Gid::from_raw(id)))?;
    Ok(group.map(|group| group.name))
}

/// Some systems say by one of these errors that there is no such number.
fn known<T>(found: nix::Result<Option<T>>) -> io::Result<Option<T>> {
    match found {
        Err(Errno::ENOENT | Errno::ESRCH | Errno::EBADF | Errno::EPERM) => Ok(None),
        found => Ok(found?),
    }
}

impl Names {
    /// `host_prefix` leads to the `/` of the host when we are in a container, and is empty otherwise.
    pub fn of_users(host_prefix: &Path) -> Self {
        Self::new(HostFile::new(host_prefix, "etc/passwd"), user)
    }

    pub fn of_groups(host_prefix: &Path) -> Self {
        Self::new(HostFile::new(host_prefix, "etc/group"), group)
    }

    fn new(host: HostFile, ask: Ask) -> Self {
        Self {
            host,
            system: Arc::new(System::new(ask, PATIENCE)),
        }
    }

    /// For tests: `ask` stands for the system.
    pub fn asking(ask: Ask) -> Self {
        Self::new(HostFile::default(), ask)
    }

    /// For tests: only these.
    pub fn with<'a>(names: impl IntoIterator<Item = (u32, &'a str)>) -> Self {
        Self::new(HostFile::with(names), |_| Ok(None))
    }

    /// The name. The number when it has none, or when the name does not come soon.
    pub fn name(&self, id: u32) -> Arc<str> {
        self.until(id, Instant::now() + PATIENCE)
            .unwrap_or_else(|| id.to_string().into())
    }

    /// None when the name did not come in time.
    fn until(&self, id: u32, end: Instant) -> Option<Arc<str>> {
        self.host.name(id).or_else(|| self.system.name(id, end))
    }
}

/// Names for those who ask once and keep what they get. They are told when a name came later.
pub struct KeptNames {
    names: Names,
    /// Those that were given by their number, because the system did not answer yet.
    late: Vec<u32>,
    /// When a round of questions ends.
    end: Instant,
}

impl From<Names> for KeptNames {
    fn from(names: Names) -> Self {
        Self {
            names,
            late: Vec::new(),
            end: Instant::now(),
        }
    }
}

impl KeptNames {
    /// Begins a round of questions, which has its own time. Returns those that were given by their number and turned out
    /// to have a name.
    pub fn begin_round(&mut self) -> Vec<u32> {
        self.end = Instant::now() + PATIENCE;
        self.names.system.take_answered(&mut self.late)
    }

    /// The number, when it has no name, or when the system takes long to tell.
    pub fn name(&mut self, id: u32) -> Arc<str> {
        if let Some(name) = self.names.until(id, self.end) {
            // whoever has the number next may have another name
            self.names.system.forget(id);
            return name;
        }
        if !self.late.contains(&id) {
            self.late.push(id);
        }
        id.to_string().into()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn names_of_the_host_win() {
        let host = tempfile::tempdir().unwrap();
        std::fs::create_dir(host.path().join("etc")).unwrap();
        let write = |file, text| std::fs::write(host.path().join(file), text).unwrap();
        write("etc/passwd", "root:x:0:0:r:/root:/bin/sh\n");
        write("etc/group", "web:x:4000000002:a,b\n");
        let users = Names::of_users(host.path());
        assert_eq!(&*users.name(0), "root");
        let groups = Names::of_groups(host.path());
        assert_eq!(&*groups.name(4_000_000_002), "web");
        // nobody has it here or there
        assert_eq!(&*groups.name(3_999_999_999), "3999999999");
    }

    #[test]
    fn who_keeps_names_hears_of_late_ones() {
        static LOCK: Mutex<()> = Mutex::new(());
        fn slow(id: u32) -> io::Result<Option<String>> {
            if id == 1 {
                drop(LOCK.lock());
            }
            Ok((id != 50).then(|| format!("user{id}")))
        }
        let guard = LOCK.lock().unwrap();
        let mut names = KeptNames::from(Names::asking(slow));
        assert!(names.begin_round().is_empty());
        assert_eq!(&*names.name(2), "user2");
        assert_eq!(&*names.name(1), "1");
        // nobody waits for a system that is known to hang
        let start = Instant::now();
        for id in 3..100 {
            assert!(names.begin_round().is_empty());
            assert_eq!(*names.name(id), *id.to_string());
        }
        assert!(start.elapsed() < PATIENCE);

        drop(guard);
        let mut named = Vec::new();
        while !names.late.is_empty() {
            named.extend(names.begin_round());
        }
        named.sort_unstable();
        // the number was right for this one
        assert!(named.len() == 97 && !named.contains(&50));
        assert_eq!(named[..3], [1, 3, 4]);
        assert_eq!(&*names.name(1), "user1");
    }

    #[test]
    fn who_keeps_names_gets_new_ones() {
        static COUNT: Mutex<u32> = Mutex::new(0);
        fn renamed(_: u32) -> io::Result<Option<String>> {
            let mut count = COUNT.lock().unwrap();
            *count += 1;
            Ok(Some(format!("name{count}")))
        }
        let mut kept = KeptNames::from(Names::asking(renamed));
        kept.begin_round();
        assert_eq!(&*kept.name(7), "name1");
        assert_eq!(&*kept.name(7), "name2");
        let names = Names::asking(renamed);
        assert_eq!(&*names.name(7), "name3");
        assert_eq!(&*names.name(7), "name3");
    }
}
