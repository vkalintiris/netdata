// SPDX-License-Identifier: GPL-3.0-or-later
//! The host of this daemon: its labels, and what changes on the machine while the daemon runs.

use std::sync::Arc;
use std::time::Duration;

use nd_model::{Host, HostLabels, LabelSource, Labels};
use nd_system_info::timezone::Timezone;
use nd_system_info::{RuntimeDetection, SCRIPT_TIMEOUT, SystemInfo};
use tokio::runtime::Handle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::commands::{Command, Commands};
use crate::environment;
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

pub struct Local {
    pub host: Arc<Host>,
    pub settings: Arc<Settings>,
    pub scripts: Scripts,
    /// `TZ` of the children.
    pub tz: String,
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

    /// Reads all labels anew: `[host labels]` from its file, those of Kubernetes from its script.
    pub async fn reload_labels(&self) {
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
                is_parent: false,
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
    fn look_at_timezone(&self) {
        let zone = environment::timezone(&self.settings, &self.tz, now_s());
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
pub async fn start(parts: &mut Parts, local: Local, commands: &Commands) {
    local.reload_labels().await;
    let local = Arc::new(local);

    let (reloading, runtime) = (local.clone(), Handle::current());
    commands.on(Command::ReloadLabels, move |_| {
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
        let work = async {
            loop {
                tokio::select! {
                    _ = system.tick() => local.look_at_system().await,
                    _ = timezone.tick() => local.look_at_timezone(),
                }
            }
        };
        tokio::select! {
            () = stopping.cancelled() => {}
            () = work => {}
        }
    });
}
