//! `systemd-journal.plugin`: the `systemd-journal` Function, which lets users view, search and
//! analyze the systemd journals of a host.

mod arguments;
mod directories_config;
mod files;
mod function;
mod host;
mod test_cli;
mod watcher;

use anyhow::{Context, Result};
use files::JournalFiles;
use journal::netdata::{NetdataFunctionRunOptions, NetdataJournalFunction};
use netdata_plugin_protocol::Message;
use netdata_plugin_rt::PluginRuntime;
use serde_json::json;
use std::process::ExitCode;
use std::sync::Arc;

fn main() -> ExitCode {
    // Journal files are memory mapped, and may be truncated by others while they are read.
    if let Err(err) = journal_core::install_sigbus_handler() {
        eprintln!("failed to install the SIGBUS handler: {err}");
        return ExitCode::FAILURE;
    }

    let result = match test_cli::TestCommand::parse(std::env::args_os().skip(1)) {
        Ok(Some(command)) => test_cli::run(&command),
        // The Agent gives its update frequency as an argument, which has no use here.
        Ok(None) => run_plugin(),
        Err(err) => {
            eprintln!("{err}\n{}", test_cli::USAGE);
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("{err:#}");
            eprintln!("{err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run_plugin() -> Result<()> {
    netdata_plugin_rt::init_tracing_with_identifier("systemd-journal.plugin");
    let files = Arc::new(JournalFiles::new(host::prefix_from_environment()?));
    if !files.directories().iter().any(|path| path.is_dir()) {
        tracing::info!("unable to locate journal data directories, exiting");
        println!("DISABLE");
        return Ok(());
    }
    if std::env::args().skip(1).eq(["debug"]) {
        return print_sample_query(&files);
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(function::MAX_CONCURRENT_QUERIES + 2)
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let result = runtime.block_on(serve(files));
    // Dropping the runtime would wait for its read of stdin, which tokio cannot cancel.
    runtime.shutdown_background();
    result
}

async fn serve(files: Arc<JournalFiles>) -> Result<()> {
    let watcher =
        watcher::start(Arc::clone(&files)).context("cannot start the thread for the files")?;
    let mut runtime = PluginRuntime::new("systemd-journal.plugin");
    runtime.register_result_handler(
        function::declaration(),
        function::SystemdJournalFunction::new(Arc::clone(&files)),
    );
    runtime.register_undeclared_handler(
        "config",
        directories_config::DirectoriesConfig { files, watcher },
    );
    let declaration = Message::ConfigDeclaration(Box::new(directories_config::declaration()));
    runtime.writer().lock().await.send(declaration).await?;
    runtime.run().await?;
    Ok(())
}

/// `debug`: prints the response of a query over the last 100 days. The support bundle uses it to
/// find out why journals cannot be read.
fn print_sample_query(files: &JournalFiles) -> Result<()> {
    files.rescan(&mut |_| {});
    let request = json!({"after": -8_640_000, "last": 200, "facets": []});
    let mut state = files::QueryState(files);
    let options = NetdataFunctionRunOptions {
        state: Some(&mut state),
        ..NetdataFunctionRunOptions::from_timeout_seconds(600)
    };
    let response = NetdataJournalFunction::systemd_journal_plugin_compatible()
        .run_files_request_json(files.paths(), &request, options)?;
    println!("{}", serde_json::to_string(&response)?);
    Ok(())
}
