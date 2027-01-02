// SPDX-License-Identifier: GPL-3.0-or-later
//! Configurations of the daemon itself, such as the alerts of health.

use std::sync::{Arc, Mutex, Weak};

use nd_dyncfg::{
    Action, Cmds, ConfigType, Configurable, Declaration, DynCfg, Request, SourceType, Status,
    message,
};
use nd_functions::{Access, Reply};
use tempfile::TempDir;

use crate::support::*;

/// What health does: it registers, and calls back into dynamic configuration while it answers.
struct Health {
    dyncfg: Weak<DynCfg>,
    calls: Mutex<Vec<(Action, bool)>>,
}

impl Configurable for Health {
    fn handle(&self, request: &Request<'_>) -> Reply {
        self.calls
            .lock()
            .unwrap()
            .push((request.action, request.saved));
        if let Some(dyncfg) = self.dyncfg.upgrade() {
            assert!(dyncfg.exists(request.id));
            dyncfg.status(request.id, Status::Running);
        }
        message(200, "")
    }
}

const PROTOTYPES: Declaration<'static> = Declaration {
    id: "health:alert:prototype",
    path: "/health/alerts/prototypes",
    status: Status::Accepted,
    config_type: ConfigType::Template,
    source_type: SourceType::Internal,
    source: "internal",
    cmds: Cmds(Cmds::ADD.0 | Cmds::SCHEMA.0 | Cmds::ENABLE.0 | Cmds::DISABLE.0),
    view_access: Access(0),
    edit_access: Access(0),
};

/// Registers the prototypes, as health does when the daemon starts.
fn register(daemon: &Daemon) -> Arc<Health> {
    let health = Arc::new(Health {
        dyncfg: Arc::downgrade(&daemon.dyncfg),
        calls: Mutex::default(),
    });
    assert!(daemon.dyncfg.add(&PROTOTYPES, health.clone()));
    health
}

#[tokio::test]
async fn the_daemon_offers_configurations_too() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let health = register(&daemon);
    assert_eq!(daemon.admin("add", PROTOTYPES.id, "cpu", "{}").await, 200);
    let calls = health.calls.lock().unwrap().clone();
    assert!(calls.contains(&(Action::Add, false)), "{calls:?}");
}

#[tokio::test]
async fn what_was_added_to_the_daemon_s_configuration_is_repeated_after_a_restart() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    register(&daemon);
    assert_eq!(daemon.admin("add", PROTOTYPES.id, "cpu", "{}").await, 200);
    drop(daemon);

    let daemon = start(&dir);
    let health = register(&daemon);
    let calls = health.calls.lock().unwrap().clone();
    assert!(calls.contains(&(Action::Add, true)), "{calls:?}");
    daemon.dyncfg.remove(PROTOTYPES.id);
    assert!(!daemon.dyncfg.exists(PROTOTYPES.id));
}
