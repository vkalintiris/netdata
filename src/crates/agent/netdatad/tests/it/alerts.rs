// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts of `health.d`, and the PromQL rules of `alerts.d`.

use nd_cli::Answer;
use nd_test::{wait_for, wait_until};
use serde_json::{Value, json};

use crate::agent::{Agent, PLUGIN};

/// A file for `health.d`: `test_high` is raised as soon as [`PLUGIN`] collects.
pub const TEST_HIGH: &str = "template: test_high\n on: test.context\n calc: $one\n units: things\n every: 1s\n \
     warn: $this > 10\n to: sysadmin\n";

/// A file for `alerts.d` whose rule is raised then too.
const PROMQL_HIGH: &str = "groups:\n  - name: tests\n    interval: 1s\n    rules:\n      \
     - alert: promql_high\n        expr: test_context\n        warning: {above: 10}\n        notify: sysadmin\n";

/// An agent that collects, without the pause of the alerts at the start. `script` gets the notifications, in place of the
/// one that sends mail.
fn with_notifications(script: &str) -> Agent {
    let agent = Agent::new();
    agent.program("test.plugin", PLUGIN);
    // at the start the daemon asks it with one argument what it can do
    agent.program(
        "alarm-notify.sh",
        &format!(
            "[ $# -gt 1 ] && echo \"{script}\" >> '{}'",
            agent.at("notified").display()
        ),
    );
    agent.configure(
        "[health]\n run at least every = 1s\n postpone alarms during hibernation for = 0\n",
    );
    agent
}

/// An agent with the rule `promql_high`, which writes each notification into the file `notified`.
pub fn with_rules() -> Agent {
    let agent = with_notifications("$1 $7 $8 $9");
    agent.write("etc/alerts.d/test.yaml", PROMQL_HIGH);
    agent
}

/// The raised alert with this name, as Prometheus shows it.
pub fn raised(agent: &Agent, name: &str) -> Option<Value> {
    let answer = agent.json("/api/v1/alerts");
    let alerts = answer["data"]["alerts"].as_array()?;
    let mut alerts = alerts.iter();
    alerts
        .find(|alert| alert["labels"]["alertname"] == name)
        .cloned()
}

fn names(answer: &Value, list: &str, name: &str) -> Vec<String> {
    let all = answer[list].as_array().cloned().unwrap_or_default();
    all.iter()
        .filter_map(|one| Some(one[name].as_str()?.to_owned()))
        .collect()
}

/// Without a database on disk.
#[test]
fn a_template_of_health_d_is_raised_and_told() {
    let agent = with_notifications("$NETDATA_REGISTRY_UNIQUE_ID $7 $9");
    agent.configure("[db]\n db = ram\n");
    agent.write("etc/health.d/test.conf", TEST_HIGH);
    let running = agent.start();
    let alarm = wait_for("the alert", || {
        let alarms = agent.json("/api/v1/alarms");
        let alarm = alarms["alarms"]["test.chart.test_high"].clone();
        alarm.is_object().then_some(alarm)
    });
    assert_eq!(alarm["status"], "WARNING");
    let told = wait_for("the notification", || {
        Some(agent.text("notified")).filter(|t| t.ends_with('\n'))
    });
    let expected = format!("{} test_high WARNING", agent.guid());
    assert_eq!(told.trim_end(), expected);
    let info = agent.json("/api/v1/info");
    assert_eq!(info["alarms"]["warning"], 1, "{info}");
    running.stop();
}

#[test]
fn a_rule_is_raised_shown_and_told() {
    let agent = with_rules();
    let running = agent.start();
    let alert = wait_for("the alert", || raised(&agent, "promql_high"));
    assert_eq!(alert["level"], "warning", "{alert}");
    wait_until("the notification", || {
        agent.text("notified") == "sysadmin promql_high test.chart:one WARNING\n"
    });
    // everything that shows alerts shows both kinds
    wait_until("the transition", || {
        let transitions = agent.json("/api/v3/alert_transitions?last=5&after=-600");
        names(&transitions, "transitions", "alert") == ["promql_high"]
    });
    let all = agent.json("/api/v3/alerts?options=summary");
    assert!(names(&all, "alerts", "nm").contains(&"promql_high".to_owned()));
    let rules = agent.json("/api/v1/rules");
    let rule = &rules["data"]["groups"][0]["rules"][0];
    assert_eq!(rule["state"], "firing", "{rules}");
    let tree = agent.told("dyncfg-tree");
    assert!(tree.contains("health:alert:rule:promql_high"), "{tree}");
    running.stop();
}

#[test]
fn a_raised_rule_goes_on_after_a_restart_and_is_not_told_again() {
    let agent = with_rules();
    let running = agent.start();
    let before = wait_for("the alert", || raised(&agent, "promql_high"));
    wait_until("the notification", || {
        agent.text("notified").contains("promql_high")
    });
    running.stop();

    let told = agent.text("notified");
    let running = agent.start();
    let after = wait_for("the alert after the restart", || {
        raised(&agent, "promql_high")
    });
    assert_eq!(after["activeAt"], before["activeAt"], "{after}");
    assert_eq!(after["transitionId"], before["transitionId"], "{after}");
    running.stop();
    let news = agent.text("notified").replace(&told, "");
    assert!(!news.contains("promql_high"), "{news}");
}

#[test]
fn rules_are_loaded_again_when_asked() {
    let agent = with_rules();
    let running = agent.start();
    // what is wrong with a file is told, and the other files stay in use
    let wrong = PROMQL_HIGH.replace("expr", "x");
    agent.write("etc/alerts.d/bad.yaml", &wrong);
    let answer = agent.ask("reload-alerts");
    assert_eq!((answer.code, answer.informative), (1, false), "{answer:?}");
    assert!(answer.text.unwrap().contains("bad.yaml"));
    wait_for("the alert of the other file", || {
        raised(&agent, "promql_high")
    });
    std::fs::remove_file(agent.at("etc/alerts.d/bad.yaml")).unwrap();
    assert_eq!(
        agent.ask("reload-alerts"),
        Answer::ok("The alert rules are loaded.")
    );

    // this reads the rules too
    let other = PROMQL_HIGH.replace("promql_high", "promql_other");
    agent.write("etc/alerts.d/more.yaml", &other);
    agent.told("reload-health");
    wait_for("the new rule", || raised(&agent, "promql_other"));
    std::fs::remove_file(agent.at("etc/alerts.d/more.yaml")).unwrap();
    agent.told("reload-alerts");
    wait_until("the end of the new rule", || {
        raised(&agent, "promql_other").is_none()
    });
    running.stop();
}

#[test]
fn without_health_no_rule_runs() {
    let agent = with_rules();
    agent.configure("[health]\n enabled = no\n");
    let running = agent.start();
    assert_eq!(
        agent.ask("reload-alerts"),
        Answer::failed("The alerts are disabled in netdata.conf.")
    );
    let rules = agent.json("/api/v1/rules");
    assert_eq!(rules["status"], "success", "{rules}");
    assert_eq!(rules["data"]["groups"], json!([]));
    running.stop();
    assert!(!agent.at("cache/alerts.db").exists());
}
