// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon tells the plugin: its stdin and its signals.

use std::{
    fs::File,
    io::{self, Read},
    os::fd::AsFd,
    sync::Arc,
};

use nd_collect_framework::Stop;
use nix::sys::signal::{SigSet, Signal};

/// Has a thread of its own wait for the signals to end. Called before any other thread starts: those inherit that the
/// signals are blocked. Programs that the plugin starts do not, the standard library sees to that.
pub(crate) fn stop_at_signals(stop: &Arc<Stop>) -> io::Result<()> {
    let signals = SigSet::from_iter([Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP]);
    signals.thread_block()?;
    let stop = stop.clone();
    std::thread::Builder::new()
        .name("SIGNALS".into())
        .spawn(move || {
            if let Ok(signal) = signals.wait() {
                tracing::info!("ending because of {signal}");
                stop.set();
            }
        })?;
    Ok(())
}

/// Reads stdin on a thread of its own, which is never waited for: the read cannot be interrupted. `take` gets each piece, and
/// then None. It returns false when it needs no more.
pub(crate) fn read_stdin(
    mut take: impl FnMut(Option<&[u8]>) -> bool + Send + 'static,
) -> io::Result<()> {
    let mut stdin = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    std::thread::Builder::new()
        .name("STDIN".into())
        .spawn(move || {
            let mut piece = [0; 16 * 1024];
            loop {
                match stdin.read(&mut piece) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Ok(0) | Err(_) => {
                        take(None);
                        return;
                    }
                    Ok(count) => {
                        if !take(piece.get(..count)) {
                            return;
                        }
                    }
                }
            }
        })?;
    Ok(())
}

/// Without Functions only `QUIT` matters on stdin. Its end does not: somebody may run the program by hand with nothing to
/// read.
pub(crate) fn stop_at_quit(stop: &Arc<Stop>) -> io::Result<()> {
    let stop = stop.clone();
    let mut line = Vec::new();
    read_stdin(move |piece| {
        let quit = piece.is_some_and(|piece| asks_to_quit(&mut line, piece));
        if quit {
            tracing::info!("the daemon asked the plugin to end");
            stop.set();
        }
        !quit
    })
}

/// `line` keeps the start of an unfinished line.
fn asks_to_quit(line: &mut Vec<u8>, piece: &[u8]) -> bool {
    for byte in piece {
        if *byte == b'\n' {
            if line.trim_ascii() == b"QUIT" {
                return true;
            }
            line.clear();
        } else if line.len() < 64 {
            line.push(*byte);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_may_come_in_pieces() {
        let mut line = Vec::new();
        assert!(!asks_to_quit(&mut line, b"FUNCTION x\nQU"));
        assert!(!asks_to_quit(&mut line, b"IT"));
        assert!(asks_to_quit(&mut line, b"\r\n"));
        assert!(!asks_to_quit(&mut Vec::new(), b"QUITE\n"));
    }
}
