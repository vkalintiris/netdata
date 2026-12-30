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
//! [`throttled!`] limits one call site. [`fatal!`] logs at priority `alert`, calls the hook of the daemon and ends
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
//! can hold it longer. A terminal that the process may not open again gets no lines.
//!
//! What waits is written before the process ends by [`fatal!`], by `exit()` or by the return of `main()`. Who ends it
//! by `_exit()`, `abort()` or a deadly signal calls [`flush`] first. All of them wait for 5 seconds at most.
//!
//! An event made while the thread is formatting another one is dropped, unless it is fatal or the thread is
//! panicking: then it goes to stderr.

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod config;
#[doc(hidden)]
pub mod fatal;
mod field;
pub mod files;
mod flood;
mod format;
mod logger;
mod queue;
mod sink;
mod sys;
mod types;

use std::os::fd::AsFd as _;

use nd_text::uuid::{Uuid, parse};

pub use config::Settings;
pub use fatal::Fatal;
pub use flood::Throttle;
pub use logger::Logger;
pub use types::{Priority, Source, msgid};

/// For the macros of this crate.
#[doc(hidden)]
pub use tracing;

/// Waits until everything the process logged is written, for 5 seconds at most. `false` when it is not.
///
/// It takes no lock and no memory, so a handler of deadly signals may call it.
pub fn flush() -> bool {
    queue::OF_PROCESS.get().is_none_or(|queues| queues.flush())
}

/// For a daemon that goes to the background: closes the copy of the stderr it was started with.
pub fn let_go_of_stderr() {
    sys::let_go_of_stderr();
}

/// Whether stderr goes to the journal, from the `JOURNAL_STREAM` variable of systemd.
pub fn stderr_is_journal(journal_stream: Option<&str>) -> bool {
    journal_stream.is_some_and(|s| sys::is_stream(std::io::stderr().as_fd(), s))
}

/// The id that ties the logs of one run together: `NETDATA_INVOCATION_ID`, else systemd's `INVOCATION_ID`, else a
/// random one.
pub fn invocation_id(netdata: Option<&str>, systemd: Option<&str>) -> Uuid {
    netdata
        .and_then(parse)
        .or_else(|| systemd.and_then(parse))
        .or_else(|| {
            let random = std::fs::read_to_string("/proc/sys/kernel/random/uuid").ok()?;
            parse(random.trim())
        })
        .unwrap_or_default()
}
