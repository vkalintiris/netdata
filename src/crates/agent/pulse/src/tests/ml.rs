// SPDX-License-Identifier: GPL-3.0-or-later
//! The anomaly detection charts of a host.

use super::*;

#[test]
fn the_charts_of_a_host_are_kept_until_it_is_removed() {
    let (hosts, local, child) = hosts();
    attach(&hosts);
    let mut charts = MlCharts::default();
    let detection = nd_ml::Detection {
        running: true,
        counts: Default::default(),
        anomaly_rate: 250,
        contexts: vec![("system.cpu".to_owned(), 100)],
        events: Some((false, false)),
    };
    charts.host(&child, &local, &detection, 1, false);
    let rate = format!("anomaly_detection.anomaly_rate_on_{LOCAL}");
    let chart = child.chart_by_id(&rate).expect("the chart of the host");
    assert!(
        chart
            .flags()
            .contains(nd_model::ChartFlags::ANOMALY_DETECTION)
    );
    let by_context = format!("anomaly_detection.context_anomaly_rate_on_{LOCAL}");
    let by_context = child.chart_by_id(&by_context).unwrap();
    assert!(by_context.dimension("system.cpu").is_some());
    assert!(local.charts().is_empty());

    // removed hosts are given up, the others stay
    let gone = hosts.by_guid(&ARCHIVED.parse().unwrap()).unwrap();
    charts.host(&gone, &local, &detection, 1, false);
    let kept = Arc::downgrade(&gone);
    hosts.remove_host(&gone).unwrap();
    drop(gone);
    assert!(kept.upgrade().is_some());
    charts.forget_removed(&hosts);
    assert!(kept.upgrade().is_none(), "the charts keep a removed host");
    let held = Arc::strong_count(&child);
    charts.forget_removed(&hosts);
    assert_eq!(Arc::strong_count(&child), held);
}
