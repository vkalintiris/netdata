// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon as the alerts of `alerts.d` see it, and what they would give to the shell.

use std::sync::{Arc, Mutex};

use nd_alerts::{Alerts, Clocks, Daemon, Node, OtherAlerts, Sender};
use nd_health::Health;
use nd_model::Hosts;
use nd_process::scripts::{Script, Scripts};
use nd_promql_store::{Contexts, Samples};
use uuid::Uuid;

use super::daemon::Played;

/// What would be given to the shell.
#[derive(Default)]
pub struct Told(pub Mutex<Vec<String>>);

struct Ended;

impl Script for Ended {
    fn result(&mut self) -> Option<i32> {
        Some(0)
    }
}

impl Scripts for Told {
    fn start(&self, line: &[u8]) -> Option<Box<dyn Script>> {
        let line = String::from_utf8_lossy(line).into_owned();
        self.0.lock().unwrap().push(line);
        Some(Box::new(Ended))
    }
}

struct NoPage;

impl nd_alerts::page::Page for NoPage {
    fn list(&self, _: &str, _: &str, _: nd_alerts::page::Origin, _: bool) {}
    fn list_place(&self) {}
    fn is_listed(&self, _: &str) -> bool {
        false
    }
    fn unlist(&self, _: &str) {}
    fn show(&self, _: &str, _: bool) {}
    fn can_store(&self, _: &str) -> bool {
        true
    }
}

/// The daemon as the rules of `alerts.d` see it.
pub struct Rules {
    pub(super) hosts: Arc<Hosts>,
    pub(super) health: Arc<Health>,
    pub(super) catalogue: Contexts,
    pub(super) pages: Samples,
    pub(super) time: Arc<Played>,
    pub(super) scripts: Arc<Told>,
    pub(super) started_ms: i64,
}

impl Daemon for Rules {
    type Catalogue = Contexts;
    type Pages = Samples;

    fn catalogue(&self) -> &Contexts {
        &self.catalogue
    }
    fn pages(&self) -> &Samples {
        &self.pages
    }
    fn clocks(&self) -> Clocks {
        let now = self.time.us();
        Clocks {
            time_of_day: now,
            uptime: now,
        }
    }
    fn nodes(&self, _: i64) -> Option<Vec<Node>> {
        let node = |host: &Arc<nd_model::Host>| Node {
            guid: host.machine_guid_text.to_string(),
            name: host.info().hostname.to_string(),
            has_health: self.health.is_host_on(host),
            runs: host.is_online(),
            online_since_ms: host.is_online().then_some(self.started_ms),
            is_in_cloud: false,
        };
        Some(self.hosts.all().iter().map(node).collect())
    }
    fn chart(&self, node: &str, chart: &str) -> Option<nd_alerts::Chart> {
        let host = self.hosts.by_guid(&Uuid::parse_str(node).ok()?)?;
        let chart = host.chart_by_id(chart)?;
        Some(nd_alerts::Chart {
            is_obsolete: !chart.is_discoverable(),
            every_ms: i64::from(chart.update_every()) * 1000,
            last_ms: chart.last_updated() * 1000,
        })
    }
    fn is_taken(&self, name: &str) -> Option<bool> {
        self.health.is_taken(name.as_bytes())
    }
    fn are_all_disabled(&self) -> bool {
        self.health.are_all_disabled()
    }
    fn is_silenced(&self, node: &str, alert: &str, chart: &str, context: &str) -> bool {
        self.health.is_silenced(
            node.as_bytes(),
            alert.as_bytes(),
            chart.as_bytes(),
            context.as_bytes(),
        )
    }
    fn sender(&self, node: &str) -> Sender {
        Sender {
            script: "/bin/true".into(),
            registry_hostname: "agent".into(),
            machine_guid: node.into(),
            own_registry_hostname: "agent".into(),
            editor: "sudo /etc/netdata/edit-config".into(),
        }
    }
    fn scripts(&self) -> &dyn Scripts {
        &*self.scripts
    }
    fn page(&self) -> &dyn nd_alerts::page::Page {
        &NoPage
    }
    fn cloud(&self) -> Option<&dyn nd_alerts::CloudTables> {
        None
    }
}

/// `nd-alerts` under the trait of `nd-health`, as the daemon connects them.
pub struct Others(pub Arc<Alerts<Rules>>);

impl nd_health::OtherAlerts for Others {
    fn transitions(
        &self,
        which: &nd_health::Which,
        goes_on: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(netdata_health_engine::answers::history::Transition<'_>),
    ) {
        let which = match which.clone() {
            nd_health::Which::Of {
                nodes,
                after,
                before,
            } => nd_alerts::Which::Of {
                nodes,
                after,
                before,
            },
            nd_health::Which::One(id) => nd_alerts::Which::One(id),
        };
        self.0.transitions(&which, goes_on, visit);
    }
    fn definition(
        &self,
        id: [u8; 16],
    ) -> Option<netdata_health_engine::answers::definition::Definition> {
        self.0.definition(id)
    }
    fn alerts(
        &self,
        node: &[u8; 16],
        visit: &mut dyn FnMut(&netdata_health_engine::answers::list::Alert<'_>),
    ) {
        OtherAlerts::alerts(&*self.0, node, visit);
    }
    fn sums(&self, node: &[u8; 16]) -> nd_health::Sums {
        let of = self.0.sums(node);
        nd_health::Sums {
            clear: of.clear,
            warning: of.warning,
            critical: of.critical,
            alerts: of.alerts,
            transitions: of.transitions,
        }
    }
    fn pause(&self) {
        self.0.pause();
    }
    fn stop(&self) {
        self.0.stop();
    }
}
