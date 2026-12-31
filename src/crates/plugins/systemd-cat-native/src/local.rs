// SPDX-License-Identifier: GPL-3.0-or-later
//! Entries to a journal of this host, one at a time.

use std::io;
use std::path::Path;

use crate::input::{Lines, Next};
use crate::{complain, entry, journal, show_sending};

/// True when there was at least one entry and all of them were sent.
pub(crate) fn run(input: &mut Lines, socket: &Path, newline: &[u8], verbose: bool) -> bool {
    // before the input is read: a pipeline must not lose its input to a journal that is not there
    let journal = match journal::Socket::connect(socket) {
        Ok(journal) => journal,
        Err(e) => {
            complain!("Cannot open '{}' as a UNIX socket: {e}", socket.display());
            return false;
        }
    };

    // false when the journal did not take the entry
    let send = |entry: &[u8]| {
        if verbose {
            show_sending("LOCAL", entry);
        }
        journal
            .send(entry)
            .inspect_err(|e| match e.kind() {
                io::ErrorKind::WouldBlock => {
                    complain!("The systemd journal takes no messages; giving up.")
                }
                _ => complain!("Cannot send message to systemd journal: {e}"),
            })
            .is_ok()
    };

    let mut pending = Vec::new();
    let mut sent = 0u64;
    loop {
        let (line, ended): (&[u8], bool) = match input.next(None) {
            Ok(Next::Line(line)) => (line, false),
            Ok(Next::Idle) => continue,
            Ok(Next::End) => (b"", true),
            Err(e) => {
                complain!("Cannot read the input: {e}");
                return false;
            }
        };
        if !line.is_empty() {
            entry::push_line(&mut pending, line, newline);
            continue;
        }
        if !pending.is_empty() {
            if !send(&pending) {
                return false;
            }
            sent += 1;
            pending.clear();
        }
        if ended {
            break;
        }
    }
    if verbose && sent == 0 {
        complain!("No messages were logged!");
    }
    sent > 0
}
