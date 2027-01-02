// SPDX-License-Identifier: GPL-3.0-or-later
//! `allmetrics`: the formats, their counting, and the end of a scrape whose client left.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nd_api::endpoints::*;
use nd_api::*;
use nd_base::Algorithm;
use nd_exporting::{
    AllMetrics, Chart, ChartInfo, Collected, Config, Dimension, DimensionInfo, Label, Latest,
    Source,
};
use nd_http::{ContentType, Response};
use nd_storage::Metric;
use serde_json::Value;

use crate::support::{Nodes, agent, anonymous, send, site, text};

/// Charts with one dimension, as the chart of the comparison with C.
#[derive(Clone, Copy)]
struct Charts {
    count: usize,
    /// How many charts were read.
    read: &'static AtomicUsize,
    /// How long it takes to read one.
    pause: Duration,
}

static UNCOUNTED: AtomicUsize = AtomicUsize::new(0);

const ONE: Charts = Charts {
    count: 1,
    read: &UNCOUNTED,
    pause: Duration::ZERO,
};

impl Source for Charts {
    type Host = Charts;
    fn hosts(&self) -> Vec<Charts> {
        vec![*self]
    }
}

impl nd_exporting::Host for Charts {
    type Chart = Charts;
    fn info(&self) -> nd_exporting::HostInfo<'_> {
        nd_exporting::HostInfo {
            hostname: "fxhost",
            program_name: "netdata",
            program_version: "v2",
            machine_guid: "e391e888-05c2-4aac-87f4-3ac26686f301",
            is_localhost: true,
        }
    }
    fn labels(&self, _: &mut dyn FnMut(Label<'_>)) {}
    fn variables(&self) -> Vec<(String, f64)> {
        Vec::new()
    }
    fn charts(&self) -> Vec<Charts> {
        vec![*self; self.count]
    }
}

impl Chart for Charts {
    type Dimension = Charts;
    fn info(&self) -> ChartInfo<'_> {
        ChartInfo {
            id: "fx.c",
            name: "fx.c",
            type_id: "fx",
            family: "fx",
            context: "fx.c",
            units: "x",
            title: "c",
            module: "",
            update_every: 1,
            obsolete: false,
            hidden: false,
            memory_none: false,
        }
    }
    fn labels(&self, _: &mut dyn FnMut(Label<'_>)) {}
    fn dimensions(&self) -> Vec<Charts> {
        std::thread::sleep(self.pause);
        self.read.fetch_add(1, Relaxed);
        vec![*self]
    }
}

impl Dimension for Charts {
    fn info(&self) -> DimensionInfo<'_> {
        DimensionInfo {
            id: "d",
            name: "d",
            algorithm: Algorithm::Absolute,
            multiplier: 1,
            divisor: 1,
            float: false,
            hidden: false,
            obsolete: false,
        }
    }
    fn latest(&self) -> Latest {
        Latest {
            collected: Collected::Integer(278),
            // only what was collected since the last scrape is shown as collected
            collected_time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_micros() as u64,
            stored: 278.0,
        }
    }
    fn metric(&self) -> Option<&dyn Metric> {
        None
    }
}

fn endpoint(source: Charts) -> AllMetricsEndpoint<Charts> {
    let metrics = AllMetrics::new(
        Config::load("/nonexistent".as_ref(), "/nonexistent".as_ref(), "fxhost").prometheus,
        "/nonexistent",
    );
    AllMetricsEndpoint {
        metrics,
        source: Arc::new(source),
    }
}

fn all_metrics(source: Charts) -> Site {
    let router = Router::new().on(Endpoint::AllMetrics, endpoint(source));
    site(Nodes(vec![agent()]), router)
}

#[derive(Default)]
struct Scraped(Mutex<Vec<ScrapeFormat>>);

impl Scrapes for Scraped {
    fn scraped(&self, format: ScrapeFormat) {
        self.0.lock().unwrap().push(format);
    }
}

#[test]
fn each_scrape_is_counted_by_its_format() {
    let scraped = Arc::new(Scraped::default());
    let counted = CountedAllMetrics {
        metrics: endpoint(ONE),
        scrapes: scraped.clone(),
    };
    let router = Router::new().on(Endpoint::AllMetrics, counted);
    let site = site(Nodes(vec![agent()]), router);
    for query in ["", "?format=shell", "?format=json", "?format=nope"] {
        send(&site, &anonymous(&format!("/api/v1/allmetrics{query}")));
    }
    use ScrapeFormat::{Json, Prometheus, Shell};
    assert_eq!(*scraped.0.lock().unwrap(), [Shell, Shell, Json, Prometheus]);
}

#[test]
fn all_metrics_end_when_the_client_leaves() {
    const CHARTS: usize = 100_000;
    static READ: AtomicUsize = AtomicUsize::new(0);
    let site = all_metrics(Charts {
        count: CHARTS,
        read: &READ,
        // some formats are watched by a thread that looks now and then: the work has to last that long
        pause: Duration::from_millis(1),
    });
    for format in ["shell", "json", "prometheus", "prometheus_all_hosts"] {
        READ.store(0, Relaxed);
        // it leaves after ten charts
        let gone = || READ.load(Relaxed) >= 10;
        let control = Control {
            deadline: None,
            gone: Some(&gone),
        };
        let mut resp = Response::default();
        let req = anonymous(&format!("/api/v1/allmetrics?format={format}"));
        site.serve_cloud(&req, control, &mut resp);
        assert_eq!(resp.code, 499, "{format}");
        let read = READ.load(Relaxed);
        assert!((10..CHARTS / 2).contains(&read), "{format}: {read} read");
    }
}

#[cfg(target_os = "linux")]
fn resident_bytes() -> usize {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
    let pages: usize = statm.split(' ').nth(1).unwrap().parse().unwrap();
    pages * 4096
}

#[cfg(target_os = "linux")]
#[test]
fn the_names_of_servers_are_not_kept() {
    // the memory of the whole process is looked at
    nd_test::alone!(names_of_servers_grow_no_memory);
}

#[cfg(target_os = "linux")]
fn names_of_servers_grow_no_memory() {
    let site = all_metrics(ONE);
    let before = resident_bytes();
    for n in 0..400 {
        let name = format!("{n}{}", "s".repeat(900_000));
        let url = format!("/api/v1/allmetrics?format=prometheus&server={name}");
        assert_eq!(send(&site, &anonymous(&url)).code, 200);
    }
    let grown = resident_bytes().saturating_sub(before);
    // the names are 360 MB
    assert!(grown < 180_000_000, "{grown} bytes");
}

#[test]
fn allmetrics_in_every_format_with_the_types_of_c() {
    let site = all_metrics(ONE);
    let ask = |query: &str| send(&site, &anonymous(&format!("/api/v1/allmetrics{query}")));

    for query in ["", "?format=shell"] {
        let resp = ask(query);
        assert_eq!(
            (resp.code, resp.content_type),
            (200, ContentType::TextPlain)
        );
        assert!(
            text(&resp).contains("NETDATA_FX_C_D=\"278\"      # x\n"),
            "{}",
            text(&resp)
        );
        assert!(!resp.cacheable);
    }
    let resp = ask("?format=json");
    assert_eq!((resp.code, resp.content_type), (200, ContentType::Json));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["fx.c"]["dimensions"]["d"]["value"], 278.0);
    for format in ["prometheus", "prometheus_all_hosts"] {
        let resp = ask(&format!("?format={format}&data=as-collected"));
        assert_eq!(
            (resp.code, resp.content_type),
            (200, ContentType::Prometheus)
        );
        assert!(
            text(&resp).starts_with("netdata_info{instance=\"fxhost\""),
            "{}",
            text(&resp)
        );
        assert!(
            text(&resp).contains("netdata_fx_c{chart=\"fx.c\",dimension=\"d\",family=\"fx\""),
            "{}",
            text(&resp)
        );
    }
    let resp = ask("?format=nope");
    assert_eq!(
        (resp.code, resp.content_type),
        (400, ContentType::TextPlain)
    );
    assert_eq!(
        text(&resp).trim_end(),
        "Which format? 'shell', 'prometheus', 'prometheus_all_hosts' and 'json' are currently supported."
    );
}
