// SPDX-License-Identifier: GPL-3.0-or-later
//! The quotas, with answers that the test makes up.

use std::{collections::VecDeque, sync::Mutex};

use serde_json::{Value as Json, json};

use super::*;
use crate::modules::windows::{Collector, Rig, windows_module};

/// Never started: the rig gets a module with answers of its own.
struct Never;

impl Collector for Never {
    fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
        Err(Failure::disable("only in the test"))
    }
}

#[derive(Default)]
struct Fake(Mutex<VecDeque<io::Result<Vec<Quota>>>>);

impl Source for Fake {
    fn quotas(&self) -> io::Result<Vec<Quota>> {
        let next = nd_base::lock(&self.0).pop_front();
        next.unwrap_or_else(|| Err(io::Error::other("no answer")))
    }
}

fn rig(fake: &Arc<Fake>) -> Rig {
    let fake = fake.clone();
    let module = windows_module::<Never>("GetFSRMQuota");
    Rig::start_with(&module, Path::new(""), [], |env| {
        Ok(Box::new(Fsrm::new(env, fake, 10)))
    })
    .unwrap()
}

fn quota(path: &str, template: &str) -> Quota {
    Quota {
        path: path.into(),
        template: template.into(),
        usage: Some(25),
        size: Some(100),
        soft_limit: Some(true),
        ..Quota::default()
    }
}

fn chart(path: &str, suffix: &str) -> String {
    let hash = twox_hash::XxHash3_64::oneshot(path.as_bytes());
    let id = format!("quota_{path}_{hash:016x}_{suffix}");
    let id = nd_text::sanitize::fix_chart_name(id);
    format!("fsrm.{}", String::from_utf8_lossy(&id))
}

#[test]
fn quotas_come_and_go_and_a_failure_ends_none() {
    let fake = Arc::new(Fake::default());
    let push = |answer| nd_base::lock(&fake.0).push_back(answer);
    let mut rig = rig(&fake);

    push(Ok(vec![quota(r"C:\a", "t"), quota(r"C:\b", "")]));
    rig.collect().unwrap();
    assert_eq!(rig.recorder.live().len(), 5, "{:?}", rig.recorder.live());
    let count = rig.recorder.chart("fsrm.quotas").unwrap();
    assert_eq!(count.value("quotas"), Some(2));
    let space = rig.recorder.chart(&chart(r"C:\a", "space")).unwrap();
    assert_eq!(space.context, "fsrm.quota_space");
    assert_eq!(space.value("used"), Some(25));
    assert_eq!(space.value("limit"), Some(100));
    assert_eq!(space.value("peak"), None);
    let state = rig.recorder.chart(&chart(r"C:\a", "state")).unwrap();
    assert_eq!(state.value("soft_limit"), Some(1));

    // a failure, then no question for one interval, then for two
    push(Err(io::Error::other("stopped")));
    rig.after(10).unwrap();
    push(Err(io::Error::other("stopped")));
    rig.after(9).unwrap();
    assert_eq!(nd_base::lock(&fake.0).len(), 1);
    rig.after(1).unwrap();
    assert_eq!(nd_base::lock(&fake.0).len(), 0);
    push(Ok(vec![quota(r"C:\a", "other")]));
    rig.after(19).unwrap();
    assert_eq!(nd_base::lock(&fake.0).len(), 1);
    assert_eq!(rig.recorder.live().len(), 5);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 3);
    let space = rig.recorder.chart(&chart(r"C:\a", "space")).unwrap();
    assert!(
        space
            .labels
            .iter()
            .any(|l| l.name == "template" && l.value == "other")
    );
}

#[test]
fn the_function_shows_the_last_quotas_while_they_are_fresh() {
    let published = Published::default();
    assert!(published.table("host", 100, Instant::now()).is_none());
    published.put(10, vec![quota(r"C:\a", "t")]);

    let table = published.table("host", 100, Instant::now()).unwrap();
    let table: Json = serde_json::from_slice(&table).unwrap();
    assert_eq!(
        table["data"],
        json!([[r"C:\a", "t", "", 25, 100, null, 25, "yes", null, null]])
    );
    let columns = table["columns"].as_object().unwrap();
    assert_eq!(columns.len(), 10);
    assert_eq!(table["columns"]["Used%"]["index"], 6);
    assert_eq!(table["default_sort_column"], "Used%");
    assert_eq!(table["expires"], 110);

    let late = Instant::now() + Duration::from_secs(31);
    assert!(published.table("host", 100, late).is_none());
}
