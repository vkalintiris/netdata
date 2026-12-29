// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts of the nodes. `nd-health` decides what Cloud hears of them, also for `nd-alerts`, and encodes it.

use std::sync::Arc;
use std::time::Duration;

use nd_cloud::proto::TxMessage;
use nd_cloud::{AlertSync, Outbound, SendError};
use nd_health::{Delivery, Health, ToCloud};
use nd_model::Host;
use netdata_health_engine::cloud::Request;
use uuid::Uuid;

use crate::Nodes;

/// What this crate asks of health.
pub trait Alerts: Send + Sync + 'static {
    fn ask(&self, request: Request);
    /// What Cloud has of the host.
    fn shown(&self, host: &Host) -> AlertSync;
    /// Whether the host may have alerts.
    fn is_on(&self, host: &Host) -> bool;
}

impl Alerts for Health {
    fn ask(&self, request: Request) {
        Health::ask(self, request);
    }
    fn shown(&self, host: &Host) -> AlertSync {
        let shown = self.cloud_state(host);
        AlertSync {
            updates: shown.is_streaming,
            checkpoints: shown.checks.into(),
            alerts: shown.events.into(),
            snapshots: shown.snapshots.into(),
            version: shown.version,
        }
    }
    fn is_on(&self, host: &Host) -> bool {
        self.is_host_on(host)
    }
}

impl nd_health::Cloud for Nodes {
    fn is_online(&self) -> bool {
        self.line().is_some_and(|line| line.takes_data())
    }

    fn claim_id(&self) -> Option<Uuid> {
        *self.claim.lock()
    }

    fn knows(&self, host: &Host) -> bool {
        host.node_id.load().is_some()
    }

    fn send(&self, message: ToCloud<'_>) -> Delivery {
        let kind = match message {
            ToCloud::Log(_) => TxMessage::AlarmLogEntry,
            ToCloud::Snapshot(_) => TxMessage::AlarmSnapshot,
            ToCloud::Definition(_) => TxMessage::ProvideAlarmConfiguration,
        };
        let sent = Nodes::send(
            self,
            Outbound::Alert {
                message: kind,
                payload: message.encode(),
            },
        );
        match sent {
            Ok(()) => Delivery::Taken,
            Err(SendError::TooBig) => Delivery::Never,
            Err(SendError::Offline | SendError::NoTopic | SendError::Busy) => Delivery::Refused,
        }
    }

    fn tell_state(&self, host: &Arc<Host>, delay: Duration) {
        Nodes::tell_state(self, host, delay);
    }
}
