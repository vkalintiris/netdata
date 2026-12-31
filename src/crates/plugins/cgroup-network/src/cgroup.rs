// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds a process of a cgroup.

use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, ErrorKind},
    path::{Path, PathBuf},
};

use crate::files;

/// cgroup v1 also has `tasks`.
const PROCESS_LISTS: [&str; 2] = ["cgroup.procs", "tasks"];
const LIST_LIMIT: u64 = 1 << 20;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Search {
    pub pid: Option<i32>,
    /// A list of processes was a symbolic link, which no cgroup has.
    pub has_link: bool,
}

/// The first pid listed in the cgroup or in the nearest of its descendants, siblings in the order of their names. So
/// the `init.scope` of a container wins over its services, which may have a network of their own.
pub fn search(directory: &Path, accept: files::Accept) -> Search {
    let mut search = Search::default();
    let mut pending = VecDeque::from([directory.to_path_buf()]);
    while let Some(directory) = pending.pop_front() {
        for name in PROCESS_LISTS {
            search.pid = first_pid(&directory.join(name), accept, &mut search.has_link);
            if search.pid.is_some() {
                return search;
            }
        }
        pending.extend(children(&directory));
    }
    search
}

fn children(directory: &Path) -> Vec<PathBuf> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::error!(
                source = "collector",
                "cannot read directory '{}': {error}",
                directory.display()
            );
            return Vec::new();
        }
    };
    // the type of the entry itself: links to directories are not followed
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    children.sort();
    children
}

fn first_pid(list: &Path, accept: files::Accept, has_link: &mut bool) -> Option<i32> {
    let file = match files::regular(list, accept, LIST_LIMIT) {
        Ok(file) => file,
        Err(error) => {
            if error.raw_os_error() == Some(libc::ELOOP) {
                *has_link = true;
            }
            if error.kind() != ErrorKind::NotFound {
                tracing::error!(
                    source = "collector",
                    "cannot open '{}': {error}",
                    list.display()
                );
            }
            return None;
        }
    };
    BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
        // processes of other pid namespaces are listed as 0
        .find_map(|line| {
            let pid: i32 = std::str::from_utf8(line.trim_ascii()).ok()?.parse().ok()?;
            (pid > 0).then_some(pid)
        })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use crate::test_support::tree;

    use super::*;

    /// Fixtures are not on a cgroup file system.
    fn any(directory: &Path) -> Search {
        search(directory, |_| true)
    }

    fn found(pid: i32) -> Search {
        Search {
            pid: Some(pid),
            has_link: false,
        }
    }

    #[test]
    fn the_lists_of_v2_and_v1() {
        let v2 = tree(&[("cgroup.procs", "0\n0\n17\n18\n")]);
        assert_eq!(any(v2.path()), found(17));
        let v1 = tree(&[("tasks", "21\n")]);
        assert_eq!(any(v1.path()), found(21));
    }

    #[test]
    fn an_empty_cgroup_is_searched_below() {
        let dir = tree(&[("cgroup.procs", ""), ("a/b/cgroup.procs", "33\n")]);
        assert_eq!(any(dir.path()), found(33));
        let empty = tree(&[("cgroup.procs", "junk\n-4\n"), ("a/cgroup.procs", "")]);
        assert_eq!(any(empty.path()), Search::default());
    }

    #[test]
    fn the_nearest_cgroup_wins_and_then_the_first_name() {
        let dir = tree(&[
            ("system.slice/a.service/cgroup.procs", "5\n"),
            ("system.slice/cgroup.procs", ""),
            ("user.slice/cgroup.procs", "6\n"),
            ("init.scope/cgroup.procs", "7\n"),
        ]);
        assert_eq!(any(dir.path()), found(7));
    }

    #[test]
    fn links_are_neither_read_nor_followed() {
        let other = tree(&[("cgroup.procs", "1\n")]);
        let dir = tree(&[]);
        symlink(other.path(), dir.path().join("below")).unwrap();
        assert_eq!(any(dir.path()), Search::default());
        symlink(
            other.path().join("cgroup.procs"),
            dir.path().join("cgroup.procs"),
        )
        .unwrap();
        let refused = Search {
            pid: None,
            has_link: true,
        };
        assert_eq!(any(dir.path()), refused);
    }

    #[test]
    fn a_fifo_does_not_block() {
        let dir = tree(&[("tasks", "5\n")]);
        let fifo = dir.path().join("cgroup.procs");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        assert_eq!(any(dir.path()), found(5));
    }
}
