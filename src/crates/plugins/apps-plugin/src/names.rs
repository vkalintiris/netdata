// SPDX-License-Identifier: GPL-3.0-or-later
//! The names of users and of their groups.
//!
//! In a container our own system knows other ones than the host, whose files are then read from under its prefix.

use std::{
    collections::VecDeque,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::Builder,
    time::{Duration, Instant, SystemTime},
};

use nix::unistd::{Gid, Group, Uid, User};
use rustc_hash::FxHashMap;

use crate::system::under;

/// How long all names of a round may take, and one name. A target that is made without its name gets other charts later, so
/// this is not short; a system that hangs costs it only once.
const PATIENCE: Duration = Duration::from_secs(1);

/// `passwd` or `group` of the host.
#[derive(Default)]
struct HostFile {
    path: Option<PathBuf>,
    changed: Option<SystemTime>,
    names: FxHashMap<u32, Box<str>>,
}

impl HostFile {
    fn new(prefix: &Path, path: &str) -> Self {
        Self {
            path: (!prefix.as_os_str().is_empty()).then(|| under(prefix, path)),
            ..Self::default()
        }
    }

    fn name(&mut self, id: u32) -> Option<&str> {
        if let Err(error) = self.refresh() {
            tracing::debug!("cannot read the names of the host: {error}");
        }
        self.names.get(&id).map(|name| &**name)
    }

    fn refresh(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let changed = fs::metadata(path)?.modified()?;
        if self.changed == Some(changed) {
            return Ok(());
        }
        let text = fs::read(path)?;
        self.changed = Some(changed);
        self.names.clear();
        for line in String::from_utf8_lossy(&text).lines() {
            // name:password:id:...
            let mut fields = line.split(':');
            let (name, id) = (fields.next(), fields.nth(1));
            if let (Some(name), Some(Ok(id))) = (name, id.map(str::parse)) {
                // the first of an id is the one that systems use
                self.names.entry(id).or_insert_with(|| name.into());
            }
        }
        Ok(())
    }
}

/// The names that this system knows. It may ask a server for them, which takes as long as it takes: so a thread asks, one
/// number after the other, and ends when there is nothing left to ask. One that hangs is not joined by a second one.
struct Directory {
    state: Mutex<Questions>,
    answered: Condvar,
    ask: fn(u32) -> Option<String>,
}

#[derive(Default)]
struct Questions {
    /// The one that is being asked now is in front.
    open: VecDeque<u32>,
    /// Those that nobody took yet.
    answers: FxHashMap<u32, Box<str>>,
    /// Since when the thread waits for the one in front. None: there is no thread.
    asking: Option<Instant>,
}

impl Directory {
    fn new(ask: fn(u32) -> Option<String>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            answered: Condvar::new(),
            ask,
        })
    }

    fn state(&self) -> MutexGuard<'_, Questions> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The thread.
    fn work(&self) {
        let mut state = self.state();
        while let Some(id) = state.open.front().copied() {
            state.asking = Some(Instant::now());
            // nobody waits for the lock while the system looks
            drop(state);
            let name = (self.ask)(id).filter(|name| !name.is_empty());
            state = self.state();
            state.open.pop_front();
            let name = name.unwrap_or_else(|| id.to_string());
            state.answers.insert(id, name.into());
            self.answered.notify_all();
        }
        state.asking = None;
    }

    /// The number, when it has no name. None when the system did not answer yet: waits until `end`, but not when it is slow
    /// already.
    fn name(self: &Arc<Self>, id: u32, end: Instant) -> Option<Box<str>> {
        let mut state = self.state();
        loop {
            if let Some(name) = state.answers.remove(&id) {
                return Some(name);
            }
            if !state.open.contains(&id) {
                state.open.push_back(id);
            }
            let now = Instant::now();
            let since = if let Some(since) = state.asking {
                since
            } else {
                let directory = self.clone();
                let thread = Builder::new().name("P[appsnames]".into());
                thread
                    .spawn(move || directory.work())
                    .inspect_err(|error| tracing::debug!("cannot ask for names: {error}"))
                    .ok()?;
                *state.asking.insert(now)
            };
            let end = end.min(since + PATIENCE);
            if now >= end {
                return None;
            }
            let waited = self.answered.wait_timeout(state, end - now);
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

/// The names of users, or those of groups.
pub struct Family {
    host: HostFile,
    directory: Arc<Directory>,
    /// Those that are shown by their number until the system answers.
    late: Vec<u32>,
    /// When a round of questions ends.
    end: Instant,
}

impl Family {
    fn new(host: HostFile, ask: fn(u32) -> Option<String>) -> Self {
        Self {
            host,
            directory: Directory::new(ask),
            late: Vec::new(),
            end: Instant::now(),
        }
    }

    /// Begins a round of questions, which has its own time. Returns those that were shown by their number and have a name
    /// now.
    pub fn begin_round(&mut self) -> Vec<u32> {
        self.end = Instant::now() + PATIENCE;
        if self.late.is_empty() {
            return Vec::new();
        }
        let state = self.directory.state();
        let named = |id: &mut u32| state.answers.contains_key(id);
        self.late.extract_if(.., named).collect()
    }

    /// The number, when it has no name, or when the system takes long to tell.
    pub fn name(&mut self, id: u32) -> Box<str> {
        if let Some(name) = self.host.name(id) {
            return name.into();
        }
        self.directory.name(id, self.end).unwrap_or_else(|| {
            if !self.late.contains(&id) {
                self.late.push(id);
            }
            id.to_string().into()
        })
    }
}

/// Asked only for new targets, which keep what they get.
pub struct Names {
    pub users: Family,
    pub groups: Family,
}

fn user(id: u32) -> Option<String> {
    let user = User::from_uid(Uid::from_raw(id)).ok().flatten();
    user.map(|user| user.name)
}

fn group(id: u32) -> Option<String> {
    let group = Group::from_gid(Gid::from_raw(id)).ok().flatten();
    group.map(|group| group.name)
}

impl Names {
    pub fn new(prefix: &Path) -> Self {
        Self::with(prefix, user, group)
    }

    /// `user` and `group` ask the system.
    pub fn with(
        prefix: &Path,
        user: fn(u32) -> Option<String>,
        group: fn(u32) -> Option<String>,
    ) -> Self {
        Self {
            users: Family::new(HostFile::new(prefix, "/etc/passwd"), user),
            groups: Family::new(HostFile::new(prefix, "/etc/group"), group),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_the_host_win() {
        let host = tempfile::tempdir().unwrap();
        fs::create_dir(host.path().join("etc")).unwrap();
        fs::write(
            host.path().join("etc/passwd"),
            "# comment\nadmin:x:0:0:root:/root:/bin/sh\nsecond:x:0:0::/:\nbad line\nweb:x:4000000001:33:::\n",
        )
        .unwrap();
        fs::write(host.path().join("etc/group"), "web:x:4000000002:a,b\n").unwrap();
        let mut names = Names::new(host.path());
        assert_eq!(&*names.users.name(0), "admin");
        assert_eq!(&*names.users.name(4_000_000_001), "web");
        assert_eq!(&*names.groups.name(4_000_000_002), "web");
        assert_eq!(&*names.groups.name(4_000_000_003), "4000000003");
    }

    #[test]
    fn a_name_that_takes_long_comes_later() {
        static LOCK: Mutex<()> = Mutex::new(());
        fn slow(id: u32) -> Option<String> {
            if id == 1 {
                drop(LOCK.lock());
            }
            Some(format!("user{id}"))
        }
        let guard = LOCK.lock().unwrap();
        let mut names = Family::new(HostFile::default(), slow);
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
        while named.len() < 98 {
            named.extend(names.begin_round());
        }
        named.sort_unstable();
        assert_eq!(named[..3], [1, 3, 4]);
        assert_eq!(&*names.name(1), "user1");
    }
}
