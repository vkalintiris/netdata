// SPDX-License-Identifier: GPL-3.0-or-later
//! The configuration page.

use crate::page;
use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
};

use nd_base::lock;
use serde_json::json;

use crate::{
    Health, Page,
    page::{Command, Item, ROOT, Request, id_of},
    tests::{
        daemon::{Daemon, RAISED, directory},
        harness::Setup,
    },
};

/// As the dynamic configuration does it: it keeps who was switched off, and tells the jobs of a template.
#[derive(Default)]
struct Pages {
    health: OnceLock<Weak<Health>>,
    disabled: Mutex<HashSet<String>>,
    listed: Mutex<HashSet<String>>,
}

impl Page for Pages {
    fn list(&self, item: &Item<'_>) {
        lock(&self.listed).insert(item.id.into());
    }
    fn unlist(&self, id: &str) {
        lock(&self.listed).remove(id);
    }
    fn show(&self, _: &str, _: bool) {}
    fn is_user_disabled(&self, id: &str) -> bool {
        let disabled = lock(&self.disabled);
        disabled.contains(id) || disabled.contains(ROOT)
    }
    fn can_store(&self, id: &str) -> bool {
        id.len() < 200
    }
}

impl Pages {
    fn ask(&self, command: Command, name: &str, payload: &str) -> u16 {
        let health = self.health.get().and_then(Weak::upgrade).unwrap();
        let is_of_root = command == Command::Add || name.is_empty();
        let id = if is_of_root {
            ROOT.into()
        } else {
            id_of(name.as_bytes())
        };
        match command {
            Command::Enable => {
                lock(&self.disabled).remove(&id);
            }
            Command::Disable => {
                lock(&self.disabled).insert(id.clone());
            }
            _ => {}
        }
        let ask = |id: &str| {
            let request = Request {
                command,
                id,
                added: if is_of_root { name.as_bytes() } else { b"" },
                payload: payload.as_bytes(),
                is_saved: false,
            };
            health.configure(&request).status
        };
        if !name.is_empty() {
            return ask(&id);
        }
        let jobs: Vec<_> = lock(&self.listed).iter().cloned().collect();
        for job in jobs.iter().filter(|job| **job != ROOT) {
            if !lock(&self.disabled).contains(job) {
                ask(job);
            }
        }
        page::OK
    }
}

fn payload(is_on: bool) -> String {
    json!({"format_version": 1, "rules": [{"enabled": is_on, "type": "template", "config": {
        "match": {"on": "test.load", "host_labels": "*", "instance_labels": "*"},
        "value": {"update_every": 1, "calculation": "1", "database_lookup": {"after": 0, "before": 0,
            "time_group": "average", "time_group_condition": "equal", "time_group_value": 0, "dims_group": "sum",
            "data_source": "samples", "options": [], "dimensions": "*"}}}}]})
    .to_string()
}

fn with_page(directory: &Path) -> (Daemon, Arc<Pages>) {
    let pages = Arc::new(Pages::default());
    let daemon = Daemon::new(Setup {
        page: pages.clone(),
        ..Setup::new(directory)
    });
    let health = Arc::downgrade(&daemon.stage.health);
    assert!(pages.health.set(health).is_ok());
    (daemon, pages)
}

#[test]
fn an_edit_does_not_switch_on_what_the_user_switched_off() {
    use Command::{Add, Disable, Enable, Remove, Update};
    let directory = directory("");
    let (mut daemon, pages) = with_page(directory.path());
    let (on, off) = (payload(true), payload(false));
    let is_on = |daemon: &mut Daemon| {
        daemon.run(1, 1);
        daemon.status().is_some()
    };
    // the command, the place or the alert, the rules, the answer and whether the alert is there then
    let steps = [
        (Add, "a", &*on, page::ACCEPTED, true),
        (Update, "a", &*off, page::ACCEPTED_BUT_OFF, false),
        (Update, "a", &*on, page::ACCEPTED, true),
        (Disable, "a", "", page::OK, false),
        (Update, "a", &*on, page::ACCEPTED_BUT_OFF, false),
        (Update, "a", &*off, page::ACCEPTED_BUT_OFF, false),
        (Update, "a", &*on, page::ACCEPTED_BUT_OFF, false),
        (Enable, "a", "", page::ACCEPTED, true),
        (Disable, "", "", page::OK, false),
        (Update, "a", &*on, page::ACCEPTED_BUT_OFF, false),
        (Enable, "", "", page::OK, true),
        (Remove, "a", "", page::OK, false),
        (Disable, "", "", page::OK, false),
        (Add, "a", &*on, page::ACCEPTED_BUT_OFF, false),
        (Enable, "", "", page::OK, true),
    ];
    for (step, (command, name, rules, status, expected)) in steps.into_iter().enumerate() {
        assert_eq!(pages.ask(command, name, rules), status, "step {step}");
        assert_eq!(is_on(&mut daemon), expected, "step {step}");
    }
}

#[test]
fn the_page_refuses_what_it_cannot_do() {
    use Command::{Add, Get, Remove, Restart, Schema, ToFile, Update};
    let directory = directory(RAISED);
    let (_daemon, pages) = with_page(directory.path());
    let rules = payload(true);
    let long = "a".repeat(300);
    for (command, name, rules, status) in [
        (Get, "high", "", page::OK),
        (Get, "other", "", page::UNKNOWN),
        (Schema, "high", "", page::NOT_IMPLEMENTED),
        (Restart, "high", "", page::REFUSED),
        (Update, "high", "{", page::REFUSED),
        (Update, "high", "", page::REFUSED),
        (Add, &long, &rules, page::REFUSED),
        (ToFile, "high", &rules, page::OK),
        (Remove, "high", "", page::OK),
        (Get, "high", "", page::UNKNOWN),
    ] {
        assert_eq!(
            pages.ask(command, name, rules),
            status,
            "{command:?} {name}"
        );
    }
}
