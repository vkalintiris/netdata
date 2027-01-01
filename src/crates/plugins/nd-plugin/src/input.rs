// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon tells the plugin on its stdin.

use std::{
    fs::File,
    io::{self, Read},
    sync::Arc,
};

use nd_collect_framework::Stop;

use crate::system;

/// Reads stdin on a thread of its own, which is never waited for: the read cannot be interrupted. `take` gets each piece, and
/// then None. It returns false when it needs no more.
pub(crate) fn read_stdin(
    take: impl FnMut(Option<&[u8]>) -> bool + Send + 'static,
) -> io::Result<()> {
    read(system::take_stdin()?, take)
}

fn read(
    mut stdin: File,
    mut take: impl FnMut(Option<&[u8]>) -> bool + Send + 'static,
) -> io::Result<()> {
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

/// Without Functions only `QUIT` matters on stdin, and on some systems its end.
pub(crate) fn stop_at_quit(stop: &Arc<Stop>) -> io::Result<()> {
    let stop = stop.clone();
    let mut line = Vec::new();
    let stdin = system::take_stdin()?;
    let end_stops = system::end_of_input_stops(&stdin);
    read(stdin, move |piece| {
        let quit = piece.map_or(end_stops, |piece| asks_to_quit(&mut line, piece));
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
