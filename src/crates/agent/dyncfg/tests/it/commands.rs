// SPDX-License-Identifier: GPL-3.0-or-later
//! What is asked and refused, and what is said about it.

use std::fs;
use std::sync::Arc;

use tempfile::TempDir;
use tracing::field::{Field, Visit};
use tracing::{Event, Metadata, Subscriber, span};

use crate::support::*;

#[tokio::test]
async fn checks_answer_as_c() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));
    assert!(daemon.line(&plugin, TEMPLATE));
    plugin.calls();

    let body = r#"{"a":1}"#;
    for (action, id, name, payload, status) in [
        ("get", "nothing", "", "", 404),
        ("foo", "test:single", "", "", 400),
        ("update", "test:single", "", "", 400),
        ("get", "test:single", "", body, 400),
        ("add", "test:tmpl", "a:b", body, 400),
        ("add", "test:single", "x", body, 400),
        ("remove", "test:single", "", "", 400),
    ] {
        assert_eq!(
            daemon.admin(action, id, name, payload).await,
            status,
            "{action} {id}"
        );
    }
    for (action, payload) in [("get", ""), ("update", body), ("enable", "")] {
        let reply = daemon
            .user(ANONYMOUS, action, "test:single", "", payload)
            .await;
        assert!(
            matches!(reply.status, 403 | 412),
            "{action}: {}",
            reply.status
        );
    }
    assert!(plugin.calls().is_empty());
}

#[tokio::test]
async fn a_schema_file_of_the_user_wins() {
    let dir = TempDir::new().unwrap();
    for (tree, schema) in [("stock", "{\"stock\":1}"), ("etc", "{\"user\":1}")] {
        let schemas = dir.path().join(tree).join("schema.d");
        fs::create_dir_all(&schemas).unwrap();
        fs::write(schemas.join("test%3Asingle.json"), schema).unwrap();
    }
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));
    plugin.calls();
    let reply = daemon.user(ADMIN, "schema", "test:single", "", "").await;
    assert_eq!(&*reply.body, br#"{"user":1}"#);
    assert!(plugin.calls().is_empty());
}

/// The C daemon refuses only white space and `'` in an id.
#[tokio::test]
async fn an_id_that_only_we_refuse_does_not_end_the_plugin() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    let line = |id: &str| daemon.line(&plugin, &SINGLE.replace("test:single", id));
    for id in ["''", "'a\"b'", "a\u{a0}b", "a\u{1}b"] {
        assert!(line(id), "{id:?}");
    }
    assert!(!daemon.dyncfg.exists("a\"b"));
    assert!(!line("'a b'"));
    assert!(!line("\"a'b\""));
}

/// The priorities of the records of what users did.
#[derive(Clone, Default)]
struct Priorities(Arc<std::sync::Mutex<Vec<String>>>);

#[derive(Default)]
struct Record {
    priority: String,
    user_action: bool,
}

impl Visit for Record {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.user_action |=
            field.name() == "message" && { format!("{value:?}").contains("USER ACTION") };
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "priority" {
            self.priority = value.to_string();
        }
    }
}

impl Subscriber for Priorities {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut record = Record::default();
        event.record(&mut record);
        if record.user_action {
            self.0.lock().unwrap().push(record.priority);
        }
    }
}

#[test]
fn what_a_user_does_is_logged_as_a_notice() {
    // in a process of its own: the record is written by whatever thread completes the command, so the subscriber
    // has to be the global one
    nd_test::alone!(|| {
        let seen = Priorities::default();
        tracing::subscriber::set_global_default(seen.clone()).unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let dir = TempDir::new().unwrap();
            let daemon = start(&dir);
            assert!(daemon.line(&Plugin::new(), SINGLE));
            assert_eq!(daemon.admin("disable", "test:single", "", "").await, 200);
        });
        assert_eq!(*seen.0.lock().unwrap(), ["notice"]);
    });
}
