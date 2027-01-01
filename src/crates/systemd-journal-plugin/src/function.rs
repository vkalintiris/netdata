//! The `systemd-journal` Function.

use crate::files::{JournalFiles, QueryState};
use crate::test_cli::FUNCTION_NAME;
use async_trait::async_trait;
use journal::netdata::{
    NetdataFunctionProgress, NetdataFunctionRunOptions, NetdataJournalFunction,
};
use logs_query::{Words, help_text, parse_words};
use netdata_plugin_protocol::{FunctionCall, FunctionDeclaration, FunctionResult, HttpAccess};
use netdata_plugin_rt::{CallDeadline, FunctionCallContext, ProgressState, ResultHandler};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

pub(crate) const DEFAULT_TIMEOUT_SECONDS: u32 = 60;
/// More calls than this wait for their turn.
pub(crate) const MAX_CONCURRENT_QUERIES: usize = 5;

const DESCRIPTION: &str = "View, search and analyze systemd journal entries.";

pub(crate) fn declaration() -> FunctionDeclaration {
    FunctionDeclaration {
        global: true,
        name: FUNCTION_NAME.to_string(),
        timeout: DEFAULT_TIMEOUT_SECONDS,
        help: DESCRIPTION.to_string(),
        tags: Some("logs".to_string()),
        access: Some(HttpAccess::SIGNED_ID | HttpAccess::SAME_SPACE | HttpAccess::SENSITIVE_DATA),
        priority: Some(100),
        version: None,
    }
}

pub(crate) struct SystemdJournalFunction {
    files: Arc<JournalFiles>,
    turns: Arc<Semaphore>,
}

/// The status, content type, expiry and body of a response.
struct Response {
    status: u32,
    format: &'static str,
    expires: u64,
    body: Vec<u8>,
}

impl SystemdJournalFunction {
    pub(crate) fn new(files: Arc<JournalFiles>) -> Self {
        Self {
            files,
            turns: Arc::new(Semaphore::new(MAX_CONCURRENT_QUERIES)),
        }
    }
}

#[async_trait]
impl ResultHandler for SystemdJournalFunction {
    async fn on_call(&self, ctx: FunctionCallContext, call: &FunctionCall) -> FunctionResult {
        let response = match parse_request(call) {
            Ok(request) => self.query(ctx, request).await,
            Err(response) => response,
        };
        FunctionResult {
            transaction: call.transaction.clone(),
            status: response.status,
            format: response.format.to_string(),
            expires: response.expires,
            payload: response.body,
        }
    }
}

impl SystemdJournalFunction {
    async fn query(&self, ctx: FunctionCallContext, request: Value) -> Response {
        let turn = tokio::select! {
            turn = Arc::clone(&self.turns).acquire_owned() => turn,
            () = ctx.cancellation.cancelled() => return error_response(499, "Request cancelled."),
        };
        let files = Arc::clone(&self.files);
        let turns = Arc::clone(&self.turns);
        let query = tokio::task::spawn_blocking(move || {
            let response = run(
                &files,
                &request,
                &ctx.deadline,
                &ctx.cancellation,
                &ctx.progress,
            );
            drop(turn);
            if turns.available_permits() == MAX_CONCURRENT_QUERIES {
                release_free_memory();
            }
            response
        });
        query
            .await
            .unwrap_or_else(|_| error_response(500, "The query failed."))
    }
}

fn parse_request(call: &FunctionCall) -> Result<Value, Response> {
    match &call.payload {
        Some(payload) => serde_json::from_slice(payload)
            .map_err(|err| error_response(400, &format!("cannot parse the payload: {err}"))),
        None => match parse_words(&call.args) {
            Words::Request(request) => Ok(request),
            Words::Help => Err(Response {
                status: 200,
                format: "text/plain",
                expires: unix_now() + 3600,
                body: help().into_bytes(),
            }),
        },
    }
}

fn help() -> String {
    const SLICE: &str =
        "      When it is turned on, the plugin uses the indexes of the journal files.
      When it is off, the plugin reads all entries.
";
    help_text(
        "systemd-journal.plugin",
        FUNCTION_NAME,
        DESCRIPTION,
        Some(SLICE),
    )
}

fn run(
    files: &JournalFiles,
    request: &Value,
    deadline: &CallDeadline,
    cancellation: &CancellationToken,
    progress: &ProgressState,
) -> Response {
    let deadline = || -> Instant { deadline.get() };
    let is_cancelled = || cancellation.is_cancelled();
    let mut on_progress = |report: NetdataFunctionProgress| {
        progress.update(report.current_file, report.total_files);
    };
    let mut state = QueryState(files);
    let options = NetdataFunctionRunOptions {
        deadline_callback: Some(&deadline),
        cancellation_callback: Some(&is_cancelled),
        progress_callback: Some(&mut on_progress),
        state: Some(&mut state),
        ..NetdataFunctionRunOptions::default()
    };
    let response = NetdataJournalFunction::systemd_journal_plugin_compatible()
        .run_files_request_json(files.paths(), request, options);
    let response = match response {
        Ok(response) => response,
        Err(err) => {
            tracing::error!("journal query failed: {err}");
            return error_response(500, "The query failed.");
        }
    };
    let status = response.status().try_into().unwrap_or(500);
    match serde_json::to_vec(&response) {
        Ok(body) => Response {
            status,
            format: "application/json",
            expires: match status {
                200 => response.expires().unwrap_or_else(|| unix_now() + 1),
                _ => 0,
            },
            body,
        },
        Err(err) => {
            tracing::error!("cannot write the response of a journal query: {err}");
            error_response(500, "The query failed.")
        }
    }
}

fn error_response(status: u32, message: &str) -> Response {
    Response {
        status,
        format: "application/json",
        expires: 0,
        body: json!({"status": status, "errorMessage": message})
            .to_string()
            .into_bytes(),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|now| now.as_secs())
        .unwrap_or_default()
}

/// Large queries leave much free memory in the allocator, which glibc keeps.
fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim() may be called at any time, from any thread.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::write_journal;
    use netdata_plugin_rt::PluginRuntime;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Sends calls to the plugin, waits for their results and returns all it wrote.
    async fn run_plugin(files: Arc<JournalFiles>, calls: usize, input: &str) -> String {
        let (mut agent_in, plugin_in) = tokio::io::duplex(1 << 16);
        let (plugin_out, mut agent_out) = tokio::io::duplex(1 << 20);
        let mut runtime = PluginRuntime::with_streams("test", plugin_in, plugin_out);
        runtime.register_result_handler(declaration(), SystemdJournalFunction::new(files));
        let agent = async {
            agent_in.write_all(input.as_bytes()).await.unwrap();
            let mut output = Vec::new();
            while String::from_utf8_lossy(&output)
                .matches("FUNCTION_RESULT_END")
                .count()
                < calls
            {
                assert_ne!(agent_out.read_buf(&mut output).await.unwrap(), 0);
            }
            agent_in.write_all(b"QUIT\n").await.unwrap();
            agent_out.read_to_end(&mut output).await.unwrap();
            String::from_utf8(output).unwrap()
        };
        let (result, output) = tokio::join!(runtime.run(), agent);
        result.unwrap();
        output
    }

    /// The header words and the body of the result of a call.
    fn result<'a>(output: &'a str, transaction: &str) -> (Vec<&'a str>, &'a str) {
        let start = format!("FUNCTION_RESULT_BEGIN {transaction} ");
        let (_, rest) = output.split_once(&start).expect("result");
        let (header, rest) = rest.split_once('\n').unwrap();
        let (body, _) = rest.split_once("\nFUNCTION_RESULT_END").unwrap();
        (header.split(' ').collect(), body)
    }

    fn files_with_two_entries(directory: &std::path::Path) -> Arc<JournalFiles> {
        write_journal(
            &directory.join("machine/system.journal"),
            1,
            &[1_700_000_000, 1_700_000_060],
        );
        let files = Arc::new(JournalFiles::new(None));
        files.set_directories(vec![directory.to_path_buf()]);
        files.rescan(&mut |_| {});
        files
    }

    #[test]
    fn is_declared_like_before() {
        let declaration = declaration();
        assert_eq!(declaration.access.unwrap().as_u32(), 0x13);
        assert_eq!(declaration.name, "systemd-journal");
    }

    #[tokio::test]
    async fn payloads_and_arguments_ask_for_the_same() {
        let directory = tempfile::tempdir().unwrap();
        let files = files_with_two_entries(directory.path());
        let output = run_plugin(
            files,
            5,
            "FUNCTION_PAYLOAD post 10 \"systemd-journal\" 0x13 \"\" application/json\n\
             {\"after\":1699999000,\"before\":1700001000,\"selections\":{\"PRIORITY\":[\"6\"]}}\n\
             FUNCTION_PAYLOAD_END\n\
             FUNCTION get 10 \"systemd-journal after:1699999000 before:1700001000 PRIORITY:6\" 0x13 \"\"\n\
             FUNCTION info 10 \"systemd-journal info\" 0x13 \"\"\n\
             FUNCTION help 10 \"systemd-journal help\" 0x13 \"\"\n\
             FUNCTION_PAYLOAD bad 10 \"systemd-journal\" 0x13 \"\" application/json\n\
             {\"last\":\"x\"}\n\
             FUNCTION_PAYLOAD_END\n",
        )
        .await;

        for transaction in ["post", "get"] {
            let (header, body) = result(&output, transaction);
            assert_eq!(header[..2], ["200", "application/json"]);
            let body: Value = serde_json::from_str(body).unwrap();
            assert_eq!(body["data"].as_array().unwrap().len(), 2);
            assert_eq!(body["items"]["matched"], 2);
            assert_eq!(header[2], body["expires"].to_string());
        }
        let (header, body) = result(&output, "info");
        assert_eq!(header[0], "200");
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["v"], 3);
        assert!(body["versions"]["sources"].as_u64().unwrap() > 1_700_000_000_000_000);
        let sources = body["required_params"][0]["options"].as_array().unwrap();
        assert_eq!(sources[0]["id"], "all");

        let (header, body) = result(&output, "help");
        assert_eq!(header[..2], ["200", "text/plain"]);
        assert!(body.contains("__logs_sources"));
        assert_eq!(
            result(&output, "bad").0[..3],
            ["400", "application/json", "0"]
        );
    }

    #[tokio::test]
    async fn says_when_the_files_are_not_all_known_yet() {
        let output = run_plugin(
            Arc::new(JournalFiles::new(None)),
            1,
            "FUNCTION t 10 \"systemd-journal\" 0x13 \"\"\n",
        )
        .await;
        let body: Value = serde_json::from_str(result(&output, "t").1).unwrap();
        assert_eq!(body["message"]["status"], "warning");
    }

    #[tokio::test]
    async fn a_call_that_waits_for_its_turn_can_be_cancelled() {
        let function = SystemdJournalFunction::new(Arc::new(JournalFiles::new(None)));
        let _busy = Arc::clone(&function.turns)
            .acquire_many_owned(MAX_CONCURRENT_QUERIES as u32)
            .await
            .unwrap();
        let (mut agent_in, plugin_in) = tokio::io::duplex(4096);
        let (plugin_out, mut agent_out) = tokio::io::duplex(1 << 16);
        let mut runtime = PluginRuntime::with_streams("test", plugin_in, plugin_out);
        runtime.register_result_handler(declaration(), function);
        agent_in
            .write_all(b"FUNCTION t 10 \"systemd-journal\" 0x13 \"\"\nFUNCTION_CANCEL t\nQUIT\n")
            .await
            .unwrap();
        let mut output = String::new();
        let (_, read) = tokio::join!(runtime.run(), agent_out.read_to_string(&mut output));
        read.unwrap();
        assert_eq!(result(&output, "t").0[0], "499");
    }
}
