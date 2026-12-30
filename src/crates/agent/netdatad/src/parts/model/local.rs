// SPDX-License-Identifier: GPL-3.0-or-later
//! The host of this daemon: its labels, and what changes on the machine while the daemon runs.

use std::sync::Arc;
use std::time::Duration;

use nd_model::{Host, HostFlags, HostLabels, Hosts, LabelSource, Labels};
use nd_system_info::timezone::{Sources, Timezone};
use nd_system_info::{RuntimeDetection, SCRIPT_TIMEOUT, SystemInfo};
use tokio::runtime::Handle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::boot::Agent;
use crate::commands::Command;
use crate::frame::Parts;
use crate::protocol::Answer;
use crate::scripts::Scripts;
use crate::settings::Settings;
use crate::shutdown::Step;
use crate::status::now_s;

const SYSTEM_FIRST: Duration = Duration::from_secs(5 * 60);
const EVERY: Duration = Duration::from_secs(30 * 60);

/// What the start found out about the machine.
pub struct About {
    pub guid: String,
    pub timezone: Timezone,
    pub system: Arc<SystemInfo>,
}

struct Local {
    host: Arc<Host>,
    hosts: Arc<Hosts>,
    settings: Arc<Settings>,
    scripts: Scripts,
    /// `TZ` of the children.
    tz: String,
    /// As the start found it.
    timezone: Timezone,
}

impl Local {
    /// The labels of the pod. `None` when it cannot be known; a machine without Kubernetes has none.
    async fn kubernetes(&self) -> Option<Labels> {
        let output = self
            .scripts
            .ask("get-kubernetes-labels.sh", None, SCRIPT_TIMEOUT)
            .await?;
        let mut labels = Labels::default();
        for line in output.split(|&c| c == b'\n').filter(|l| !l.is_empty()) {
            labels.add_pair(line, LabelSource::AUTO | LabelSource::K8S);
        }
        Some(labels)
    }

    /// Whether a child is connected. A virtual node is none.
    fn is_parent(&self) -> bool {
        self.hosts.all().iter().any(|host| {
            let flags = host.flags();
            !host.is_localhost
                && flags.contains(HostFlags::COLLECTOR_ONLINE)
                && !flags.contains(HostFlags::VIRTUAL)
        })
    }

    /// Reads all labels anew: `[host labels]` from its file, those of Kubernetes from its script.
    async fn reload_labels(&self) {
        let kubernetes = self.kubernetes().await;
        let kubernetes: Option<Vec<(&str, &str)>> = kubernetes
            .as_ref()
            .map(|labels| labels.iter().map(|l| (&*l.name, &*l.value)).collect());
        let settings = &self.settings;
        let config = &settings.config;
        settings.files.reload_section(config, "host labels");
        let configured = config.read_section("host labels");
        let configured: Vec<(&str, &str)> = configured
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let streams = settings.facts.stream_child;
        let parents = settings.stream.get("stream", "destination", "");
        self.host.reload_labels(
            &HostLabels {
                configured: &configured,
                kubernetes: kubernetes.as_deref(),
                is_parent: self.is_parent(),
                has_unstable_connection: config.get_bool(
                    "global",
                    "has unstable connection",
                    false,
                ),
                streams_to: if streams { &parents } else { "" },
            },
            |name| std::env::var(name).ok(),
        );
    }

    /// The network, the disks and the cloud provider can change while the machine runs.
    async fn look_at_system(&self) {
        let Some(output) = self
            .scripts
            .ask("system-info.sh", Some("--runtime"), SCRIPT_TIMEOUT)
            .await
        else {
            return;
        };
        let Some(found) = RuntimeDetection::parse(&output) else {
            tracing::error!("SYSTEM INFO: the answer of system-info.sh is not complete");
            return;
        };
        let mut system = SystemInfo::clone(&self.host.info().system);
        if system.update(&found) {
            self.host.set_system(system);
        }
    }

    /// Daylight saving changes the offset, and an administrator the zone.
    /// Not asked of the configuration again: that remembers the first name as if the user had set it.
    fn look_at_timezone(&self, known: &Timezone) -> Timezone {
        let zone = known.refreshed(&Sources::system(), Some(&self.tz), now_s());
        let changed = self.host.change_info(|info| {
            info.timezone = zone.name.as_str().into();
            info.abbreviated_timezone = zone.abbreviation.as_str().into();
            info.utc_offset = zone.offset;
        });
        if changed {
            self.host.change_labels(|labels| {
                labels.set("_timezone", &zone.name, LabelSource::AUTO);
                labels.set("_abbrev_timezone", &zone.abbreviation, LabelSource::AUTO);
            });
        }
        zone
    }
}

/// The labels as `netdatacli reload-labels` shows them.
fn listed(labels: &Labels) -> String {
    labels
        .iter()
        .map(|label| format!("Label: {}: \"{}\" (unknown)\n", label.name, label.value))
        .collect()
}

/// Makes the labels, and keeps them true.
pub async fn start(parts: &mut Parts, agent: &Agent) {
    let local = Arc::new(Local {
        host: agent.localhost.clone(),
        hosts: agent.hosts.clone(),
        settings: agent.settings.clone(),
        scripts: agent.scripts.clone(),
        tz: agent.tz.clone(),
        timezone: agent.timezone.clone(),
    });
    local.reload_labels().await;

    let (reloading, runtime) = (local.clone(), Handle::current());
    agent.commands.on(Command::ReloadLabels, move |_| {
        tracing::info!("COMMAND: reloading host labels.");
        runtime.block_on(reloading.reload_labels());
        Answer::ok(listed(&reloading.host.labels()))
    });

    parts.task(Step::Maintenance, "system info", |stopping| async move {
        let every = |first| {
            let mut ticks = tokio::time::interval_at(Instant::now() + first, EVERY);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            ticks
        };
        let (mut system, mut timezone) = (every(SYSTEM_FIRST), every(EVERY));
        let mut zone = local.timezone.clone();
        let work = async {
            loop {
                tokio::select! {
                    _ = system.tick() => local.look_at_system().await,
                    _ = timezone.tick() => zone = local.look_at_timezone(&zone),
                }
            }
        };
        tokio::select! {
            () = stopping.cancelled() => {}
            () = work => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use nd_base::DbMode;
    use nd_config::{Config, NetdataConf};
    use nd_model::{Hooks, HostSpec, Settings as ModelSettings};
    use nd_process::{Spawner, StderrLimits, TracingLog};

    use super::*;

    struct NoHooks;
    impl Hooks for NoHooks {}

    fn settings(dir: &std::path::Path) -> Arc<Settings> {
        let config = Config::new();
        for name in ["config", "stock config", "cache", "lib", "log", "web"] {
            config.set("directories", name, &dir.to_string_lossy());
        }
        let config = Arc::new(config);
        let facts = nd_config::linux::gather(crate::built::paths());
        let startup = NetdataConf::load(&config, &facts, None, false);
        Arc::new(Settings::load(config, Arc::default(), facts, startup))
    }

    /// A daemon that started with the `TZ` of `started`, and now has that of `now`.
    fn local_in(
        dir: &std::path::Path,
        started: &str,
        configured: Option<&str>,
        now: &str,
    ) -> Local {
        let settings = settings(dir);
        if let Some(name) = configured {
            settings.config.set("global", "timezone", name);
        }
        let timezone = crate::environment::timezone(&settings, started, 0);
        let hosts = Hosts::new(ModelSettings::default(), Arc::new(NoHooks));
        let spec = HostSpec {
            machine_guid: "11111111-1111-1111-1111-111111111111",
            hostname: "node",
            registry_hostname: "node",
            os: "linux",
            timezone: &timezone.name,
            abbreviated_timezone: &timezone.abbreviation,
            utc_offset: timezone.offset,
            program_name: "netdata",
            program_version: "v0",
            update_every: 1,
            ephemeral: false,
            system: Default::default(),
            mode: DbMode::None,
            history: 0,
            tiers: Vec::new().into(),
        };
        let localhost = hosts.define_localhost(&spec, 1).unwrap();
        let log = TracingLog::new(|_| {});
        Local {
            host: localhost.clone(),
            hosts: hosts.clone(),
            settings,
            scripts: Scripts {
                spawner: Spawner::new(Arc::new(log), StderrLimits::default()).unwrap(),
                directory: dir.to_path_buf(),
                variables: Default::default(),
            },
            tz: now.to_string(),
            timezone,
        }
    }

    // rules in place of names, so that the answer is not that of the machine
    #[tokio::test]
    async fn a_new_timezone_of_the_machine_is_followed_and_a_configured_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        for (configured, name, offset) in [
            (None, "BBB-9", 9 * 3600),
            (Some("CCC-3"), "CCC-3", 3 * 3600),
        ] {
            let local = local_in(dir.path(), "AAA-1", configured, "BBB-9");
            local.look_at_timezone(&local.timezone);
            let info = local.host.info();
            assert_eq!((&*info.timezone, info.utc_offset), (name, offset));
            let label = local.host.labels().get("_timezone").map(|v| v.to_string());
            assert_eq!(label.as_deref(), configured.is_none().then_some(name));
        }
    }

    #[tokio::test]
    async fn reloaded_labels_say_whether_children_are_connected() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = Hosts::new(ModelSettings::default(), Arc::new(NoHooks));
        let spec = |guid: &'static str| HostSpec {
            machine_guid: guid,
            hostname: "node",
            registry_hostname: "node",
            os: "linux",
            timezone: "UTC",
            abbreviated_timezone: "UTC",
            utc_offset: 0,
            program_name: "netdata",
            program_version: "v0",
            update_every: 1,
            ephemeral: false,
            system: Default::default(),
            mode: DbMode::None,
            history: 0,
            tiers: Vec::new().into(),
        };
        let localhost = hosts
            .define_localhost(&spec("11111111-1111-1111-1111-111111111111"), 1)
            .unwrap();
        let log = TracingLog::new(|_| {});
        let local = Local {
            host: localhost.clone(),
            hosts: hosts.clone(),
            settings: settings(dir.path()),
            scripts: Scripts {
                spawner: Spawner::new(Arc::new(log), StderrLimits::default()).unwrap(),
                directory: dir.path().to_path_buf(),
                variables: Default::default(),
            },
            tz: String::new(),
            timezone: crate::environment::timezone(&settings(dir.path()), "AAA-1", 0),
        };
        let is_parent = || {
            let labels = localhost.labels();
            labels.get("_is_parent").map(|value| value.to_string())
        };

        local.reload_labels().await;
        assert_eq!(is_parent().as_deref(), Some("false"));
        let child = hosts
            .define_host(&spec("22222222-2222-2222-2222-222222222222"), 1)
            .unwrap();
        let connection = child.attach(1).unwrap();
        local.reload_labels().await;
        assert_eq!(is_parent().as_deref(), Some("true"));
        assert!(child.detach(connection, 2));
        local.reload_labels().await;
        assert_eq!(is_parent().as_deref(), Some("false"));
    }
}
