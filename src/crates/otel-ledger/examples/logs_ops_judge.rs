//! Answer questions of the `otel-logs` operations offline, as the plugin's
//! Function would, over copies of a plugin's WAL and index directories. A
//! development tool: it records the answers of the operations' reference
//! corpus (`otel_ledger::offline::ops_judge`) so that a later change can be
//! checked against them byte for byte, and it times questions walked to
//! their end with their calls counted.
//!
//! ```text
//! cargo build --profile profiling -p otel-ledger --example logs_ops_judge
//! logs_ops_judge --wal-dir <dir> --sfst-dir <dir> [--tenant <t>] [--paced] [--unmasked] [--repeat N] [--max-calls N] --request <file>...
//! ```
//!
//! Without `--paced` the operations' budgets are fixed so that answers do
//! not depend on the machine's pace (the corpus); with it they are the
//! plugin's (timings). stdout gets the recorded answers of the last round,
//! one line per call (with `--unmasked`, as they were given: a continuation
//! taken from such an answer keeps its pace); stderr gets one line per call,
//! `ops q=<file> round=<r> call=<n> wall_ms=<ms> bytes=<len> files=<n> ...`,
//! and one per question and round, `ops q=<file> round=<r> calls=<n>
//! first_ms=<ms> whole_ms=<ms> bytes=<len> files=<n>` (`files`: what the
//! handler's progress counted as handed to its readers). A call's time is
//! the handler's, without the serialization of its answer; `whole_ms` adds
//! the calls' times.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use otel_ledger::offline::ops_judge;

#[derive(Parser)]
#[command(about = "Answer questions of the otel-logs operations offline")]
struct Args {
    /// Base WAL directory, with one subdirectory per tenant.
    #[arg(long)]
    wal_dir: PathBuf,
    /// Base index (SFST) directory, with one subdirectory per tenant.
    #[arg(long)]
    sfst_dir: PathBuf,
    /// Load only this tenant (default: every tenant directory).
    #[arg(long)]
    tenant: Option<String>,
    /// The plugin's budgets instead of the fixed ones of the corpus.
    #[arg(long)]
    paced: bool,
    /// Print the answers as they were given, with nothing masked.
    #[arg(long)]
    unmasked: bool,
    /// Walk each question this many times in one process.
    #[arg(long, default_value_t = 1)]
    repeat: u32,
    /// Stop every walk after this many calls (a question asks at most its
    /// own `pages`).
    #[arg(long)]
    max_calls: Option<usize>,
    /// Question files, walked in order.
    #[arg(long = "request", required = true)]
    requests: Vec<PathBuf>,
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
            eprintln!("ops error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> anyhow::Result<()> {
    let mut questions = Vec::new();
    for path in &args.requests {
        let mut question = ops_judge::Question::parse(&std::fs::read(path)?)
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        if let Some(max) = args.max_calls
            && (question.pages == 0 || question.pages > max)
        {
            question.pages = max;
        }
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        questions.push((name, question));
    }

    let start = std::time::Instant::now();
    let (judge, stats) = otel_ledger::offline::LogsJudge::open(
        &args.wal_dir,
        &args.sfst_dir,
        args.tenant.as_deref(),
    )?;
    let judge = if args.paced {
        judge
    } else {
        judge.with_fixed_budgets()
    };
    eprintln!(
        "ops opened tenants={} sfst_files={} wal_files={} wal_skipped={} open_ms={:.0}",
        stats.tenants,
        stats.sfst_files,
        stats.wal_files,
        stats.wal_skipped,
        start.elapsed().as_secs_f64() * 1000.0
    );

    // The plugin's runtime: multi-threaded, one worker thread per CPU.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let mut stdout = std::io::stdout().lock();
    let mut failed = 0;
    for (name, question) in &questions {
        let rounds = args.repeat.max(1);
        for round in 1..=rounds {
            let mut recorded: Vec<Vec<u8>> = Vec::new();
            let mut first_ms = None;
            let mut bytes = 0;
            let mut files = 0;
            // The calls' own times added: the recording between calls is
            // not part of the question.
            let mut whole_ms = 0.0;
            let walked = runtime.block_on(ops_judge::walk(&judge, question, |call| {
                let ms = call.wall.as_secs_f64() * 1000.0;
                first_ms.get_or_insert(ms);
                whole_ms += ms;
                files += call.files;
                bytes += call.bytes.len();
                let status = &call.answer["status"];
                eprintln!(
                    "ops q={name} round={round} call={} wall_ms={ms:.1} bytes={} files={} rows={} complete={} covered={} issues={}",
                    recorded.len() + 1,
                    call.bytes.len(),
                    call.files,
                    call.answer["rows"].as_array().map_or(0, Vec::len),
                    status["complete"],
                    status["covered"],
                    status["issues"],
                );
                // A refusal and the existing request have no parsed answer.
                let given = (args.unmasked && !call.answer.is_null())
                    .then(|| serde_json::to_vec(&call.answer).ok())
                    .flatten();
                recorded.push(given.unwrap_or_else(|| call.bytes.clone()));
            }));
            // A walk that fails (one that stops moving, a refused call) is
            // said, and the next question is walked.
            let calls = match walked {
                Ok(calls) => calls,
                Err(e) => {
                    failed += 1;
                    eprintln!("ops q={name} round={round} error={e:#}");
                    continue;
                }
            };
            eprintln!(
                "ops q={name} round={round} calls={calls} first_ms={:.1} whole_ms={whole_ms:.1} bytes={bytes} files={files}",
                first_ms.unwrap_or_default(),
            );
            if round == rounds {
                for answer in recorded {
                    stdout.write_all(&answer)?;
                    stdout.write_all(b"\n")?;
                }
            }
        }
    }
    stdout.flush()?;
    anyhow::ensure!(failed == 0, "{failed} walks failed");
    Ok(())
}
