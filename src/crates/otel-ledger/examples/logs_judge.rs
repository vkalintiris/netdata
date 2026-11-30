//! Answer an `otel-logs` request offline, as the plugin's Function would,
//! over copies of a plugin's WAL and index directories. A development tool:
//! it records the answers of the current query code so that a later change
//! can be checked against them byte for byte, and it times the request.
//!
//! ```text
//! cargo build --profile profiling -p otel-ledger --example logs_judge
//! logs_judge --wal-dir <dir> --sfst-dir <dir> --request <file.json> [--tenant <t>] [--repeat N]
//! ```
//!
//! Each base directory holds one subdirectory per tenant. The inputs are
//! only read (see `otel_ledger::offline`). stdout gets the response bytes
//! of the last run and nothing else; stderr gets one line per run:
//! `judge sources=<n> wall_ms=<ms> bytes=<len>`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(about = "Answer an otel-logs request offline, as the plugin would")]
struct Args {
    /// Base WAL directory, with one subdirectory per tenant.
    #[arg(long)]
    wal_dir: PathBuf,
    /// Base index (SFST) directory, with one subdirectory per tenant.
    #[arg(long)]
    sfst_dir: PathBuf,
    /// Load only this tenant (default: every tenant directory). The
    /// request's own `tenant` field still selects what is queried.
    #[arg(long)]
    tenant: Option<String>,
    /// The request payload, as the otel-logs Function receives it.
    #[arg(long)]
    request: PathBuf,
    /// Answer the request this many times in one process.
    #[arg(long, default_value_t = 1)]
    repeat: u32,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(tracing::Level::WARN)
        .init();

    let args = Args::parse();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("judge error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> anyhow::Result<()> {
    let payload = std::fs::read(&args.request)?;

    let (judge, stats) = otel_ledger::offline::LogsJudge::open(
        &args.wal_dir,
        &args.sfst_dir,
        args.tenant.as_deref(),
    )?;
    eprintln!(
        "judge opened tenants={} sfst_files={} wal_files={} wal_skipped={}",
        stats.tenants, stats.sfst_files, stats.wal_files, stats.wal_skipped
    );

    // The plugin's runtime: multi-threaded, one worker thread per CPU.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let mut last = Vec::new();
    for _ in 0..args.repeat.max(1) {
        let start = std::time::Instant::now();
        let answer = runtime.block_on(judge.answer(&payload))?;
        let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "judge sources={} wall_ms={wall_ms:.3} bytes={}",
            answer.sources,
            answer.bytes.len()
        );
        last = answer.bytes;
    }

    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&last)?;
    stdout.flush()?;
    Ok(())
}
