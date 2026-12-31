// SPDX-License-Identifier: GPL-3.0-or-later
//! The arguments: words that switch something on, or off with `no-` before them. A later one wins.

use local_sockets::{Directions, ProcessDetails, Query};

#[derive(Clone, Debug)]
pub struct Options {
    pub query: Query,
    /// Print all that is known of each socket.
    pub debug: bool,
    /// Print how long the steps took.
    pub report: bool,
}

#[derive(Debug)]
pub enum Action {
    Run(Options),
    /// With what the arguments before it have chosen.
    Help(Options),
    /// An argument that does not exist.
    Refuse(String),
}

pub fn parse(arguments: impl Iterator<Item = String>) -> Action {
    let mut options = Options {
        query: Query::listeners(),
        debug: false,
        report: false,
    };
    for argument in arguments {
        if matches!(argument.as_str(), "-h" | "--help") {
            return Action::Help(options);
        }
        let negated = ["no-", "not-", "non-"]
            .into_iter()
            .find_map(|prefix| argument.strip_prefix(prefix));
        if !apply(
            &mut options,
            negated.unwrap_or(&argument),
            negated.is_none(),
        ) {
            return Action::Refuse(argument);
        }
    }
    Action::Run(options)
}

/// Whether there is such an option.
fn apply(options: &mut Options, name: &str, on: bool) -> bool {
    let query = &mut options.query;
    match name {
        "tcp" => (query.tcp4, query.tcp6) = (on, on),
        "tcp4" => query.tcp4 = on,
        "tcp6" => query.tcp6 = on,
        "udp" => (query.udp4, query.udp6) = (on, on),
        "udp4" => query.udp4 = on,
        "udp6" => query.udp6 = on,
        "ipv4" => (query.tcp4, query.udp4) = (on, on),
        "ipv6" => (query.tcp6, query.udp6) = (on, on),
        "listening" => query.directions.listen = on,
        "local" => query.directions.local = on,
        "inbound" => query.directions.inbound = on,
        "outbound" => query.directions.outbound = on,
        "namespaces" | "ns" => query.namespaces = on,
        "mnl" => query.netlink = on,
        // once chose between two readers of the same files
        "procfile" => {}
        "report" => options.report = on,
        "debug" | "--debug" => {
            options.debug = true;
            query.directions = Directions {
                listen: true,
                inbound: true,
                outbound: true,
                local: true,
            };
            query.namespaces = true;
            query.processes = ProcessDetails {
                identity: true,
                command_line: true,
            };
        }
        _ => return false,
    }
    true
}

pub fn help(options: &Options) -> String {
    let query = &options.query;
    let current = [
        (query.udp4, "udp4"),
        (query.udp6, "udp6"),
        (query.tcp4, "tcp4"),
        (query.tcp6, "tcp6"),
        (query.directions.listen, "listening"),
        (query.directions.local, "local"),
        (query.directions.inbound, "inbound"),
        (query.directions.outbound, "outbound"),
        (query.namespaces, "namespaces"),
        (query.netlink, "mnl"),
        (options.report, "report"),
    ]
    .map(|(on, name)| format!("{}{name}", if on { "" } else { "no-" }))
    .join(" ");
    format!(
        "
 Netdata local-listeners
 Copyright 2018-2025 Netdata Inc.

 This program prints a list of all the processes that have a listening socket.
 It is used by Netdata to auto-detect the services running.

 Options:

    udp, udp4, udp6, tcp, tcp4, tcp6, ipv4, ipv6

 select the sockets to read.

    listening, local, inbound, outbound

 select them by their direction.

    namespaces

 also reads the sockets of containers.

    mnl

 asks the kernel over netlink, and reads the files in /proc/net only if that
 fails. With 'no-mnl' it always reads the files.

 Prepending any option with 'no-', 'not-' or 'non-' will disable them.

 Current options:

    {current}

 Option 'debug' enables all directions and provides a full dump of current
 sockets.

 Option 'report' reports timings per step while collecting and processing
 system information.

 DIRECTION DETECTION
 The program detects the direction of the sockets using these rules:

   - listening   are all the TCP sockets that are in listen state
                 and all UDP sockets that their remote IP is zero.

   - local       are all the non-listening sockets that either their source IP
                 or their remote IP are loopback addresses. Loopback addresses are
                 those in 127.0.0.0/8 and ::1. When IPv4 addresses are mapped
                 into IPv6, the program extracts the IPv4 addresses to check them.

                 Also, local are considered all the sockets that their remote
                 IP is one of the IPs that appear as local on another socket.

   - inbound     are all the non-listening and non-local sockets that their local
                 port is a port of another socket that is marked as listening.

   - outbound    are all the other sockets.

 Keep in mind that this kind of socket direction detection is not 100% accurate,
 and there may be cases (e.g. reusable sockets) that this code may incorrectly
 mark sockets as inbound or outbound.

 WARNING:
 This program looks at the open files of all processes to associate sockets with
 them. On very busy servers this is a lot of work, so we suggest to avoid running
 it often.
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(arguments: &str) -> Options {
        match parse(arguments.split_whitespace().map(str::to_owned)) {
            Action::Run(options) => options,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn by_default_everything_that_listens() {
        let query = run("").query;
        assert!(query.tcp4 && query.tcp6 && query.udp4 && query.udp6);
        assert!(query.namespaces && query.netlink);
        assert!(query.directions.listen && !query.directions.local);
        assert!(!query.directions.inbound && !query.directions.outbound);
    }

    #[test]
    fn the_arguments_of_the_service_discovery() {
        let query = run("no-udp6 no-local no-inbound no-outbound no-namespaces").query;
        assert!(query.tcp4 && query.tcp6 && query.udp4 && !query.udp6);
        assert!(query.directions.listen && !query.namespaces);
    }

    #[test]
    fn a_later_argument_wins() {
        let query = run("not-tcp tcp6 non-ipv6 udp6 no-ns").query;
        assert!(!query.tcp4 && !query.tcp6 && query.udp4 && query.udp6);
        assert!(!query.namespaces);
        let options = run("no-tcp debug no-local no-mnl procfile report");
        assert!(options.debug && options.report);
        assert!(!options.query.tcp4 && !options.query.netlink);
        assert!(options.query.directions.inbound && !options.query.directions.local);
    }

    #[test]
    fn help_shows_what_was_chosen_so_far() {
        let arguments = ["no-udp", "-h", "what"].map(str::to_owned);
        let Action::Help(options) = parse(arguments.into_iter()) else {
            panic!("no help");
        };
        assert!(help(&options).contains(" no-udp4 no-udp6 tcp4 tcp6 listening no-local "));
    }

    #[test]
    fn unknown_arguments_are_refused_as_they_were_given() {
        let Action::Refuse(argument) = parse(["no-what".to_owned()].into_iter()) else {
            panic!("accepted");
        };
        assert_eq!(argument, "no-what");
    }
}
