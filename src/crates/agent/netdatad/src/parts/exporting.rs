// SPDX-License-Identifier: GPL-3.0-or-later
//! Metrics to other databases: `nd-exporting`.
//!
//! - Needs: exporting.conf, the model, and the alerts of [`health`](super::health) for the shell format of `allmetrics`.
//! - Gives: the configuration of `/api/v1/allmetrics` and what `/api/v1/info` says of it.
//! - Runs: one future, which sends. Its reports go to a blocking thread, which makes charts of them.
//! - Start: after the model. Stop: [`Step::ExportersHealthWeb`], by dropping the future: what waits is lost, as in C.

use std::path::Path;
use std::sync::{Arc, mpsc};

use nd_collect::HostSink;
use nd_config::Config as File;
use nd_exporting::{
    Config, CpuTime, Environment, Instance, ModelSource, Report, Section, run,
    tls_without_verification,
};
use nd_model::Host;
use nd_pulse::ExportingCharts;

use crate::frame::Parts;
use crate::shutdown::Step;

/// exporting.conf, that of the user or else the stock one.
pub fn configuration(user: &Path, stock: &Path, hostname: &str) -> Config {
    let file = File::new();
    if !file.load(&user.join("exporting.conf"), false) {
        file.load(&stock.join("exporting.conf"), false);
    }
    let shared = ["exporting:global", "prometheus:exporter"].map(|name| Section {
        name: name.to_owned(),
        options: file.read_section(name),
    });
    // the file has them as `[connector:instance]`
    let instances = file
        .connector_instances()
        .into_iter()
        .map(|(connector, instance)| Section {
            name: format!("{connector}:{instance}"),
            options: file.read_section(&instance),
        });
    let sections: Vec<Section> = shared.into_iter().chain(instances).collect();
    Config::from_sections(&sections, hostname)
}

enum Told {
    Instance(Report),
    /// The time of what is done for all instances together.
    Cpu(CpuTime),
}

/// Makes the charts of the exporters until there are no more reports.
fn chart(reports: &mpsc::Receiver<Told>, localhost: Arc<Host>) {
    let update_every = localhost.info().update_every;
    let sink = HostSink::new(localhost);
    let mut charts = ExportingCharts::default();
    for report in reports {
        match report {
            Told::Instance(report) => charts.update(&sink, &report),
            Told::Cpu(time) => charts.update_main(&sink, time, update_every),
        }
    }
}

/// Starts the exporters that are configured. Without `netdata pulse` of `[plugins]` they have no charts of their own.
pub fn start(
    parts: &mut Parts,
    instances: Vec<Instance>,
    source: Arc<ModelSource>,
    localhost: &Arc<Host>,
    has_charts: bool,
) {
    if instances.is_empty() {
        return;
    }
    let tls = match tls_without_verification() {
        Ok(tls) => tls,
        Err(e) => {
            tracing::error!("EXPORTING: nothing is exported, as TLS does not work: {e}");
            return;
        }
    };
    let (tell, reports) = mpsc::channel();
    // without charts nobody listens
    let tell = move |told| {
        if has_charts {
            // the charts end after the exporters
            let _ = tell.send(told);
        }
    };
    let tell_cpu = tell.clone();
    let environment = Environment {
        update_every: localhost.info().update_every,
        tls,
        report: Arc::new(move |report| tell(Told::Instance(report))),
        report_cpu: Arc::new(move |time| tell_cpu(Told::Cpu(time))),
    };
    let localhost = localhost.clone();
    parts.task(
        Step::ExportersHealthWeb,
        "exporters",
        |stopping| async move {
            let charts = tokio::task::spawn_blocking(move || chart(&reports, localhost));
            tokio::select! {
                () = stopping.cancelled() => {}
                () = run(instances, source, environment) => {}
            }
            // the sender of the reports is gone with the exporters
            let _ = charts.await;
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_of_the_user_comes_before_the_stock_one() {
        let dir = tempfile::tempdir().unwrap();
        let (user, stock) = (dir.path().join("user"), dir.path().join("stock"));
        let write = |directory: &Path, name: &str| {
            std::fs::create_dir(directory).unwrap();
            let text = format!(
                "[exporting:global]\nenabled = yes\n[json:http:{name}]\nenabled = yes\ndestination = localhost\n"
            );
            std::fs::write(directory.join("exporting.conf"), text).unwrap();
        };
        let names = || {
            let read = configuration(&user, &stock, "box");
            assert!(read.enabled);
            let names = read.instances.into_iter().map(|instance| instance.name);
            names.collect::<Vec<_>>()
        };
        write(&stock, "stock");
        assert_eq!(names(), ["stock"]);
        write(&user, "own");
        assert_eq!(names(), ["own"]);
    }
}
