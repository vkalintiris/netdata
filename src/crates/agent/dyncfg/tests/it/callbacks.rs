// SPDX-License-Identifier: GPL-3.0-or-later
//! The hooks of the host, the handlers and the agent may call back into dynamic configuration.

use std::sync::{Arc, OnceLock, Weak, mpsc};

use nd_dyncfg::{
    Cmds, ConfigType, Configurable, Declaration, DynCfg, Request, SourceType, Status, message,
};
use nd_functions::{Access, HostHooks, Reply};
use tempfile::TempDir;

use crate::support::*;

/// Fails instead of hanging when `f` never returns.
fn returns(f: impl FnOnce() + Send + 'static) {
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        f();
        let _ = done.send(());
    });
    finished.recv_timeout(nd_test::LIMIT).expect("deadlock");
}

/// Hooks of a host that ask dynamic configuration, and once take the configuration away again.
#[derive(Clone, Default)]
struct Hooks(Arc<OnceLock<Weak<DynCfg>>>);

impl HostHooks for Hooks {
    fn changed(&self, _manifest: bool) {
        if let Some(dyncfg) = self.0.get().and_then(Weak::upgrade)
            && dyncfg.exists("health:alert:prototype")
        {
            dyncfg.remove("health:alert:prototype");
        }
    }
}

/// A handler that asks dynamic configuration when it is dropped.
struct Dropped(Weak<DynCfg>);

impl Configurable for Dropped {
    fn handle(&self, _request: &Request<'_>) -> Reply {
        message(200, "")
    }
}

impl Drop for Dropped {
    fn drop(&mut self) {
        if let Some(dyncfg) = self.0.upgrade() {
            dyncfg.exists("health:alert:prototype");
        }
    }
}

fn prototype(id: &'static str) -> Declaration<'static> {
    Declaration {
        id,
        path: "/health/alerts/prototypes",
        status: Status::Accepted,
        config_type: ConfigType::Template,
        source_type: SourceType::Internal,
        source: "internal",
        cmds: Cmds(Cmds::ADD.0 | Cmds::SCHEMA.0),
        view_access: Access(0),
        edit_access: Access(0),
    }
}

#[tokio::test]
async fn hooks_may_call_back_and_see_the_changes_in_order() {
    let dir = TempDir::new().unwrap();
    let hooks = Hooks::default();
    let daemon = start_with(&dir, hooks.clone(), || {});
    hooks.0.set(Arc::downgrade(&daemon.dyncfg)).unwrap();
    let dyncfg = daemon.dyncfg.clone();
    returns(move || {
        let handler = Arc::new(Dropped(Weak::new()));
        assert!(dyncfg.add(&prototype("health:alert:prototype"), handler));
    });
    // registered, then removed by the hook: the other way round would leave the Function
    assert!(!daemon.dyncfg.exists("health:alert:prototype"));
    assert!(!daemon.host.available("config health:alert:prototype"));
}

#[tokio::test]
async fn a_handler_may_call_back_when_it_is_dropped() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let dyncfg = daemon.dyncfg.clone();
    returns(move || {
        let handler = || Arc::new(Dropped(Arc::downgrade(&dyncfg)));
        let id = "health:alert:prototype";
        // replaced by another, removed, and refused
        assert!(dyncfg.add(&prototype(id), handler()));
        assert!(dyncfg.add(&prototype(id), handler()));
        dyncfg.remove(id);
        assert!(!dyncfg.add(&prototype("not valid"), handler()));
    });
}

#[test]
fn the_agent_may_call_back() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = TempDir::new().unwrap();
    let status = runtime.block_on(async {
        let cell: Arc<OnceLock<Weak<DynCfg>>> = Arc::default();
        let seen = cell.clone();
        let daemon = start_with(&dir, (), move || {
            if let Some(dyncfg) = seen.get().and_then(Weak::upgrade) {
                dyncfg.exists("test:single");
            }
        });
        cell.set(Arc::downgrade(&daemon.dyncfg)).unwrap();
        daemon.user(ADMIN, "tree", "", "", "").await.status
    });
    // a thread that hangs must not hang the test
    runtime.shutdown_background();
    assert_eq!(status, 200);
}
