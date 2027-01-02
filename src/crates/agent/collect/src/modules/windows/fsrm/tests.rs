// SPDX-License-Identifier: GPL-3.0-or-later
//! The quotas, with answers that the test makes up.

use std::{
    collections::VecDeque,
    sync::{Mutex, mpsc},
};

use serde_json::{Value as Json, json};

use super::*;
use crate::MemoryOptions;
use crate::modules::windows::{Rig, Setup, objects, tests};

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
    tests::rig("GetFSRMQuota", [], |env| {
        Ok(Box::new(Fsrm::new(env, fake, 10)))
    })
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

/// Answers once it is let go; the next time it has nothing to wait for.
struct Hanging(Mutex<Option<mpsc::Receiver<()>>>);

impl Source for Hanging {
    fn quotas(&self) -> io::Result<Vec<Quota>> {
        let hold = nd_base::lock(&self.0).take();
        if let Some(hold) = hold {
            let _ = hold.recv();
        }
        Ok(Vec::new())
    }
}

#[test]
fn an_answer_that_takes_too_long_is_given_up_and_the_next_question_gets_another_thread() {
    let (_release, hold) = mpsc::channel();
    let source = Arc::new(Hanging(Mutex::new(Some(hold))));
    let env = Setup::bare(MemoryOptions::new([]), "".into(), 1).env(&objects::MODULE);
    let mut fsrm = Fsrm::new(&env, source.clone(), 10);

    assert!(fsrm.ask(Duration::ZERO).is_none());
    // the first thread has the question that hangs, so the second one cannot get it
    nd_test::wait_until("the first question", || nd_base::lock(&source.0).is_none());
    assert!(fsrm.ask(Duration::from_millis(1)).is_none());
    fsrm.longest_answer = Duration::ZERO;
    let given_up = fsrm.ask(Duration::ZERO).unwrap().unwrap_err();
    assert_eq!(given_up.kind(), io::ErrorKind::TimedOut);
    assert!(fsrm.ask(nd_test::LIMIT).unwrap().is_ok());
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
