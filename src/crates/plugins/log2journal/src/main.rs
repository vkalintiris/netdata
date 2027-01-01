// SPDX-License-Identifier: GPL-3.0-or-later
//! `log2journal` reads lines of a log on its standard input and writes entries in the systemd Journal Export Format
//! on its standard output, usually between `tail -F` and `systemd-cat-native`.
//!
//! The way of the data:
//!
//! - [`cli`] turns the arguments, and the YAML files that they name ([`config`]), into one [`config::Config`].
//! - [`input`] cuts the standard input into lines.
//! - [`job`] takes one line at a time: [`extract`] finds the fields of the line (PCRE2, JSON or logfmt), then the
//!   injections and the rewrite rules change them, and [`fields`] writes those that the filters let through,
//!   sorted by name.
//!
//! The output is collected and written whenever the program would otherwise wait for input, so a slow log is
//! delivered line by line and a busy one in blocks.

mod cli;
mod config;
mod extract;
mod fields;
mod help;
mod input;
mod job;
mod pattern;
mod report;
#[cfg(unix)]
mod sigpipe;
mod tail;
mod template;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

use report::report;
use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    system::die_on_closed_output();

    let config = match cli::parse(std::env::args_os()) {
        Ok(cli::Command::Run(config)) => *config,
        Ok(cli::Command::Help(program)) => {
            help::print(&program);
            return ExitCode::SUCCESS;
        }
        Err(failure) => {
            report(&failure.message);
            if let Some(program) = failure.help_for {
                help::print(&program);
            }
            return ExitCode::FAILURE;
        }
    };

    if config.show {
        // on stderr, so that it does not mix with the entries
        let _ = std::io::stderr().write_all(config::show::yaml(&config).as_bytes());
    }

    let mut job = match job::Job::new(config) {
        Ok(job) => job,
        Err(message) => {
            report(message);
            return ExitCode::FAILURE;
        }
    };

    match job.run(&mut std::io::stdin().lock(), &mut std::io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        // the reader of the output has gone away, where no signal ends the program for it
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
        Err(error) => {
            report(format_args!("log2journal: {error}"));
            ExitCode::FAILURE
        }
    }
}
