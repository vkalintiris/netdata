// SPDX-License-Identifier: GPL-3.0-or-later
//! `nfacct.plugin`: netfilter accounting objects and connection tracking, as charts.
//!
//! The kernel is asked over netfilter netlink ([`kernel`]), which needs `CAP_NET_ADMIN`, so the
//! program is installed setuid root. It is asked for three things: the accounting objects
//! ([`nfacct`]), and the statistics of connections and of expectations ([`conntrack`]).
//!
//! [`collector`] asks at each tick and fills the [`charts`]. Each of the three is a [`source`] of its
//! own, which is given up when the kernel refuses it; without any of them the plugin disables
//! itself. Everything else is `nd-plugin`.

#![forbid(unsafe_code)]

mod charts;
mod collector;
mod conntrack;
mod kernel;
mod nfacct;
mod source;

use nd_plugin::{About, Unknown, run};

const ABOUT: About = About {
    name: "nfacct.plugin",
    summary: "Netfilter accounting objects and connection tracking",
    // the daemon passes on the "command options" of netdata.conf, whatever they are
    unknown: Unknown::Ignore,
    ..About::DEFAULT
};

fn main() {
    run(&ABOUT, |mut plugin| {
        plugin.arguments(|_, _| Ok(false))?;
        plugin.collect(&[collector::MODULE], ())
    })
}
