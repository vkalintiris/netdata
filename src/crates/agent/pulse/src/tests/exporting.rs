// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of an exporting connector.

use super::*;

#[test]
fn an_exporting_instance_has_all_its_charts() {
    let recorder = Recorder::new();
    let mut charts = ExportingCharts::default();
    let mut report = nd_exporting::Report {
        instance: "graphite:main".to_owned(),
        update_every: 10,
        stats: nd_exporting::Stats {
            buffered_metrics: 4,
            buffered_bytes: 100,
            sent_bytes: 90,
            ..Default::default()
        },
        cpu: nd_exporting::CpuTime {
            user: 2000,
            system: 1000,
        },
    };
    charts.update(&*recorder, &report);
    report.stats.buffered_bytes = 200;
    charts.update(&*recorder, &report);
    let mut all = recorder.charts();
    let cpu = all.shift_remove("netdata.exporting_graphite:main_thread_cpu");
    let cpu = cpu.unwrap();
    assert_eq!(cpu.context, "netdata.exporting_instance");
    assert_eq!(cpu.value("user"), Some(2000));
    assert_eq!(all.len(), nd_exporting::CHARTS.len());
    for (def, chart) in nd_exporting::CHARTS.iter().zip(all.values()) {
        assert_eq!(chart.context, def.context);
        assert_eq!(chart.plugin, "exporting");
        assert_eq!(chart.update_every, 10);
    }
    let size = all
        .values()
        .find(|c| c.context == "netdata.exporting_data_size")
        .unwrap();
    assert_eq!(size.value("buffered"), Some(200));
    assert_eq!(size.value("sent"), Some(90));

    charts.update_main(&*recorder, report.cpu, 1);
    let all = recorder.charts();
    let main = all.get("netdata.exporting_main_thread_cpu").unwrap();
    assert_eq!(main.context, "netdata.exporting_cpu_usage");
    assert_eq!((main.update_every, main.value("system")), (1, Some(1000)));
}
