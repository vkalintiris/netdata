// SPDX-License-Identifier: GPL-3.0-or-later
//! Gathers [`Facts`] of this process and machine.

use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;

use nix::unistd::{Uid, User, gethostname};

use crate::{BuildPaths, Facts, HostFs};

fn stderr_is_journal() -> bool {
    let Some(stream) = std::env::var("JOURNAL_STREAM").ok() else {
        return false;
    };
    let stat = io::stderr()
        .as_fd()
        .try_clone_to_owned()
        .and_then(|fd| File::from(fd).metadata());
    stat.is_ok_and(|m| stream == format!("{}:{}", m.dev(), m.ino()))
}

/// The facts of this process and machine. The stream role stays false: only the reader of stream.conf knows it.
pub fn gather(paths: BuildPaths) -> Facts {
    let uid = Uid::current();
    let system_cpus = nd_sys::cpus()
        .or_else(|| std::thread::available_parallelism().ok().map(Into::into))
        .unwrap_or(1);

    Facts {
        paths,
        system_cpus,
        cpuset_cpus: nd_sys::cpuset(),
        memory: nd_sys::memory(),
        default_stack_size: nd_sys::thread_stack_size(),
        is_root: uid.is_root(),
        username: User::from_uid(uid)
            .ok()
            .flatten()
            .map(|u| u.name)
            .unwrap_or_default(),
        hostname: gethostname()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_default(),
        log_level_env: std::env::var("NETDATA_LOG_LEVEL").ok(),
        stderr_is_journal: stderr_is_journal(),
        stream_parent: false,
        stream_child: false,
    }
}

/// The real filesystem.
#[derive(Clone, Copy, Debug, Default)]
pub struct ThisHost;

impl HostFs for ThisHost {
    fn hostname_under(&self, prefix: &str) -> Result<Option<String>, String> {
        nd_sys::check_host_prefix(prefix)?;
        Ok(std::fs::read_to_string(format!("{prefix}/etc/hostname")).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_machine_is_read() {
        let paths = BuildPaths {
            config: "/".into(),
            stock_config: "/".into(),
            stock_data: "/".into(),
            log: "/".into(),
            web: "/".into(),
            cache: "/".into(),
            varlib: "/".into(),
            plugins: "/".into(),
        };
        let facts = gather(paths);
        assert!(facts.system_cpus > 0);
        assert!(facts.memory.is_some_and(|m| m.available <= m.total));
        assert!(!facts.hostname.is_empty());
        assert!(ThisHost.hostname_under("/nonexistent").is_err());
    }
}
