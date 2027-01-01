// SPDX-License-Identifier: GPL-3.0-or-later
//! The file of the host with its users or groups.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};

/// `passwd` or `group` of the host. It is read again when it changed.
#[derive(Default)]
pub struct HostFile {
    /// None when our own system is that of the host.
    path: Option<PathBuf>,
    read: Mutex<Read>,
}

#[derive(Default)]
struct Read {
    changed: Option<SystemTime>,
    names: HashMap<u32, Arc<str>>,
}

impl HostFile {
    pub fn new(host_prefix: &Path, file: &str) -> Self {
        Self {
            path: (!host_prefix.as_os_str().is_empty()).then(|| host_prefix.join(file)),
            read: Mutex::default(),
        }
    }

    pub fn with<'a>(names: impl IntoIterator<Item = (u32, &'a str)>) -> Self {
        let names = names.into_iter().map(|(id, name)| (id, name.into()));
        let read = Read {
            changed: None,
            names: names.collect(),
        };
        Self {
            path: None,
            read: Mutex::new(read),
        }
    }

    fn read(&self) -> MutexGuard<'_, Read> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn name(&self, id: u32) -> Option<Arc<str>> {
        if let Some(path) = &self.path
            && let Err(error) = self.refresh(path)
        {
            tracing::debug!("cannot read the names of the host: {error}");
        }
        self.read().names.get(&id).cloned()
    }

    /// Nobody waits for the lock while the file is read.
    fn refresh(&self, path: &Path) -> io::Result<()> {
        let changed = fs::metadata(path)?.modified()?;
        if self.read().changed == Some(changed) {
            return Ok(());
        }
        let text = fs::read(path)?;
        let names = parse(&String::from_utf8_lossy(&text));
        *self.read() = Read {
            changed: Some(changed),
            names,
        };
        Ok(())
    }
}

/// Lines as `name:password:id:...`. The first one of an id counts, as for the system.
fn parse(text: &str) -> HashMap<u32, Arc<str>> {
    let mut names = HashMap::new();
    for line in text.lines() {
        let mut fields = line.split(':');
        if let (Some(name), Some(id)) = (fields.next(), fields.nth(1))
            && let Ok(id) = id.parse()
            && !name.is_empty()
        {
            names.entry(id).or_insert_with(|| name.into());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_first_name_of_an_id_counts() {
        let names = parse(
            "# comment\nadmin:x:0:0:root:/root:/bin/sh\nsecond:x:0:0::/:\n\nbad line\n:x:7:7::/:\nweb:x:4000000001:33:::\n",
        );
        let of = |id| names.get(&id).map(|name| &**name);
        assert_eq!((of(0), of(4_000_000_001)), (Some("admin"), Some("web")));
        assert_eq!((of(7), names.len()), (None, 2));
    }

    #[test]
    fn a_changed_file_is_read_again() {
        let host = tempfile::tempdir().unwrap();
        let path = host.path().join("passwd");
        let file = HostFile::new(host.path(), "passwd");
        assert_eq!(file.name(1), None);
        fs::write(&path, "one:x:1:").unwrap();
        assert_eq!(file.name(1).as_deref(), Some("one"));
        fs::write(&path, "two:x:1:").unwrap();
        let later = SystemTime::now() + Duration::from_secs(9);
        let file_there = fs::File::options().write(true).open(&path).unwrap();
        file_there.set_modified(later).unwrap();
        assert_eq!(file.name(1).as_deref(), Some("two"));
        // the names stay when the file goes
        fs::remove_file(&path).unwrap();
        assert_eq!(file.name(1).as_deref(), Some("two"));
    }
}
