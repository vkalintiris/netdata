// SPDX-License-Identifier: GPL-3.0-or-later
//! For the tests of plugins. Most need only the `Rig` of `nd-plugin`, which runs a module and records its charts, also with
//! something made for the test in place of a device (`Rig::start_with`). Here is what it does not have:
//!
//! - [`TestDaemon`]: the part of the daemon that reads plugins. What it refuses, the daemon refuses too, and then it does not
//!   start the plugin again. So each plugin has one test with it.
//! - [`Bench`]: for charts without their module.
//!
//! This crate does not use `nd-plugin`, whose own tests use it.
//!
//! The daemon, with the `Rig`:
//!
//! ```ignore
//! let daemon = TestDaemon::new();
//! let mut rig = Rig::start(&MODULE, host, [])?.with_sink(PluginSink::to(daemon.clone()));
//! rig.collect().unwrap();
//! rig.after(1).unwrap();
//! assert_eq!(daemon.charts(), ["mem.pools"]);
//! ```
//!
//! Charts that the test fills:
//!
//! ```ignore
//! let env = nd_plugin_test::env(&MODULE, 1, ());
//! let mut bench = Bench::new(&env, PoolCharts::new(&env));
//! bench.run(|charts, cx| charts.update(cx, &sample));
//! assert_eq!(bench.recorder.chart("mem.pools").unwrap().value("used"), Some(3));
//! ```

use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
};

use nd_base::DbMode;
use nd_functions::{Definition, Reply, Uuid};
use nd_ingest::{Outward, Session, Stop};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{Backfill, Chart, DimensionFlags, Host, HostSpec, HostTier, Hosts, Settings};
use nd_plugin_proto::command::Config;
use nd_system_info::SystemInfo;

mod bench;

pub use bench::{Bench, env};

/// Nobody asks this daemon, so nobody waits for answers.
struct Nobody;

impl Outward for Nobody {
    fn function_add(&mut self, _: &Arc<Host>, _: Definition<'_>) {}
    fn function_del(&mut self, _: &Arc<Host>, _: bool, _: &[u8]) {}
    fn function_result(&mut self, _: Uuid, _: Reply) {}
    fn function_progress(&mut self, _: Uuid, _: u64, _: u64) {}
    fn config(&mut self, _: &Config<'_>) -> bool {
        true
    }
    fn stream_path(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn ml_model(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn claimed_id(&mut self, _: &Arc<Host>, _: Option<Uuid>) {}
}

struct Reader {
    session: Session<Nobody>,
    /// The start of a line that is not complete.
    rest: Vec<u8>,
}

/// It keeps charts in memory. Write the output of a plugin to it: a write panics when the daemon would end the plugin.
#[derive(Clone)]
pub struct TestDaemon {
    host: Arc<Host>,
    reader: Arc<Mutex<Reader>>,
}

impl Default for TestDaemon {
    fn default() -> Self {
        Self::new()
    }
}

impl TestDaemon {
    #[allow(clippy::expect_used, reason = "it is for tests")]
    pub fn new() -> Self {
        let settings = Settings {
            gap_when_lost: 3,
            backfill: Backfill::New,
            cleanup_obsolete_charts_after: 3600,
            cleanup_orphan_hosts_after: 3600,
            cleanup_ephemeral_hosts_after: 0,
        };
        let hosts = Hosts::new(settings, Arc::new(()));
        let spec = HostSpec {
            machine_guid: "11111111-1111-1111-1111-111111111111",
            hostname: "test",
            registry_hostname: "test",
            os: "linux",
            timezone: "UTC",
            abbreviated_timezone: "UTC",
            utc_offset: 0,
            program_name: "netdata",
            program_version: "test",
            update_every: 1,
            ephemeral: false,
            system: Arc::new(SystemInfo::default()),
            mode: DbMode::Alloc,
            history: 3600,
            tiers: Box::new([HostTier {
                engine: Arc::new(MemTier::new(MemoryMode::Alloc, 3600, 1)),
                grouping: 1,
            }]),
        };
        let host = hosts.define_localhost(&spec, 1).expect("a host");
        let session = Session::plugin(hosts, host.clone(), "test.plugin", 1, Nobody);
        Self {
            host,
            reader: Arc::new(Mutex::new(Reader {
                session,
                rest: Vec::new(),
            })),
        }
    }

    /// Reads one line, with or without its end.
    pub fn line(&self, line: &str) -> Result<(), Stop> {
        let line = format!("{}\n", line.trim_end_matches('\n'));
        let mut reader = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        let read = reader.session.feed(line.as_bytes(), &mut Vec::new());
        read.map(drop)
    }

    /// The ids of all charts, sorted.
    pub fn charts(&self) -> Vec<String> {
        let charts = self.host.charts();
        let mut ids: Vec<String> = charts.iter().map(|one| one.id.to_string()).collect();
        ids.sort();
        ids
    }

    pub fn chart(&self, id: &str) -> Option<Arc<Chart>> {
        self.host.chart_by_id(id)
    }

    /// The ids of the dimensions of a chart that are not obsolete, sorted.
    pub fn dimensions(&self, chart: &str) -> Vec<String> {
        let all = self.chart(chart).map(|chart| chart.dimensions());
        let mut ids: Vec<String> = all
            .iter()
            .flat_map(|all| all.iter())
            .filter(|one| !one.flags().contains(DimensionFlags::OBSOLETE))
            .map(|one| one.id.to_string())
            .collect();
        ids.sort();
        ids
    }

    /// How often a chart was sent.
    pub fn collections(&self) -> u64 {
        let reader = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        reader.session.collections()
    }
}

impl io::Write for TestDaemon {
    #[allow(clippy::panic, reason = "it is for tests")]
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut reader = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        let mut text = std::mem::take(&mut reader.rest);
        text.extend_from_slice(bytes);
        for line in text.split_inclusive(|byte| *byte == b'\n') {
            if !line.ends_with(b"\n") {
                reader.rest = line.to_vec();
            } else if let Err(why) = reader.session.feed(line, &mut Vec::new()) {
                let line = String::from_utf8_lossy(line);
                panic!("the daemon ends the plugin: {why}, at the line {line}");
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn it_reads_charts_and_refuses_what_the_daemon_refuses() {
        let mut daemon = TestDaemon::new();
        let text = "CHART a.b '' t u f c line 1 1\nDIMENSION x '' absolute 1 1\nBEGIN a.b\nSET x = 1\nEND\n";
        let (start, end) = text.split_at(20);
        daemon.write_all(start.as_bytes()).unwrap();
        daemon.write_all(end.as_bytes()).unwrap();
        assert_eq!(daemon.charts(), ["a.b"]);
        assert!(daemon.chart("a.b").unwrap().dimension("x").is_some());
        assert_eq!(daemon.collections(), 1);
        assert!(daemon.line("CLABEL_COMMIT").is_err());
    }
}
