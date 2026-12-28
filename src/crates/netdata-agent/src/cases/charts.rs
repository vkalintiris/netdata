// SPDX-License-Identifier: GPL-3.0-or-later
//! The cases of the charts in memory.
use super::{BASE, Case, Step, assert_names_differ, can, instance, open, step, text, value};
use crate::{Agent, Chart, Reading};

cases! {
    charts_keep_their_order,
    a_chart_is_found_by_its_id,
    an_instance_has_a_chart_while_it_is_collected,
    a_chart_has_texts,
    a_chart_has_labels,
    charts_share_labels,
    a_chart_says_how_it_is_collected,
    a_chart_that_ended_is_still_found,
    a_dimension_has_numbers,
    a_deleted_chart_stays_for_who_holds_it,
    a_walk_goes_on_from_a_deleted_chart,
}

#[track_caller]
fn chart(agent: Agent, id: &str) -> Chart {
    open(agent)
        .chart(id.as_bytes())
        .expect("the chart is known")
}

fn id_of(chart: &Chart) -> String {
    text(chart.get().texts().id.as_bytes())
}

fn charts_keep_their_order(agent: Agent) {
    let mut charts = open(agent).charts();
    let found: Vec<_> = charts.by_ref().map(|chart| id_of(&chart)).collect();
    assert_eq!(found, ["cases.live", "cases.plain", "cases.second"]);
    assert!(charts.next().is_none(), "a walk does not begin again");
}

fn a_chart_is_found_by_its_id(agent: Agent) {
    let host = open(agent);
    assert_eq!(id_of(&chart(agent, "cases.plain")), "cases.plain");
    for unknown in [
        &b""[..],
        b"cases",
        // the name of a chart, a context, and an instance without a chart
        b"cases.live_name",
        b"cases.main",
        b"cases.archived",
        b"cases.live\0",
    ] {
        assert!(host.chart(unknown).is_none(), "{}", unknown.escape_ascii());
    }
}

fn an_instance_has_a_chart_while_it_is_collected(agent: Agent) {
    let live = instance(agent, "cases.live");
    let of_instance = live.chart().expect("the chart is there");
    assert_eq!(
        of_instance.get().as_ptr(),
        chart(agent, "cases.live").get().as_ptr()
    );
    assert!(instance(agent, "cases.archived").chart().is_none());
    drop(of_instance);
    step(Step::DeleteChart);
    assert!(live.chart().is_none());
}

fn a_chart_has_texts(agent: Agent) {
    let live = chart(agent, "cases.live");
    let old = live.get().texts();
    let of = |texts: &crate::ChartTexts| {
        [
            &texts.id,
            &texts.name,
            &texts.context,
            &texts.family,
            &texts.units,
        ]
        .map(|one| text(one.as_bytes()))
    };
    assert_eq!(
        of(&old),
        [
            "cases.live",
            "cases.live_name",
            "cases.main",
            "cases",
            "things/s"
        ]
    );
    step(Step::ChangeTexts);
    assert_eq!(
        of(&live.get().texts()),
        [
            "cases.live",
            "cases.live_new",
            "cases.main",
            "cases",
            "other"
        ]
    );
    assert_eq!(old.name.as_bytes(), b"cases.live_name", "a text stays");

    let plain = chart(agent, "cases.plain").get().texts();
    assert_eq!(
        of(&plain),
        ["cases.plain", "cases.plain", "cases.main", "cases", ""]
    );
}

fn a_chart_has_labels(agent: Agent) {
    let live = chart(agent, "cases.live");
    let labels = live.get().labels();
    for at in 0..40 {
        let expected = format!("v{at:02}");
        assert_eq!(value(&labels, &format!("l{at:02}")), Some(expected));
    }
    assert_names_differ(&labels);

    let version = live.get().state().labels_version;
    assert_eq!(live.get().state().labels_version, version);
    step(Step::ChangeTexts);
    assert_eq!(value(&live.get().labels(), "l00").as_deref(), Some("new"));
    assert_ne!(live.get().state().labels_version, version);
}

fn charts_share_labels(agent: Agent) {
    let live = chart(agent, "cases.live");
    let plain = chart(agent, "cases.plain");
    let labels = live.get().labels();
    assert_eq!(live.get().common_labels(live.get()), labels.len());

    let of_both = plain.get().labels();
    let of_both = of_both.iter().filter(|label| labels.contains(label));
    let count = of_both.count();
    assert_eq!(live.get().common_labels(plain.get()), count);
    assert_eq!(plain.get().common_labels(live.get()), count);
    assert!(count < labels.len());
}

fn a_chart_says_how_it_is_collected(agent: Agent) {
    let live = chart(agent, "cases.live");
    let state = live.get().state();
    assert_eq!((state.every, state.last, state.samples), (1, 0, 0));
    assert_eq!(live.get().stored(), (0, 0));
    step(Step::Collect);
    let state = live.get().state();
    assert_eq!((state.every, state.last, state.samples), (1, BASE + 100, 7));
}

fn a_chart_that_ended_is_still_found(agent: Agent) {
    let flags = |chart: &Chart| {
        let state = chart.get().state();
        (state.is_obsolete, state.is_shown, state.is_indexed)
    };
    assert_eq!(flags(&chart(agent, "cases.live")), (false, true, true));
    step(Step::Retire);
    assert_eq!(flags(&chart(agent, "cases.live")), (true, false, true));
    assert_eq!(open(agent).charts().count(), 3);
}

fn a_dimension_has_numbers(agent: Agent) {
    let live = chart(agent, "cases.live");
    step(Step::Collect);
    for name in [&b"level"[..], b"Level"] {
        let read = |reading| live.get().dimension(name, reading);
        assert_eq!(read(Reading::Stored), Some(12.5));
        assert_eq!(read(Reading::Collected), Some(12.0));
        assert_eq!(read(Reading::CollectedAt), Some((BASE + 100) as f64));
    }
    for unknown in [&b""[..], b"LEVEL", b"leve", b"one"] {
        assert_eq!(live.get().dimension(unknown, Reading::Stored), None);
    }
}

fn a_deleted_chart_stays_for_who_holds_it(agent: Agent) {
    let live = chart(agent, "cases.live");
    let again = live.clone();
    step(Step::DeleteChart);
    assert!(open(agent).chart(b"cases.live").is_none());
    drop(live);
    assert!(!again.get().state().is_indexed);
    assert_eq!(id_of(&again), "cases.live");
    assert!(!can(Step::Remove), "it keeps its host");
}

fn a_walk_goes_on_from_a_deleted_chart(agent: Agent) {
    let mut charts = open(agent).charts();
    let first = charts.next().expect("a chart");
    step(Step::DeleteChart);
    assert_eq!(id_of(&first), "cases.live");
    let left: Vec<_> = charts.map(|chart| id_of(&chart)).collect();
    assert_eq!(left, ["cases.plain", "cases.second"]);
}
