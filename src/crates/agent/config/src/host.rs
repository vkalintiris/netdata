// SPDX-License-Identifier: GPL-3.0-or-later
//! Gathers [`Facts`](crate::Facts) of this process and machine, and reads the files of the host.

use crate::HostFs;

pub use crate::system::gather;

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
    use crate::BuildPaths;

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
