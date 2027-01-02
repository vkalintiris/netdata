// SPDX-License-Identifier: GPL-3.0-or-later
//! What is collected, by plugins and by the daemon itself, and who works with it.

use std::fs;

use nd_test::{wait_for, wait_until};

use crate::agent::{Agent, PLUGIN};

#[test]
fn what_a_plugin_collects_is_answered_and_survives_a_restart() {
    let agent = Agent::new();
    let plugin = agent.program("test.plugin", PLUGIN);
    let has_labels = || {
        let (_, contexts) = agent.get("/api/v1/context?context=test.context&options=full");
        assert!(contexts.contains("\"colour\":\"blue\""), "{contexts}");
    };

    let running = agent.start();
    let before = agent.wait_for_samples();
    assert!(before.values().all(|v| *v == 42.5), "{before:?}");
    has_labels();
    running.stop();

    // now nothing collects the chart: what is known of it is what was stored
    fs::remove_file(&plugin).unwrap();
    let running = agent.start();
    let after = wait_for("the stored samples", || {
        Some(agent.samples()).filter(|s| !s.is_empty())
    });
    for (time, value) in &before {
        assert_eq!(after.get(time), Some(value), "{time} of {after:?}");
    }
    has_labels();
    running.stop();
}

#[test]
fn promql_is_answered_from_memory() {
    let agent = Agent::new();
    agent.program("test.plugin", PLUGIN);
    agent.configure("[db]\n db = ram\n");
    let running = agent.start();
    agent.wait_for_samples();
    let answer = agent.json("/api/v1/query?query=test_context");
    assert_eq!(answer["status"], "success", "{answer}");
    assert_eq!(answer["data"]["result"][0]["value"][1], "42.5", "{answer}");
    running.stop();
}

/// Nothing is kept, and the question is still understood.
#[test]
fn promql_is_answered_without_a_history() {
    for mode in ["alloc", "none"] {
        let agent = Agent::new();
        agent.configure(&format!("[db]\n db = {mode}\n"));
        let running = agent.start();
        let answer = agent.json("/api/v1/query?query=test_context");
        assert_eq!(answer["status"], "success", "{mode}: {answer}");
        running.stop();
    }
}

#[test]
fn machine_learning_knows_what_is_collected() {
    let agent = Agent::new();
    agent.program("test.plugin", PLUGIN);
    agent.configure("[db]\n db = ram\n[ml]\n enabled = yes\n");
    let running = agent.start();
    wait_until("machine learning", || {
        let known = agent.json("/api/v1/ml_info");
        known["total-dimensions"].as_u64() >= Some(1)
    });
    assert_eq!(agent.json("/api/v1/info")["ml-info"]["enabled"], true);
    running.stop();
}

/// A wrong prefix is ignored by all, also by the collectors: else the host would have no metrics.
#[test]
fn a_wrong_host_access_prefix_is_ignored() {
    let agent = Agent::new();
    let wrong = agent.at("nohost");
    agent.configure(&format!(
        "[global]\n host access prefix = {}\n",
        wrong.display()
    ));
    let running = agent.start();
    wait_until("a chart of /proc/stat", || {
        agent.json("/api/v1/charts")["charts"]["system.cpu"].is_object()
    });
    running.stop();
}

#[test]
fn the_daemon_has_charts_of_itself() {
    let agent = Agent::new();
    let running = agent.start();
    wait_until("the chart of its memory", || {
        agent.json("/api/v1/charts")["charts"]["netdata.memory"].is_object()
    });
    running.stop();
}

#[test]
#[cfg(target_env = "gnu")]
fn the_allocator_has_a_chart_when_pulse_is_extended() {
    let agent = Agent::new();
    agent.configure("[pulse]\n extended = yes\n glibc mallinfo update every = 2s\n");
    let running = agent.start();
    let chart = wait_for("the chart with its dimensions", || {
        let chart = agent.json("/api/v1/chart?chart=netdata.glibc_mallinfo2");
        // it gets them one after the other
        let has_all = chart["dimensions"].as_object()?.len() == 4;
        has_all.then_some(chart)
    });
    assert_eq!(chart["update_every"], 2);
    wait_until("used memory", || {
        let path = "/api/v1/data?chart=netdata.glibc_mallinfo2&points=1&format=json&after=-4";
        let used = agent.json(path)["data"][0][3].as_f64();
        used.is_some_and(|used| used > 100_000.0)
    });
    running.stop();
}

#[test]
fn a_load_for_measurements_is_made_with_its_past() {
    let agent = Agent::new();
    agent.configure(
        "[plugins]\n profile = yes\n\
         [plugin:profile]\n number of threads = 2\n number of charts = 3\n number of dimensions per chart = 4\n \
         seconds to backfill = 120\n",
    );
    let running = agent.start();
    wait_for("the past", || {
        let answer = agent.json(
            "/api/v1/data?chart=profile.chart_101000003&format=json&options=unaligned&after=-110&before=-10&points=100",
        );
        let rows = answer["data"].as_array()?;
        let all = |row: &serde_json::Value| {
            let row = row.as_array().unwrap();
            let values = row[1..].iter().map(|value| value.as_f64());
            row.len() == 5 && values.flatten().filter(|v| v.abs() <= 16.0).count() == 4
        };
        (rows.len() >= 99 && rows.iter().all(all)).then_some(())
    });
    let charts = agent.json("/api/v1/charts");
    let made = charts["charts"].as_object().unwrap();
    let made = made.keys().filter(|id| id.starts_with("profile.")).count();
    // the others of each thread are hidden, but they are collected
    assert_eq!(made, 2);
    let conf = agent.get("/netdata.conf").1;
    assert!(conf.contains("seconds to backfill = 120"), "{conf}");
    running.stop();
}
