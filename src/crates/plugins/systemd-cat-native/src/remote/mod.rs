// SPDX-License-Identifier: GPL-3.0-or-later
//! Entries to a `systemd-journal-remote`, in batches.
//!
//! Entries are collected while the input keeps coming, and sent when it pauses, when the oldest has waited half a
//! second, or when the batch is large. [`origin`] gives the fields that a journal adds to local entries, [`client`]
//! does the upload, with `ureq` for HTTP and [`connector`] for TLS as [`tls`] sets it up.

mod client;
mod connector;
mod origin;
mod pinned;
mod proxy;
mod tls;

use std::time::{Duration, Instant};

use crate::cli::{Options, Remote};
use crate::input::{Lines, Next};
use crate::{complain, entry, show_sending};

/// How long the input has to pause for what is collected to be sent.
const PAUSE: Duration = Duration::from_millis(10);
/// How long an entry waits at most while the input does not pause.
const AGE: Duration = Duration::from_millis(500);
/// Bounds the memory that a fast input takes; the server takes far more in one upload.
const SIZE: usize = 8 * 1024 * 1024;
/// The fields of an entry that a journal takes. A server refuses the whole upload for one that has more.
const FIELDS: usize = 1024;

/// Complete entries that wait to be sent, then the fields of the one being read.
#[derive(Default)]
struct Batch {
    data: Vec<u8>,
    /// Where the unfinished entry starts in `data`.
    complete: usize,
    /// The fields of the input in the unfinished entry.
    fields: usize,
    since: Option<Instant>,
}

impl Batch {
    fn unfinished(&self) -> bool {
        self.data.len() > self.complete
    }

    fn finish_entry(&mut self, origin: &mut origin::Origin) {
        let fields = std::mem::take(&mut self.fields);
        if fields + origin.fields > FIELDS {
            complain!("Ignoring an entry of {fields} fields: a journal does not take that many.");
            self.data.truncate(self.complete);
        } else if self.unfinished() {
            origin.close_entry(&mut self.data);
            self.complete = self.data.len();
            self.since.get_or_insert_with(Instant::now);
        }
    }

    fn due(&self) -> bool {
        self.complete >= SIZE || self.since.is_some_and(|since| since.elapsed() >= AGE)
    }

    /// Takes the complete entries out, whether or not they arrive.
    fn send(&mut self, client: &client::Client, verbose: bool) -> Result<(), String> {
        let Some(entries) = self.data.get(..self.complete).filter(|e| !e.is_empty()) else {
            return Ok(());
        };
        if verbose {
            show_sending("REMOTE", entries);
        }
        let result = client.upload(entries);
        self.data.drain(..self.complete);
        self.complete = 0;
        self.since = None;
        result
    }
}

/// True when everything read was sent.
pub(crate) fn run(input: &mut Lines, remote: &Remote, options: &Options) -> bool {
    let client = match client::Client::new(remote) {
        Ok(client) => client,
        Err(message) => {
            complain!("{message}");
            return false;
        }
    };
    let mut origin = origin::Origin::of_this_host(remote.namespace.as_deref());
    let mut batch = Batch::default();
    let mut succeeded = true;

    loop {
        // there is nothing to wake up for without a complete entry
        let pause = batch.since.map(|_| PAUSE);
        let mut ended = false;
        let mut paused = false;
        let mut due = false;
        match input.next(pause) {
            // only here, so that the clock is not read for every line
            Ok(Next::Line([])) => {
                batch.finish_entry(&mut origin);
                due = batch.due();
            }
            Ok(Next::Line(line)) => {
                batch.fields +=
                    usize::from(entry::push_line(&mut batch.data, line, &options.newline));
            }
            Ok(Next::Idle) => paused = true,
            Ok(Next::End) => ended = true,
            Err(e) => {
                complain!("Cannot read the input: {e}");
                succeeded = false;
                ended = true;
            }
        }
        if ended {
            batch.finish_entry(&mut origin);
        }
        if ended || paused || due {
            if let Err(message) = batch.send(&client, options.verbose) {
                complain!("Cannot send to systemd-journal-remote: {message}");
                succeeded = false;
                if !remote.keep_trying {
                    return false;
                }
            }
        }
        if ended {
            return succeeded;
        }
    }
}
