// SPDX-License-Identifier: GPL-3.0-or-later
//! The `systemd-list-units` Function.

use crate::{bus, systemd, table};
use nd_plugin::{Answer, Call, Function, Functions};
use serde_json::Value;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) const NAME: &str = "systemd-list-units";
const TIMEOUT: Duration = Duration::from_secs(30);
/// Each call asks systemd about every unit; more calls than this wait for their turn.
const MAX_CONCURRENT: usize = 2;
/// How soon a call that nobody waits for is given up.
const LOOK: Duration = Duration::from_millis(100);

const HELP: &str = "systemd-units.plugin / systemd-list-units

View the status of systemd units

The following parameters are supported:

   help
      Shows this help message.

   info
      Describes the Function, without asking systemd anything.
      When `info` is requested, all other parameters are ignored.
";

/// The Function, which asks the bus at `bus_address`.
pub(crate) fn functions(bus_address: String) -> Functions {
    let function = Function::new(NAME, table::DESCRIPTION, move |call| {
        answer(call, &bus_address)
    });
    Functions {
        // in whole seconds, as the daemon counts
        all: vec![function.timeout(TIMEOUT.as_secs() as u32)],
        workers: MAX_CONCURRENT,
    }
}

#[derive(Debug, PartialEq)]
enum Request {
    Units,
    Info,
    Help,
}

/// The first `info` or `help` of the arguments wins. A call with a payload, which the dashboard
/// makes, asks for `info` with a member of that name.
fn request(call: &Call) -> Request {
    for argument in &call.arguments {
        match argument.as_str() {
            "info" => return Request::Info,
            "help" => return Request::Help,
            _ => {}
        }
    }
    let payload = call
        .payload
        .as_deref()
        .and_then(|payload| serde_json::from_slice::<Value>(payload).ok());
    match payload {
        Some(payload) if payload["info"] == true => Request::Info,
        _ => Request::Units,
    }
}

fn answer(call: &Call, bus_address: &str) -> Answer {
    match request(call) {
        Request::Info => Answer::json(table::info().to_string(), 3600),
        Request::Help => Answer {
            format: "text/plain",
            ..Answer::json(HELP, 3600)
        },
        Request::Units => units_answer(bus_address, || call.is_over()),
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|now| now.as_secs())
        .unwrap_or_default()
}

/// The response with the units, which the dashboard may keep for a second. It gives up when
/// `is_over` says that nobody waits for it: a bus may accept a connection and then stay silent,
/// and the calls that wait for their turn must get it.
fn units_answer(bus_address: &str, is_over: impl Fn() -> bool) -> Answer {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => return failed(500, &format!("cannot start the async runtime: {err}")),
    };
    let answer = runtime.block_on(async {
        tokio::select! {
            answer = ask_systemd(bus_address) => Some(answer),
            () = over(is_over) => None,
        }
    });
    match answer {
        Some(Ok(response)) => Answer::json(response.to_string(), 1),
        Some(Err(message)) => failed(503, &message),
        None => failed(504, "systemd did not answer in time"),
    }
}

/// The answer of a call that is given up, for `debug-units`, which has no caller to say when.
pub(crate) fn units_once(bus_address: &str) -> Answer {
    let give_up = Instant::now() + TIMEOUT;
    units_answer(bus_address, || Instant::now() >= give_up)
}

async fn ask_systemd(bus_address: &str) -> Result<Value, String> {
    let bus = bus::connect(bus_address)
        .await
        .map_err(|err| format!("cannot connect to the system bus: {err}"))?;
    let units = systemd::units(&bus, &table::properties())
        .await
        .map_err(|err| format!("cannot get the units of systemd: {err}"))?;
    Ok(table::response(&units, unix_now() + 1))
}

async fn over(is_over: impl Fn() -> bool) {
    while !is_over() {
        tokio::time::sleep(LOOK).await;
    }
}

fn failed(status: u16, message: &str) -> Answer {
    tracing::error!("{message}");
    Answer::error(status, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn asks(arguments: &[&str], payload: Option<&str>) -> Request {
        request(&Call::of(NAME, arguments, payload.map(str::as_bytes)))
    }

    #[test]
    fn requests() {
        assert_eq!(asks(&[], None), Request::Units);
        assert_eq!(asks(&["info", "after:1"], None), Request::Info);
        assert_eq!(asks(&["help"], None), Request::Help);
        assert_eq!(asks(&[], Some("{\"info\":true}")), Request::Info);
        assert_eq!(asks(&[], Some("{\"selections\":{}}")), Request::Units);
        assert_eq!(asks(&[], Some("not json")), Request::Units);
    }

    #[test]
    fn info_and_help_need_no_bus() {
        let info = answer(&Call::of(NAME, &["info"], None), "nowhere");
        assert_eq!(info.status, 200);
        let body: Value = serde_json::from_slice(&info.body).unwrap();
        assert_eq!(body["accepted_params"], serde_json::json!([]));
        let help = answer(&Call::of(NAME, &["help"], None), "nowhere");
        assert_eq!((help.status, help.format), (200, "text/plain"));
    }

    #[test]
    fn no_bus_is_told() {
        let answer = units_answer("unix:path=/nonexistent/bus", || false);
        assert_eq!(answer.status, 503);
    }

    #[test]
    fn a_silent_bus_is_given_up() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("bus");
        // Connections wait in its queue: it takes them and never says a word.
        let _listener = UnixListener::bind(&socket).unwrap();
        let address = format!("unix:path={}", socket.display());

        let started = Instant::now();
        let limit = Duration::from_millis(300);
        let answer = units_answer(&address, || started.elapsed() >= limit);
        assert_eq!(answer.status, 504);
        assert!(started.elapsed() >= limit);
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
