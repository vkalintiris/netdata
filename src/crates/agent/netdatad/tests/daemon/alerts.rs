// SPDX-License-Identifier: GPL-3.0-or-later
//! The PromQL rules of `alerts.d` in the running daemon.

use super::*;

/// A rule that is raised as soon as the plugin of the test collects.
pub const RULES: &str = "groups:\n  - name: tests\n    interval: 1s\n    rules:\n      \
     - alert: promql_high\n        expr: test_context\n        warning: {above: 10}\n        notify: sysadmin\n";

/// An agent with such a rule, a script that writes down what it is told, and no pause at the start.
pub fn with_rules() -> Agent {
    let agent = Agent::new();
    agent.program("test.plugin", streaming::PLUGIN);
    agent.program(
        "alarm-notify.sh",
        &format!(
            // at the start the daemon asks it with one argument what it can do
            "[ $# -gt 1 ] && echo \"$1 $7 $8 $9\" >> '{}'",
            agent.at("notified").display()
        ),
    );
    agent.configure(
        "[health]\n run at least every = 1s\n postpone alarms during hibernation for = 0\n",
    );
    fs::create_dir(agent.at("etc/alerts.d")).unwrap();
    fs::write(agent.at("etc/alerts.d/test.yaml"), RULES).unwrap();
    agent
}

/// The raised alert with this name, as Prometheus shows it.
pub fn raised(agent: &Agent, name: &str) -> Option<serde_json::Value> {
    let answer = agent.json("/api/v1/alerts");
    let alerts = answer["data"]["alerts"].as_array()?;
    let mut alerts = alerts.iter();
    alerts
        .find(|alert| alert["labels"]["alertname"] == name)
        .cloned()
}

fn names(answer: &serde_json::Value, list: &str, name: &str) -> Vec<String> {
    let all = answer[list].as_array().cloned().unwrap_or_default();
    all.iter()
        .filter_map(|one| Some(one[name].as_str()?.to_owned()))
        .collect()
}

#[test]
fn a_rule_is_raised_shown_told_and_goes_on_after_a_restart() {
    let agent = with_rules();
    let running = agent.start();
    let alert = wait_for("the alert", || raised(&agent, "promql_high"));
    assert_eq!(alert["level"], "warning", "{alert}");
    wait_for("the notification", || {
        (agent.text("notified") == "sysadmin promql_high test.chart:one WARNING\n").then_some(())
    });
    // everything that shows alerts shows both kinds
    wait_for("the transition", || {
        let transitions = agent.json("/api/v3/alert_transitions?last=5&after=-600");
        (names(&transitions, "transitions", "alert") == ["promql_high"]).then_some(())
    });
    let all = agent.json("/api/v3/alerts?options=summary");
    assert!(names(&all, "alerts", "nm").contains(&"promql_high".to_owned()));
    let rules = agent.json("/api/v1/rules");
    let rule = &rules["data"]["groups"][0]["rules"][0];
    assert_eq!(rule["state"], "firing", "{rules}");
    let tree = agent.cli(&["dyncfg-tree"]);
    assert!(stdout(&tree).contains("health:alert:rule:promql_high"));

    // what is wrong with a file is told, and the other files stay in use
    fs::write(
        agent.at("etc/alerts.d/bad.yaml"),
        RULES.replace("expr", "x"),
    )
    .unwrap();
    let reloaded = agent.cli(&["reload-alerts"]);
    assert_eq!(reloaded.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&reloaded.stderr).contains("bad.yaml"));
    fs::remove_file(agent.at("etc/alerts.d/bad.yaml")).unwrap();
    let reloaded = agent.cli(&["reload-alerts"]);
    assert_eq!(reloaded.status.code(), Some(0));
    assert_eq!(stdout(&reloaded), "The alert rules are loaded.\n");
    // this reads the rules too
    let renamed = RULES.replace("promql_high", "promql_other");
    fs::write(agent.at("etc/alerts.d/more.yaml"), renamed).unwrap();
    assert_eq!(agent.cli(&["reload-health"]).status.code(), Some(0));
    wait_for("the new rule", || raised(&agent, "promql_other"));
    fs::remove_file(agent.at("etc/alerts.d/more.yaml")).unwrap();
    assert_eq!(agent.cli(&["reload-alerts"]).status.code(), Some(0));
    wait_for("the end of the new rule", || {
        raised(&agent, "promql_other").is_none().then_some(())
    });
    assert!(running.stop(Signal::SIGTERM).success());

    let told = agent.text("notified");
    let running = agent.start();
    let again = wait_for("the alert after the restart", || {
        raised(&agent, "promql_high")
    });
    assert_eq!(again["activeAt"], alert["activeAt"], "{again}");
    assert_eq!(again["transitionId"], alert["transitionId"], "{again}");
    assert!(running.stop(Signal::SIGTERM).success());
    let news = agent.text("notified").replace(&told, "");
    assert!(!news.contains("promql_high"), "{news}");
}

#[test]
fn without_health_no_rule_runs() {
    let agent = with_rules();
    agent.configure("[health]\n enabled = no\n");
    let running = agent.start();
    let reloaded = agent.cli(&["reload-alerts"]);
    assert_eq!(reloaded.status.code(), Some(1));
    assert_eq!(
        reloaded.stderr,
        b"The alerts are disabled in netdata.conf.\n"
    );
    let rules = agent.json("/api/v1/rules");
    assert_eq!(rules["status"], "success", "{rules}");
    assert_eq!(rules["data"]["groups"], serde_json::json!([]));
    assert!(running.stop(Signal::SIGTERM).success());
    assert!(!agent.at("cache/alerts.db").exists());
}
