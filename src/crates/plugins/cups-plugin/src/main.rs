// SPDX-License-Identifier: GPL-3.0-or-later

//! `cups.plugin`: printers and jobs of a CUPS server, as charts.
//!
//! Each round asks the server two things over IPP, without libcups:
//!
//! 1. `server` decides which server, as CUPS clients do (`client.conf`, `CUPS_SERVER`, ...).
//! 2. `collector` has `client` send `CUPS-Get-Printers` and `Get-Jobs` (`ipp` is the wire
//!    format) over `http` on a `connection`, with `tls` and `auth` where the server wants them.
//! 3. `model` counts what came back.
//! 4. `charts` shows the counts: four charts of the server, two of each destination.
//!
//! A server that answers badly gives a gap. One that is gone ends the program with a failure, so
//! that the daemon starts it again if it had ever collected.

#![forbid(unsafe_code)]

mod auth;
mod charts;
mod client;
mod collector;
mod connection;
mod http;
mod ipp;
mod model;
mod server;
mod tls;

use nd_plugin::{About, run};

const ABOUT: About = About {
    name: "cups.plugin",
    summary: "Printers and jobs of a CUPS server",
    options: "  -d                      accepted for old configurations\n",
    // what CUPS clients read to choose their server
    variables: &[
        "CUPS_ENCRYPTION",
        "CUPS_SERVER",
        "CUPS_SERVERROOT",
        "CUPS_STATEDIR",
        "CUPS_USER",
        "HOME",
        "IPP_PORT",
        "USER",
    ],
    ..About::DEFAULT
};

fn main() {
    run(&ABOUT, |mut plugin| {
        plugin.arguments(|argument, _| Ok(argument == "-d"))?;

        let host = server::Host::new(plugin.environment.clone());
        let shared = collector::Shared {
            server: server::Server::discover(&host),
            host,
        };
        plugin.collect(&[collector::MODULE], shared)
    })
}
