// SPDX-License-Identifier: GPL-3.0-or-later
//! `macos-logs.plugin`: offers the Function `macos-logs` to the daemon. The Function itself is in the library.
//!
//! It is installed setuid root, since only root and the group `admin` may read the unified log. Its caller is not trusted:
//! `nd_plugin::run` removes what the caller left, and the plugin opens no path and starts no program. Who may ask is decided
//! by the daemon, from the rights that the Function is declared with.
//!
//! - `debug` prints the answer to `info`.
//! - `--test macos-logs [--timeout SECONDS]` answers the request on stdin, without a daemon.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

use std::{
    io::Read,
    sync::Arc,
    time::{Duration, Instant},
};

use logs_query::Control;
use macos_logs_plugin::{HELP, MacosLogs, NAME, Response, SystemLog, TIMEOUT_SECONDS, WORKERS};
use nd_plugin::*;

const ABOUT: About = About {
    name: "macos-logs.plugin",
    summary: "The unified log of macOS, as a table of logs",
    options: "  --test macos-logs       answer the request (JSON) on stdin, and end\n  \
              --timeout SECONDS       how long the test may take; 0 is without limit\n",
    ..About::DEFAULT
};

/// At most so much of the time of a call is kept for the texts of the page, and for writing the answer.
const TO_WRITE: Duration = Duration::from_secs(3);
const MOST_REQUEST_BYTES: u64 = 16 * 1024 * 1024;
const WITHOUT_LIMIT: Duration = Duration::from_secs(365 * 24 * 3600);

fn main() {
    run(&ABOUT, |mut plugin| {
        let (mut is_sample, mut is_test) = (false, false);
        let mut timeout = Duration::from_secs(TIMEOUT_SECONDS.into());
        plugin.arguments(|argument, more| {
            let (name, value) = match argument.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (argument, None),
            };
            let mut value = || value.clone().or_else(|| more.next());
            match name {
                "debug" => is_sample = true,
                "--test" => match value().as_deref() {
                    Some(NAME) => is_test = true,
                    _ => return Err(format!("needs the name of a Function, {NAME}")),
                },
                "--timeout" => {
                    let seconds = value().and_then(|value| value.parse().ok());
                    timeout = match seconds.ok_or("needs a number of seconds")? {
                        0 => WITHOUT_LIMIT,
                        seconds => WITHOUT_LIMIT.min(Duration::from_secs(seconds)),
                    };
                }
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        let function = MacosLogs::new(SystemLog::new());
        if is_test {
            return Err(test(&plugin, &function, timeout)?);
        }
        if is_sample {
            let response = ask(&function, &["info".to_owned()], None, timeout);
            return Err(End::Answer(text_of(&response)));
        }
        plugin.collect_and_answer(&[] as &[ModuleDef], (), |setup| {
            let setup = setup.clone();
            functions(function, move |why| setup.end_program(Ending::Again(why)))
        })
    })
}

fn functions(
    function: MacosLogs<SystemLog>,
    end: impl Fn(String) + Clone + Send + Sync + 'static,
) -> Functions {
    let function = Arc::new(function);
    let answer = move |call: &Call| {
        let started = Instant::now();
        let to_write = call.deadline().saturating_duration_since(started) / 10;
        let to_write = to_write.min(TO_WRITE);
        let deadline = || {
            let deadline = call.deadline();
            deadline.checked_sub(to_write).unwrap_or(deadline)
        };
        let is_cancelled = || call.is_over();
        let mut on_progress = |done, all| call.progress(done, all);
        let mut control = Control::new(&deadline, &is_cancelled, &mut on_progress);
        let response = function.answer(&call.arguments, call.payload.as_deref(), &mut control);
        function.end_if_worn_out(end.clone());
        Answer {
            status: response.status,
            format: match response.is_text {
                true => "text/plain",
                false => "application/json",
            },
            expires: response.expires,
            body: response.body,
        }
    };
    let function = Function::new(NAME, HELP, answer);
    Functions {
        all: vec![function.tags("logs").timeout(TIMEOUT_SECONDS)],
        workers: WORKERS,
    }
}

/// Answers without a daemon.
fn ask(
    function: &MacosLogs<SystemLog>,
    words: &[String],
    payload: Option<&[u8]>,
    timeout: Duration,
) -> Response {
    let deadline = Instant::now() + timeout;
    let deadline = || deadline;
    let mut on_progress = |_, _| {};
    let mut control = Control::new(&deadline, &|| false, &mut on_progress);
    function.answer(words, payload, &mut control)
}

fn text_of(response: &Response) -> String {
    let mut text = String::from_utf8_lossy(&response.body).into_owned();
    text.push('\n');
    text
}

fn test(plugin: &Plugin, function: &MacosLogs<SystemLog>, timeout: Duration) -> Result<End, End> {
    let mut request = Vec::new();
    let stdin = std::io::stdin().lock();
    stdin
        .take(MOST_REQUEST_BYTES + 1)
        .read_to_end(&mut request)
        .map_err(|error| End::Failed(format!("cannot read the request on stdin: {error}")))?;
    if request.is_empty() || request.len() as u64 > MOST_REQUEST_BYTES {
        return Err(End::Failed(format!(
            "the request on stdin has {} bytes",
            request.len()
        )));
    }
    let response = ask(function, &[], Some(&request), timeout);
    if (200..300).contains(&response.status) {
        return Ok(End::Answer(text_of(&response)));
    }
    plugin.output.send(text_of(&response).as_bytes());
    Ok(End::Failed(format!(
        "the Function answered {}",
        response.status
    )))
}
