//! Check the `search` operation offline over copies of a plugin's WAL and
//! index directories (read only, as `logs_judge` reads them). A development
//! tool.
//!
//! ```text
//! logs_search_check --wal-dir <dir> --sfst-dir <dir> [--budget zero|hour|paced]... [--pages N] [--only <text>] --corpus <dir>
//! ```
//!
//! The questions come from the operations' reference corpus in `<dir>`:
//! every `<name>-rows.json` that asks the default list (newest first, no
//! anchor), with the `timeline` and `values` of each `<name>-stats*.json`
//! beside it. Each is asked with `search` under every budget given (default:
//! all three) and compared with `rows` and `stats`
//! (`otel_ledger::offline::search_check`). One line per question and budget:
//! `PASS` or `FAIL`, the calls of the series, whether it handed over, the
//! lines compared, the matches of the range, and the first difference. A
//! walk that fails is a `FAIL` line with its error.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use otel_ledger::offline::ops_judge::Question;
use otel_ledger::offline::search_check::{self, Budget, Case};
use serde_json::Value;

#[derive(Parser)]
#[command(about = "Compare the otel-logs operation search with rows and stats offline")]
struct Args {
    #[arg(long)]
    wal_dir: PathBuf,
    #[arg(long)]
    sfst_dir: PathBuf,
    /// A directory of the operations' reference corpus.
    #[arg(long)]
    corpus: PathBuf,
    /// The budgets of the `search` series (default: zero, hour and paced).
    #[arg(long = "budget")]
    budgets: Vec<Budget>,
    /// The pages of the question's `limit` each side holds before the lists
    /// are compared: ten, as the corpus' `rows` questions walk.
    #[arg(long, default_value_t = 10)]
    pages: usize,
    /// Only the questions whose name contains this text.
    #[arg(long)]
    only: Option<String>,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(tracing::Level::WARN)
        .init();
    match run(Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn request_of(path: &std::path::Path) -> anyhow::Result<Value> {
    let question = Question::parse(&std::fs::read(path)?)
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    Ok(question.request)
}

/// The `search` questions of the corpus in `dir`, by name: `<name>` with
/// the suffix of the `stats` question whose sections it asks.
fn questions(dir: &std::path::Path, only: Option<&str>) -> anyhow::Result<Vec<(String, Value)>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        if let Some(name) = entry?.file_name().to_str() {
            names.push(name.to_string());
        }
    }
    names.sort();
    let mut out = Vec::new();
    for file in &names {
        let Some(name) = file.strip_suffix("-rows.json") else {
            continue;
        };
        let rows = request_of(&dir.join(file))?;
        let prefix = format!("{name}-stats");
        for other in &names {
            let Some(suffix) = other
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(".json"))
            else {
                continue;
            };
            let asked = format!("{name}-search{suffix}");
            if only.is_some_and(|only| !asked.contains(only)) {
                continue;
            }
            let stats = request_of(&dir.join(other))?;
            if let Some(request) = search_check::request(&rows, &stats)
                .map_err(|e| anyhow::anyhow!("{file} and {other}: {e}"))?
            {
                out.push((asked, request));
            }
        }
    }
    Ok(out)
}

fn run(args: Args) -> anyhow::Result<bool> {
    let questions = questions(&args.corpus, args.only.as_deref())?;
    anyhow::ensure!(!questions.is_empty(), "no question to ask");
    let budgets = if args.budgets.is_empty() {
        vec![Budget::Zero, Budget::Hour, Budget::Paced]
    } else {
        args.budgets
    };
    let (judge, _) = otel_ledger::offline::LogsJudge::open(&args.wal_dir, &args.sfst_dir, None)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let mut all = true;
    for (name, request) in questions {
        // The page of `rows` when a request gives no `limit`.
        let limit = request["limit"].as_u64().unwrap_or(200) as usize;
        for &budget in &budgets {
            let case = Case {
                request: request.clone(),
                budget,
                max_rows: args.pages * limit,
            };
            let start = std::time::Instant::now();
            let outcome = runtime.block_on(judge.check_search(&case));
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let budget = format!("{budget:?}").to_lowercase();
            match outcome {
                Ok(o) => {
                    let pass = o.difference.is_none();
                    all &= pass;
                    println!(
                        "{} {name} budget={budget} calls={} empty_parts={} then={} search_lines={} lines={} rows_calls={} stats_calls={} total={} ms={ms:.0} difference={:?}",
                        if pass { "PASS" } else { "FAIL" },
                        o.calls,
                        o.empty_parts,
                        o.hands_over,
                        o.search_lines,
                        o.lines,
                        o.rows_calls,
                        o.stats_calls,
                        o.total,
                        o.difference,
                    );
                }
                Err(e) => {
                    all = false;
                    println!("FAIL {name} budget={budget} ms={ms:.0} error={e:#}");
                }
            }
        }
    }
    Ok(all)
}
