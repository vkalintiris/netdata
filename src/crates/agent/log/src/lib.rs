// SPDX-License-Identifier: GPL-3.0-or-later
//! The logs of the daemon: sources, formats, outputs and flood protection.
//!
//! # How a crate logs
//!
//! With the macros of `tracing`; only the binary depends on the [`Logger`].
//!
//! ```
//! tracing::error!(errno = 2, "cannot open '{}'", "/x");
//! // another log than the daemon's, and a priority that `tracing` has no level for
//! tracing::info!(source = "health", priority = "notice", alert = "disk_full", "raised");
//! ```
//!
//! | `tracing` level | priority |
//! |---|---|
//! | `error!` | error |
//! | `warn!` | warning |
//! | `info!` | info |
//! | `debug!`, `trace!` | debug |
//!
//! The field `priority` overrides the level: `emergency`, `alert`, `critical`, `notice` and the others.
//!
//! # Context
//!
//! The fields of the enclosing spans are part of every line logged inside them. An inner span wins over an outer
//! one, and the event wins over both. A span's level does not matter. A field that is not known yet is declared
//! with `tracing::field::Empty` and recorded later. Empty texts, null UUIDs and `errno = 0` set nothing.
//!
//! ```
//! let span = tracing::info_span!("collect", node = "host1", instance = "disk.sda", context = "disk.io");
//! let _guard = span.enter();
//! tracing::warn!("no data");
//! ```
//!
//! A future takes its context with `tracing::Instrument::instrument`, not with `enter()`. A new thread or task
//! starts without context unless it is given the span.
//!
//! The field names, which are the keys of the logs (the journal has its own upper case names):
//!
//! - `source`: `daemon` (the default), `collector`, `access`, `health`, `aclk`
//! - `errno` (a number; it is not taken from the last failed call by itself), `msg_id` ([`msgid`]), `module`
//!   (the plugin module), `tid`, `thread` (both filled in)
//! - `node` (the host), `instance` (the chart), `context`, `dimension`
//! - `transaction`, `conn`, `req_method`, `request`, `code`, `sent_bytes`, `size_bytes`, `prep_ut`, `sent_ut`,
//!   `total_ut`
//! - `account`, `user`, `role`, `permissions`
//! - `src_transport`, `src_ip`, `src_port`, `src_forwarded_host`, `src_forwarded_for`, `src_capabilities`,
//!   `dst_transport`, `dst_ip`, `dst_port`, `dst_capabilities`
//! - `alert`, `alert_id`, `alert_unique_id`, `alert_event_id`, `alert_transition_id`, `alert_config`,
//!   `alert_class`, `alert_component`, `alert_type`, `alert_exec`, `alert_recipient`, `alert_duration`,
//!   `alert_value`, `alert_value_old`, `alert_status`, `alert_status_old`, `alert_units`, `alert_summary`,
//!   `alert_info`, `alert_notification_timestamp` (microseconds)
//!
//! UUIDs may be given in either textual form. Numbers stay numbers in JSON. Other field names of an event are
//! appended to its message as `name=value`; on a span they are ignored.
//!
//! # Errors that repeat, and fatal errors
//!
//! [`fatal!`] logs at priority `alert`, calls the hook of the daemon and ends
//! the process.
//!
//! # What the binary does
//!
//! It makes a [`Logger`], installs it, sets the fatal hook and, once netdata.conf is read, gives it the
//! [`Settings`]. After its last `fork()` it calls [`Logger::start_writers`]. On `SIGHUP` it calls [`Logger::reopen`]. It gives [`Logger::child_env`] and
//! [`Logger::child_stderr`] to the processes it starts, and the lines that plugins formatted to
//! [`Logger::collector_line`].
//!
//! Until [`Logger::start_writers`] a log call writes on the thread that makes it. After it, the call leaves the line
//! in a queue of bounded size, and never waits for an output. A line that finds no room is lost, those of requests
//! first and errors last, and the log says later how many there were.
//!
//! An output that takes no data holds a line for at most a second; after that the line is dropped or cut. Only a disk
//! can hold it longer, and on Windows also a console or a pipe. A terminal that the process may not open again gets no lines.
//!
//! What waits is written before the process ends by [`fatal!`], by `exit()` or by the return of `main()`. Who ends it
//! by `_exit()`, `abort()` or a deadly signal calls [`flush`] first. All of them wait for 5 seconds at most.
//!
//! # Windows
//!
//! By default every log goes to the event log, as events of the publisher `Netdata` in the channels `Netdata/Daemon`,
//! `Collectors`, `Access`, `Health` and `Aclk` (`events.rs`). In netdata.conf this output is `etw`; `wel`, the older kind of
//! C, means the same, and so do `journal` and `syslog`. The installer registers the publisher. When that is missing, or
//! Windows refuses an event, the lines go to files in the log directory, and say why; those of a plugin go to its
//! stderr. At 20 MiB such a file becomes `<name>.log.old` and a new one begins.
//! `errno` is a number of Windows there, and its key is `winerror`. [`std::process::exit`] runs no exit handlers: call
//! [`flush`] before it.
//!
//! An event made while the thread is formatting another one is dropped, unless it is fatal or the thread is
//! panicking: then it goes to stderr.

#![cfg_attr(not(windows), forbid(unsafe_code))]
#![deny(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod config;
#[cfg(any(windows, test))]
mod events;
#[doc(hidden)]
pub mod fatal;
mod field;
mod flood;
mod format;
mod logger;
mod queue;
mod types;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

use nd_text::uuid::{Uuid, parse};

pub use config::Settings;
pub use fatal::Fatal;
pub use logger::Logger;
pub use types::msgid;
#[cfg(windows)]
pub use windows::EventLog;

/// For the macros of this crate.
#[doc(hidden)]
pub use tracing;

/// Waits until everything the process logged is written, for 5 seconds at most. `false` when it is not.
///
/// It takes no lock and no memory, so a handler of deadly signals may call it.
pub fn flush() -> bool {
    queue::OF_PROCESS.get().is_none_or(|queues| queues.flush())
}

/// For a daemon that goes to the background: closes the copy of the stderr it was started with, and lets stdout lead to
/// where stderr leads now.
pub fn let_go_of_output() {
    system::let_go_of_output();
}

/// The id that ties the logs of one run together: `NETDATA_INVOCATION_ID`, else systemd's `INVOCATION_ID`, else a
/// random one.
pub fn invocation_id(netdata: Option<&str>, systemd: Option<&str>) -> Uuid {
    netdata
        .and_then(parse)
        .or_else(|| systemd.and_then(parse))
        .unwrap_or_else(|| uuid::Uuid::new_v4().into_bytes())
}
