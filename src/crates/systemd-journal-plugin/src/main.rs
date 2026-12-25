//! `systemd-journal.plugin`: the `systemd-journal` Function, which lets users view, search and
//! analyze the systemd journals of a host.

mod test_cli;

use std::process::ExitCode;

fn main() -> ExitCode {
    // Journal files are memory mapped, and may be truncated by others while they are read.
    if let Err(err) = journal_core::install_sigbus_handler() {
        eprintln!("failed to install the SIGBUS handler: {err}");
        return ExitCode::FAILURE;
    }

    match test_cli::TestCommand::parse(std::env::args_os().skip(1)) {
        Ok(Some(command)) => match test_cli::run(&command) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{err:#}");
                ExitCode::FAILURE
            }
        },
        Ok(None) => {
            eprintln!("{}", test_cli::USAGE);
            ExitCode::from(2)
        }
        Err(err) => {
            eprintln!("{err}\n{}", test_cli::USAGE);
            ExitCode::from(2)
        }
    }
}
