// SPDX-License-Identifier: GPL-3.0-or-later
//! Paths relative to a cgroup namespace, as `/../system.slice/x.service`: a process in a namespace of its own sees the
//! cgroups outside of it so. They are tried only when no cgroup has the path as it is.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use super::store::{Store, bases, identity};
use crate::{
    modules::linux::cgroups::{Cgroup, directory},
    read_once,
};

/// It goes up: after the slashes comes `..`.
pub(super) fn is_namespace_relative(path: &[u8]) -> bool {
    components(path).next() == Some(b"..")
}

fn components(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.split(|byte| *byte == b'/')
        .filter(|part| !part.is_empty())
}

fn goes_up(path: &[u8]) -> bool {
    components(path).any(|part| part == b"..")
}

/// The path split at the end of its first name: what to replace, and what has to be found. None when nothing but `..` is
/// there, or when one comes after a name.
fn split(path: &[u8]) -> Option<(usize, &[u8])> {
    let mut at = 0;
    for part in path.split_inclusive(|byte| *byte == b'/') {
        let name = part.strip_suffix(b"/").unwrap_or(part);
        if !name.is_empty() && name != b".." {
            let suffix = path.get(at..)?;
            return (!goes_up(suffix)).then_some((at + name.len(), suffix));
        }
        at += part.len();
    }
    None
}

/// `relative` seen from `base`, without `.` and `..`. None when it goes above the root.
fn join(base: &[u8], relative: &[u8]) -> Option<Vec<u8>> {
    let mut parts = Vec::new();
    for part in components(base).chain(components(relative)) {
        match part {
            b"." => {}
            b".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    let mut joined = Vec::from(b"/");
    joined.extend(parts.join(&b'/'));
    Some(joined)
}

/// The path of the own cgroup in `/proc/self/cgroup`: the unified one, else that of the best controller of v1.
pub(super) fn own_path(content: &str) -> Option<&str> {
    let mut best: Option<(u8, &str)> = None;
    for line in content.lines() {
        let mut fields = line.strip_suffix('\r').unwrap_or(line).splitn(3, ':');
        let (Some(hierarchy), Some(controllers), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !path.starts_with('/') {
            continue;
        }
        if hierarchy == "0" && controllers.is_empty() {
            return Some(path);
        }
        let has = |name| controllers.split(',').any(|controller| controller == name);
        let rank = if has("cpuacct") {
            1
        } else if has("blkio") {
            2
        } else if has("memory") {
            3
        } else if controllers == "name=systemd" {
            4
        } else {
            5
        };
        if best.is_none_or(|(held, _)| rank < held) {
            best = Some((rank, path));
        }
    }
    best.map(|(_, path)| path)
}

/// The base of the namespace: what stands before the own path in the id of the cgroup that has the own directory.
fn base_of_own<'a>(store: &'a Store, host_prefix: &Path) -> Option<&'a [u8]> {
    let prefixed = !host_prefix.as_os_str().is_empty();
    let proc = if prefixed {
        host_prefix.join("proc/self/cgroup")
    } else {
        PathBuf::from("/proc/self/cgroup")
    };
    let content = read_once(&proc).ok()?;
    let own = own_path(&content).filter(|own| *own != "/")?;
    // the own path is that of the mounts which the daemon sees without the prefix of the host
    let directory_of = bases(&store.snapshot.hierarchy)
        .into_iter()
        .find_map(|base| {
            let seen = if prefixed {
                Path::new("/").join(base.strip_prefix(host_prefix).ok()?)
            } else {
                base.clone()
            };
            identity(&directory(&seen, own))
        })?;
    let id = store.find_identity(directory_of)?.id.as_bytes();
    id.strip_suffix(own.as_bytes())
        .filter(|base| !base.is_empty())
}

/// The only cgroup whose id ends with these names.
fn with_suffix<'a>(store: &'a Store, suffix: &[u8]) -> Option<&'a Arc<Cgroup>> {
    let mut found = store.snapshot.cgroups.iter().filter(|cgroup| {
        let id = cgroup.id.as_bytes();
        id.strip_suffix(suffix)
            .is_some_and(|before| before.is_empty() || before.ends_with(b"/"))
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// What was found out about one scan.
#[derive(Default)]
pub(super) struct Resolver {
    generation: u64,
    /// What a relative start of a path stands for.
    starts: HashMap<Vec<u8>, Vec<u8>>,
    unknown: HashSet<Vec<u8>>,
}

impl Resolver {
    pub fn resolve<'a>(
        &mut self,
        store: &'a Store,
        host_prefix: &Path,
        path: &[u8],
    ) -> Option<&'a Arc<Cgroup>> {
        let (length, suffix) = split(path)?;
        let (start, rest) = path.split_at_checked(length)?;
        if self.generation != store.snapshot.generation {
            self.generation = store.snapshot.generation;
            self.starts.clear();
            self.unknown.clear();
        }
        if self.unknown.contains(path) {
            return None;
        }
        let found = match self.starts.get(start) {
            Some(known) => {
                let candidate = [known.as_slice(), rest].concat();
                store.find(&candidate).filter(|_| !goes_up(&candidate))
            }
            None => {
                let found = base_of_own(store, host_prefix)
                    .and_then(|base| store.find(&join(base, path)?))
                    .or_else(|| with_suffix(store, suffix));
                if let Some(cgroup) = found {
                    let id = cgroup.id.as_bytes();
                    let first = components(suffix).next().map_or(0, <[u8]>::len);
                    let end = id.len().checked_sub(suffix.len()).map(|at| at + first);
                    if let Some(known) = end.and_then(|end| id.get(..end)) {
                        self.starts.insert(start.to_vec(), known.to_vec());
                    }
                }
                found
            }
        };
        if found.is_none() {
            self.unknown.insert(path.to_vec());
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_goes_above_the_namespace_is_joined_to_it() {
        for path in ["/..", "/../a", "..", "../a/b", "//../x"] {
            assert!(is_namespace_relative(path.as_bytes()), "{path}");
        }
        for path in ["", "/", "/a/..", "/..a", "/a", "/.../x"] {
            assert!(!is_namespace_relative(path.as_bytes()), "{path}");
        }
        assert_eq!(split(b"/../../a/b"), Some((8, &b"a/b"[..])));
        assert_eq!(split(b"/../x.service"), Some((13, &b"x.service"[..])));
        for path in ["/..", "/../..", "/../a/../b", "/../a/.."] {
            assert_eq!(split(path.as_bytes()), None, "{path}");
        }
        assert_eq!(join(b"/a/b", b"/../c"), Some(b"/a/c".to_vec()));
        assert_eq!(join(b"/a", b"/../../c"), None);
        assert_eq!(join(b"/a", b"/.."), Some(b"/".to_vec()));
    }

    #[test]
    fn the_own_cgroup() {
        assert_eq!(own_path("0::/system.slice/x\n"), Some("/system.slice/x"));
        let v1 = "5:memory:/m\n4:cpu,cpuacct:/c\r\n3:name=systemd:/s\n2:blkio:/b\n";
        assert_eq!(own_path(v1), Some("/c"));
        assert_eq!(own_path("9:pids:/p\n3:name=systemd:/s\n"), Some("/s"));
        assert_eq!(own_path("1:x:/a\n0::/u\n"), Some("/u"));
        assert_eq!(own_path("bad\n1:memory:relative\n"), None);
    }
}
