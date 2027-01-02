// SPDX-License-Identifier: GPL-3.0-or-later
//! The order in which the parts of the daemon stop. It is stored, as a wrong one loses data only now and then.

use crate::{agent::Agent, difference::difference, netdata_conf::same_on_every_machine};

/// Each step of the stop, and below it its parts in the order in which they are told to stop. Those of a step that says
/// `together` stop at the same time; in the others each waits for the one above.
const STOP: &[&str] = &[
    "RefuseWork together", // nothing new begins before anything ends
    "  PromQL",
    "  new children",
    "  functions", // ends the running calls, so nobody waits for a plugin that stops later
    "  commands",
    "Maintenance together",
    "  status file",
    "  unused memory",
    "  log of the alerts",
    "  system info",
    "  obsolete charts",
    "ExportersHealthWeb together",
    "  exporters",
    "  web server",
    "  slow alert rules",
    "  slow alert rules",
    "  alert rules", // told to end here, waited for in Metadata: what it stores must not hold up the steps between
    "  health",      // as the alert rules
    "CollectorsStreaming",
    "  streams to parents", // before the collectors, whose charts have to stay at the parents
    "  profile plugin",
    "  profile plugin",
    "  plugins",
    "  collectors",
    "  statsd charts",
    "  statsd",
    "  children", // after the collectors (head of parts/streaming.rs, which gives no reason)
    "Replication",
    "  replication",
    "MachineLearning",
    "  detection", // detection and the reader before the workers, which store the models that wait
    "  models",
    "  training",
    "Contexts", // after collection has stopped
    "  retention of contexts",
    "  retention of contexts",
    "  contexts",
    "  changes of the contexts", // one more look, which stores what the end of collection changed
    "CloudSync",                 // ends what tells of nodes; the goodbye to Cloud is the step after
    "  alerts for Cloud",
    "  nodes for Cloud",
    "CloudConnection",
    "  connection to Cloud",
    "Workers",
    "  pulse",                   // late, so that it sees what the others do
    "  metadata",                // the look of each second; then the last one below
    "  changes of the metadata", // collection has ended: the last changes begin now, while the storage writes
    "  saved configurations", // after all who change them: the disk may still have to take the last ones
    "MainThreads",
    "  notification methods",
    "HostCollection",
    "  collection of the hosts", // closes all metrics before the engine closes
    "Storage",
    "  dbengine", // stores the open pages: nothing may collect any more
    "Metadata",
    "  alert rules",
    "  health",
    "  last events of the alerts", // what others did to the alerts after the thread of health ended
    "  last changes of the metadata", // they are all submitted before the writer stops
    "  metadata",                  // the writer: after everything that submits
    "Databases",                   // after their writers
    "  ml.db",
    "  databases",
    "PidFile",
    "  pid file",
];

#[test]
fn the_stop_is_in_the_stored_order() {
    let agent = Agent::new();
    same_on_every_machine(&agent);
    // all parts that a setting can switch on
    agent.configure(
        "[plugins]\n profile = yes\n[plugin:profile]\n number of charts = 1\n seconds to backfill = 0\n\
         [ml]\n enabled = yes\n[logs]\n level = debug\n",
    );
    agent.program("alarm-notify.sh", "exit 0");
    agent.write(
        "etc/exporting.conf",
        "[exporting:global]\n enabled = yes\n[graphite:nobody]\n enabled = yes\n destination = 127.0.0.1:1\n",
    );
    agent.start().stop();

    let log = agent.log();
    let found: Vec<String> = log
        .lines()
        .filter_map(|line| {
            let said = line.split_once("msg=\"stopping ")?.1.trim_end_matches('"');
            said.strip_prefix("step ")
                .map(str::to_owned)
                .or_else(|| Some(format!("  {}", said.strip_prefix("part ")?)))
        })
        .collect();
    let differs = difference(&STOP.join("\n"), &found.join("\n"));
    assert!(
        differs.is_empty(),
        "the order of the stop changed (- STOP, + of this daemon). If that is meant, change STOP, with the reason of \
         the new order.\n{differs}"
    );
}
