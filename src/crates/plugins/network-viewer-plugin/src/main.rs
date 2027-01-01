// SPDX-License-Identifier: GPL-3.0-or-later
//! `network-viewer.plugin`: who on this host talks to whom.
//!
//! It offers Functions, and does nothing until somebody calls one:
//!
//! | Function | Shows | Module |
//! |---|---|---|
//! | `network-connections` | a table of the sockets | [`connections`] |
//! | `topology:network-connections` | the same sockets as a graph of processes and their peers | [`topology`] |
//! | `dns-queries` | the DNS queries of this host; only on Linux | `system::linux` |
//! | `network-protocols` | what TCP and UDP do; on FreeBSD and Windows | `system::freebsd`, `system::windows` |
//!
//! The way of the data, for each call:
//!
//! ```text
//! kernel ──▶ local-sockets ──▶ sockets with processes ─┬─▶ connections ──▶ table
//! apps.plugin ──▶ lookup ──▶ cgroups ──▶ cgroup ───────┤
//! ebpf-go.plugin ──▶ ebpf::SocketRates ────────────────┴─▶ topology ─────▶ graph
//! ebpf-go.plugin ──▶ ebpf::dns_queries ──────────────────▶ dns_queries ──▶ table
//! ```
//!
//! [`functions::Sources`] has all sources. What only one system has is in [`system`]: without cgroups and eBPF, answers say
//! nothing of them. The only charts are about the lookups themselves.
//!
//! The program has rights that its caller may not have, to see the sockets of all processes and containers. The caller
//! gives it the environment, the arguments and what comes on stdin; `nd-plugin` takes care of the first.
//!
//! `--test <function>` and `debug` answer on stdout and end, see [`once`].

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod cell;
mod cgroup;
mod command_line;
mod connections;
mod ebpf;
mod functions;
mod host;
mod limits;
// it reads nothing, so its tests run everywhere
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[path = "system/windows/network_protocols.rs"]
mod network_protocols;
mod once;
#[cfg(test)]
mod samples;
#[cfg(test)]
mod schema;
mod services;
mod system;
mod table;
mod topology;
mod words;

use std::sync::Arc;

use command_line::Task;
use functions::Sources;
use nd_plugin::*;

const ABOUT: About = About {
    name: "network-viewer.plugin",
    summary: "The network connections of this host, as a table and as a topology",
    options: "  --test FUNCTION [--timeout SECONDS]\n                          answer one call on stdout; see --test --help\n",
    // it has always taken what it does not know, and words after the interval come from netdata.conf
    unknown: Unknown::IgnoreAfterFirst,
    ..About::DEFAULT
};

/// Answers that are remembered about the cgroups of processes.
const KEPT_LOOKUPS: i64 = 8192;

fn main() {
    let arguments: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let task = match command_line::parse(&arguments) {
        Ok(task) => task,
        Err(reason) => {
            if !reason.is_empty() {
                eprintln!("{reason}");
            }
            eprintln!("{}", command_line::usage());
            std::process::exit(2);
        }
    };
    // before `run`, which on Windows takes stdin away from all but the plugin itself
    let payload = match &task {
        Task::Test(test) if test.name == topology::NAME => {
            Some(command_line::read_payload(std::io::stdin().lock()))
        }
        _ => None,
    };
    run(&ABOUT, |mut plugin| {
        let kept = match plugin.read_options("netdata.conf") {
            true => {
                let options = Section::new(plugin.options.clone(), "plugin:network-viewer");
                options.number("apps lookup cache size", KEPT_LOOKUPS)
            }
            false => KEPT_LOOKUPS,
        };
        let kept = kept.clamp(1, 65_536) as usize;
        let sources = Sources::new(plugin.host_prefix.clone(), &plugin.environment, kept);
        let sources = Arc::new(sources.map_err(End::failed)?);
        match task {
            Task::Test(test) => once::test(&plugin, &sources, &test, payload),
            Task::Debug => once::debug(&plugin, &sources),
            Task::Collect => {
                plugin.arguments(|_, _| Ok(false))?;
                plugin
                    .collect_and_answer(system::MODULES, sources, |setup| setup.shared.functions())
            }
        }
    })
}
