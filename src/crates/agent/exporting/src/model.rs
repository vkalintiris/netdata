// SPDX-License-Identifier: GPL-3.0-or-later
//! [`Source`] over the data model. A view holds the current description of its object, so strings are handed out without
//! copies.

use std::sync::Arc;

use nd_model as model;
use nd_model::{ChartFlags, DimensionFlags, LabelSource, Labels};
use nd_storage::Metric;

use crate::source::{
    Alert, Chart, ChartInfo, Collected, Dimension, DimensionInfo, Host, HostInfo, Label, Latest,
    Source,
};

/// The alerts of a host. Health is above the model, so the daemon gives them.
pub type Alerts = Arc<dyn Fn(&model::Host) -> Vec<Alert> + Send + Sync>;

/// All hosts of the daemon.
pub struct ModelSource {
    hosts: Arc<model::Hosts>,
    alerts: Alerts,
}

impl ModelSource {
    pub fn new(hosts: Arc<model::Hosts>, alerts: Alerts) -> Self {
        Self { hosts, alerts }
    }
    /// One host, for [`AllMetrics::answer`](crate::AllMetrics::answer).
    pub fn view(&self, host: Arc<model::Host>) -> HostView {
        HostView {
            info: host.info().clone(),
            host,
            alerts: self.alerts.clone(),
        }
    }
}

impl Source for ModelSource {
    type Host = HostView;
    fn hosts(&self) -> Vec<HostView> {
        let hosts = self.hosts.all().into_iter();
        hosts.map(|host| self.view(host)).collect()
    }
}

pub struct HostView {
    host: Arc<model::Host>,
    info: Arc<model::HostInfo>,
    alerts: Alerts,
}

fn visit_labels(labels: &Labels, visit: &mut dyn FnMut(Label<'_>)) {
    let found = LabelSource::AUTO | LabelSource::K8S | LabelSource::ACLK;
    for label in labels.iter() {
        visit(Label {
            name: &label.name,
            value: &label.value,
            configured: label.source.contains(LabelSource::CONFIG),
            automatic: label.source.intersects(found),
        });
    }
}

impl Host for HostView {
    type Chart = ChartView;
    fn info(&self) -> HostInfo<'_> {
        HostInfo {
            hostname: &self.info.hostname,
            program_name: &self.info.program_name,
            program_version: &self.info.program_version,
            machine_guid: &self.host.machine_guid_text,
            is_localhost: self.host.is_localhost,
        }
    }
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        visit_labels(&self.host.labels(), visit);
    }
    fn variables(&self) -> Vec<(String, f64)> {
        let variables = self.host.variables.all().into_iter();
        variables
            .map(|(name, value)| (name.to_string(), value))
            .collect()
    }
    fn charts(&self) -> Vec<ChartView> {
        let charts = self.host.charts().into_iter();
        charts
            .map(|chart| ChartView {
                info: chart.info().clone(),
                chart,
            })
            .collect()
    }
    fn alerts(&self) -> Vec<Alert> {
        (self.alerts)(&self.host)
    }
}

pub struct ChartView {
    chart: Arc<model::Chart>,
    info: Arc<model::ChartInfo>,
}

impl Chart for ChartView {
    type Dimension = DimensionView;
    fn info(&self) -> ChartInfo<'_> {
        let id: &str = &self.chart.id;
        let flags = self.chart.flags();
        ChartInfo {
            id,
            name: &self.info.name,
            type_id: id.split_once('.').map_or(id, |(type_id, _)| type_id),
            family: &self.info.family,
            context: &self.info.context,
            units: &self.info.units,
            title: &self.info.title,
            module: &self.info.module,
            update_every: self.chart.update_every(),
            obsolete: flags.contains(ChartFlags::OBSOLETE),
            hidden: flags.contains(ChartFlags::HIDDEN),
            memory_none: self.chart.mode == nd_base::DbMode::None,
        }
    }
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        visit_labels(&self.chart.labels(), visit);
    }
    fn dimensions(&self) -> Vec<DimensionView> {
        let dimensions = self.chart.dimensions().into_iter();
        dimensions
            .map(|dimension| DimensionView {
                info: dimension.info().clone(),
                dimension,
            })
            .collect()
    }
}

pub struct DimensionView {
    dimension: Arc<model::Dimension>,
    info: Arc<model::DimensionInfo>,
}

impl Dimension for DimensionView {
    fn info(&self) -> DimensionInfo<'_> {
        DimensionInfo {
            id: &self.dimension.id,
            name: &self.info.name,
            algorithm: self.info.algorithm,
            multiplier: self.info.multiplier,
            divisor: self.info.divisor,
            float: self.info.float,
            hidden: self.info.hidden,
            obsolete: self.dimension.flags().contains(DimensionFlags::OBSOLETE),
        }
    }
    fn latest(&self) -> Latest {
        let latest = &self.dimension.latest;
        Latest {
            collected: match latest.collected() {
                model::Collected::Integer(value) => Collected::Integer(value),
                model::Collected::Float(value) => Collected::Float(value),
            },
            collected_time: latest.collected_time(),
            stored: latest.stored(),
        }
    }
    fn metric(&self) -> Option<&dyn Metric> {
        self.dimension.metrics.first().map(AsRef::as_ref)
    }
}

#[cfg(test)]
mod tests {
    use nd_base::{Algorithm, DbMode, Seconds};
    use nd_memdb::{MemTier, MemoryMode};
    use nd_model::{
        Backfill, HostSpec, HostTier, Hosts, Settings,
        collect::{Now, Timing},
    };
    use nd_system_info::SystemInfo;

    use super::*;
    use crate::{AllMetrics, Config, PullRequest, Section, Window, format_batch};

    /// The time of the capture of C that the fixtures hold.
    const T: Seconds = 1_798_570_783;

    fn clock(at: Seconds) -> Now {
        Now {
            wall: at.cast_unsigned() * 1_000_000,
            since_boot: at,
        }
    }

    struct Line {
        id: &'static str,
        name: &'static str,
        algorithm: Algorithm,
        multiplier: i32,
        divisor: i32,
        float: bool,
        /// At `T - 2`, `T - 1` and `T`.
        samples: [f64; 3],
    }

    fn line(id: &'static str, name: &'static str, samples: [f64; 3]) -> Line {
        Line {
            id,
            name,
            algorithm: Algorithm::Absolute,
            multiplier: 1,
            divisor: 1,
            float: false,
            samples,
        }
    }

    fn counter(id: &'static str, name: &'static str, samples: [f64; 3]) -> Line {
        Line {
            algorithm: Algorithm::Incremental,
            ..line(id, name, samples)
        }
    }

    fn add_chart(
        host: &Arc<model::Host>,
        [id, name, family, context, units, title]: [&str; 6],
        labels: &[(&str, &str)],
        lines: &[Line],
    ) {
        let spec = model::ChartSpec {
            type_id: "test",
            id,
            name,
            family,
            context,
            units,
            title,
            update_every: 1,
            ..model::ChartSpec::default()
        };
        let chart = host.define_chart(&spec, T - 2).unwrap();
        chart.change_labels(|known| {
            for (name, value) in labels {
                known.add(name, value, LabelSource::CONFIG);
            }
        });
        let dimensions: Vec<_> = lines
            .iter()
            .map(|line| {
                let spec = model::DimensionSpec {
                    id: line.id,
                    name: line.name,
                    algorithm: line.algorithm,
                    multiplier: line.multiplier,
                    divisor: line.divisor,
                    float: line.float,
                    ..model::DimensionSpec::default()
                };
                chart.define_dimension(&spec, T - 2).unwrap()
            })
            .collect();
        for (at, time) in (T - 2..=T).enumerate() {
            let mut update = chart.begin_update(clock(time)).unwrap();
            for (dimension, line) in dimensions.iter().zip(lines) {
                let sample = line.samples[at];
                let value = if line.float {
                    model::Collected::Float(sample)
                } else {
                    model::Collected::Integer(sample as i64)
                };
                update.set(dimension, value).unwrap();
            }
            assert!(update.finish(Timing::Now));
        }
    }

    /// The charts of the plugin that C collected from, see `fixtures/`.
    fn daemon() -> Arc<Hosts> {
        let hosts = Hosts::new(
            Settings {
                gap_when_lost: 3,
                backfill: Backfill::New,
                cleanup_obsolete_charts_after: 100,
                cleanup_orphan_hosts_after: 200,
                cleanup_ephemeral_hosts_after: 0,
            },
            Arc::new(()),
        );
        let engine = Arc::new(MemTier::new(MemoryMode::Alloc, 3600, 1));
        let spec = HostSpec {
            machine_guid: "11111111-1111-1111-1111-111111111111",
            hostname: "test box",
            registry_hostname: "",
            os: "linux",
            timezone: "UTC",
            abbreviated_timezone: "UTC",
            utc_offset: 0,
            program_name: "netdata",
            program_version: "v2.13.0-2773-g5e09cda807",
            update_every: 1,
            ephemeral: false,
            system: Arc::new(SystemInfo::default()),
            mode: DbMode::Alloc,
            history: 3600,
            tiers: Box::new([HostTier {
                engine,
                grouping: 1,
            }]),
        };
        let host = hosts.define_localhost(&spec, T - 2).unwrap();
        host.change_labels(|known| {
            known.add("_is_ephemeral", "false", LabelSource::CONFIG);
            known.add("place", "lab 1: a_b", LabelSource::CONFIG);
            known.add("uni", "café:x", LabelSource::CONFIG);
        });
        add_chart(
            &host,
            [
                "gauge",
                "my_gauge",
                "fam one",
                "test.gauges",
                "percentage",
                "A 'gauge' / title",
            ],
            &[("room.no", "a b:c:d"), ("unicode", "café 1")],
            &[
                line("d1", "dim one", [10.0; 3]),
                line("d-2", "d.two", [-7.0; 3]),
            ],
        );
        add_chart(
            &host,
            ["rate", "", "rates", "test.rates", "KiB/s", "A rate"],
            &[],
            &[
                counter("r1", "", [1200.0, 1300.0, 1400.0]),
                Line {
                    multiplier: 8,
                    divisor: 1000,
                    ..counter("r2", "", [12000.0, 13000.0, 14000.0])
                },
            ],
        );
        add_chart(
            &host,
            [
                "hetero",
                "",
                "mix",
                "test.hetero-context",
                "things",
                "Mixed",
            ],
            &[],
            &[
                line("abs", "", [5.0; 3]),
                counter("inc", "in c", [48.0, 52.0, 56.0]),
                Line {
                    multiplier: 3,
                    divisor: 2,
                    ..line("scaled", "", [9.0; 3])
                },
                Line {
                    divisor: 10,
                    float: true,
                    ..line("flt", "", [2.5; 3])
                },
            ],
        );
        hosts
    }

    fn no_alerts() -> Alerts {
        Arc::new(|_| Vec::new())
    }

    fn config(sections: &[(&str, &[(&str, &str)])]) -> Config {
        let sections: Vec<Section> = sections
            .iter()
            .map(|(name, options)| Section {
                name: (*name).into(),
                options: options
                    .iter()
                    .map(|(n, v)| (n.to_string(), v.to_string()))
                    .collect(),
            })
            .collect();
        Config::from_sections(&sections, "test box")
    }

    fn graphite(source: &str, hosts: &Arc<Hosts>, window: Window) -> Vec<String> {
        let config = config(&[(
            "graphite:x",
            &[
                ("enabled", "yes"),
                ("data source", source),
                ("send charts matching", "test.*"),
            ],
        )]);
        let model = ModelSource::new(hosts.clone(), no_alerts());
        let batch = format_batch(&config.instances[0], &model, window, 0);
        sorted_records(std::str::from_utf8(&batch.body).unwrap())
    }

    /// The records of a graphite batch, with their tags in one order.
    fn sorted_records(body: &str) -> Vec<String> {
        let mut records: Vec<String> = body
            .lines()
            .map(|line| {
                let mut words = line.split(' ');
                let mut tags: Vec<&str> = words.next().unwrap().split(';').collect();
                tags[1..].sort_unstable();
                format!("{} {}", tags.join(";"), words.collect::<Vec<_>>().join(" "))
            })
            .collect();
        records.sort();
        records
    }

    fn pull(hosts: &Arc<Hosts>, alerts: Alerts, params: &[(&str, &str)]) -> String {
        let config = config(&[("prometheus:exporter", &[("send charts matching", "test.*")])]);
        let model = ModelSource::new(hosts.clone(), alerts);
        let host = model.view(hosts.localhost().unwrap());
        let request = PullRequest {
            params,
            client_ip: "127.0.0.1",
            // averages then cover the points of `T - 1` and `T`
            now_us: (T + 3).cast_unsigned() * 1_000_000,
        };
        let answer =
            AllMetrics::new(config.prometheus, "/nonexistent").answer(&model, &host, request);
        String::from_utf8(answer.body).unwrap()
    }

    #[test]
    fn collected_values_are_those_that_c_sent() {
        let window = Window {
            after: T - 2,
            before: T,
        };
        let got = graphite("as collected", &daemon(), window);
        let expected = sorted_records(include_str!("fixtures/graphite_http_raw.body"));
        assert_eq!(got, expected);
    }

    #[test]
    fn averages_and_sums_come_from_the_storage() {
        let hosts = daemon();
        // the engine steps three intervals back from the end of the window: the points of `T - 1` and `T`
        let window = Window {
            after: T + 1,
            before: T + 3,
        };
        for (source, factor) in [("average", 1.0), ("sum", 2.0)] {
            let got: Vec<(String, f64, Seconds)> = graphite(source, &hosts, window)
                .iter()
                .map(|record| {
                    let mut words = record.split(' ');
                    let name = words.next().unwrap().split(';').next().unwrap();
                    let value: f64 = words.next().unwrap().parse().unwrap();
                    let at = words.next().unwrap().parse().unwrap();
                    (name.replace("netdata.test_box.test.", ""), value, at)
                })
                .collect();
            let expected = [
                ("hetero.abs", 5.0),
                ("hetero.flt", 0.25),
                ("hetero.in_c", 4.0),
                ("hetero.scaled", 13.5),
                ("my_gauge.d.two", -7.0),
                ("my_gauge.dim_one", 10.0),
                ("rate.r1", 100.0),
                ("rate.r2", 8.0),
            ]
            .map(|(name, value)| (name.to_string(), value * factor, T));
            assert_eq!(got, expected, "{source}");
        }
    }

    #[test]
    fn shell_and_json_answers() {
        let hosts = daemon();
        let shell = pull(&hosts, no_alerts(), &[]);
        assert_eq!(shell, include_str!("fixtures/pull_shell.txt"));

        let json: serde_json::Value =
            serde_json::from_str(&pull(&hosts, no_alerts(), &[("format", "json")])).unwrap();
        let gauge = &json["test.gauge"];
        assert_eq!(gauge["name"], "test.my_gauge");
        assert_eq!(gauge["last_updated"], T);
        assert_eq!(gauge["dimensions"]["d-2"]["name"], "d.two");
        assert_eq!(json["test.rate"]["dimensions"]["r2"]["value"], 8.0);

        let alerts: Alerts = Arc::new(|host| {
            vec![Alert {
                chart: "test.gauge".into(),
                name: format!("of_{}", u8::from(host.is_localhost)),
                value: 2.0,
                units: "%".into(),
                status: "CLEAR".into(),
            }]
        });
        let shell = pull(&hosts, alerts, &[]);
        assert!(shell.contains("NETDATA_ALARM_TEST_GAUGE_OF_1_STATUS=\"CLEAR\""));
    }

    #[test]
    fn prometheus_has_labels_variables_and_only_live_charts() {
        let hosts = daemon();
        let host = hosts.localhost().unwrap();
        host.set_variable("my_var.x", 42.5);
        let params: &[(&str, &str)] = &[("format", "prometheus"), ("variables", "yes")];
        let answer = pull(&hosts, no_alerts(), params);
        assert!(answer.contains("netdata_my_var_x 42.5000000 "), "{answer}");
        assert!(answer.contains(
            "netdata_test_gauges_percentage_average{chart=\"test.my_gauge\",dimension=\"dim one\",\
             family=\"fam one\",room_no=\"a b:c:d\",unicode=\"café 1\"} 10.0000000"
        ));

        let chart = host.chart_by_id("test.gauge").unwrap();
        chart.set_obsolete(T);
        assert!(!pull(&hosts, no_alerts(), params).contains("test_gauges"));
        assert!(chart.revive(T));
        chart.set_dimension_obsolete(&chart.dimension("d1").unwrap());
        let answer = pull(&hosts, no_alerts(), params);
        assert!(answer.contains("dimension=\"d.two\""));
        assert!(!answer.contains("dimension=\"dim one\""));
    }
}
