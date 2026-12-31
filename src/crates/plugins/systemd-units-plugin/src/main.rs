// SPDX-License-Identifier: GPL-3.0-or-later
//! `systemd-units.plugin`: the `systemd-list-units` Function, which shows the units that systemd
//! has loaded, with their states.
//!
//! The way of the data, for each call: `systemd` asks the manager over the system bus for the
//! list of units and then for a few properties of each, into `unit` records; `severity` judges
//! each record; `table` writes the response. Nothing is kept between calls, and nothing is
//! collected between them. `function` is what the Netdata plugin runtime calls.
//!
//! `debug-units` as the only argument prints one response and exits, to try it by hand. All other
//! arguments are ignored: the Agent gives its update frequency, which has no use here.

mod function;
mod severity;
mod systemd;
mod table;
mod unit;

use netdata_plugin_rt::PluginRuntime;
use std::process::ExitCode;

const PLUGIN_NAME: &str = "systemd-units.plugin";

fn main() -> ExitCode {
    netdata_plugin_rt::init_tracing_with_identifier(PLUGIN_NAME);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("cannot start the async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    let code = if std::env::args_os().skip(1).eq(["debug-units"]) {
        runtime.block_on(print_once())
    } else {
        runtime.block_on(serve())
    };
    // Dropping the runtime would wait for its read of stdin, which tokio cannot cancel.
    runtime.shutdown_background();
    code
}

async fn serve() -> ExitCode {
    let mut plugin = PluginRuntime::new(PLUGIN_NAME);
    plugin.register_result_handler(function::declaration(), function::ListUnits::default());
    match plugin.run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("{err}");
            ExitCode::FAILURE
        }
    }
}

async fn print_once() -> ExitCode {
    match function::units_response().await {
        Ok(response) => {
            println!("{response}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}
