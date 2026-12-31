// SPDX-License-Identifier: GPL-3.0-or-later
//! Prints the programs that listen on this host, for service discovery.
//!
//! go.d.plugin runs it every two minutes and looks for services that it can monitor. For each listener there is a line on
//! the standard output, `protocol|address|port|command line`:
//!
//! ```text
//! TCP|127.0.0.1|5432|/usr/bin/postgres -D /var/lib/postgres
//! TCP46|*|80|nginx: master process /usr/sbin/nginx
//! ```
//!
//! The library `local-sockets` does the work. Here are the arguments (`options`) and the output (`output`). Messages for
//! people go to the standard error output.
//!
//! It is installed setuid root, since only root sees the files of all processes. So the user who runs it is not trusted:
//!
//! - Arguments only choose what is printed.
//! - Of the environment one variable is read, and all are removed before anything else runs (`environment`).
//! - That variable is a path. The library follows no link in it, and takes it only if the kernel's `/proc` is there.
//! - No other program is started, so descriptors that the caller left open go nowhere.

mod environment;
mod options;
mod output;

use std::io::{self, BufWriter, Write};
use std::process::ExitCode;

use options::{Action, Options};

fn main() -> ExitCode {
    // for a container that has the root directory of its host mounted
    let Some(host_prefix) = environment::take("NETDATA_HOST_PREFIX") else {
        eprintln!("local-listeners: cannot clear the environment");
        return ExitCode::FAILURE;
    };
    let arguments = std::env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned());
    match options::parse(arguments) {
        Action::Help(options) => {
            eprint!("{}", options::help(&options));
            ExitCode::FAILURE
        }
        Action::Refuse(argument) => {
            eprintln!("Unknown parameter {argument}");
            ExitCode::FAILURE
        }
        Action::Run(mut options) => {
            options.query.host_prefix = host_prefix.into();
            run(&options)
        }
    }
}

fn run(options: &Options) -> ExitCode {
    let snapshot = match options.query.run() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            eprintln!("local-listeners: {error}");
            return ExitCode::FAILURE;
        }
    };
    for warning in &snapshot.report.warnings {
        eprintln!("local-listeners: {warning}");
    }

    let mut out = BufWriter::new(io::stdout().lock());
    let written = snapshot
        .sockets
        .iter()
        .try_for_each(|socket| {
            if options.debug {
                output::write_details(&mut out, socket)
            } else {
                output::write_listener(&mut out, socket)
            }
        })
        .and_then(|()| out.flush());

    if options.debug {
        output::print_processor_time();
    }
    if options.report {
        output::print_report(&snapshot);
    }
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("local-listeners: cannot write: {error}");
            ExitCode::FAILURE
        }
    }
}
