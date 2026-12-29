// SPDX-License-Identifier: GPL-3.0-or-later
//! StatsD: metrics that applications send.
//!
//! - Needs: `[statsd]`, the files of `statsd.d`, and the data model for the charts.
//! - Gives: nothing.
//! - Start: after the model. Stop: [`Step::CollectorsStreaming`].

use std::sync::Arc;
use std::time::Duration;

use nd_model::Host;
use nd_model::collect::Now;
use nd_statsd::{Apps, HostCharts, Server, Statsd};
use parking_lot::Mutex;

use crate::frame::Parts;
use crate::settings::Settings;
use crate::shutdown::Step;
use crate::status::now_s;

pub async fn start(parts: &mut Parts, settings: &Settings, localhost: &Arc<Host>) {
    let Some(options) = settings.statsd() else {
        return;
    };
    let server = match Server::bind(&options) {
        Ok(server) => server,
        Err(e) => {
            tracing::error!("STATSD: {e}");
            return;
        }
    };
    let every = Duration::from_secs(options.update_every.into());
    let dirs = &settings.directories;
    let (user, stock) = (dirs.config.clone(), dirs.stock_config.clone());
    let loaded =
        tokio::task::spawn_blocking(move || Statsd::new(options, Apps::load(&user, &stock)));
    let Ok(statsd) = loaded.await else {
        nd_log::fatal!("statsd panicked");
    };
    let statsd = Arc::new(Mutex::new(statsd));

    let received = statsd.clone();
    parts.task(Step::CollectorsStreaming, "statsd", |stopping| async move {
        tokio::select! {
            () = stopping.cancelled() => {}
            result = server.run(received) => {
                if let Err(e) = result {
                    tracing::error!("STATSD: the server ended: {e}");
                }
            }
        }
    });
    let mut charts = HostCharts::new(localhost.clone());
    parts.every_blocking(
        Step::CollectorsStreaming,
        "statsd charts",
        every,
        move || {
            // collected without the lock: the server must not wait for the charts
            let flushed = statsd.lock().flush(now_s());
            charts.apply(&flushed, Now::read());
        },
    );
}
