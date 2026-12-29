// SPDX-License-Identifier: GPL-3.0-or-later
//! Sends one command to a running daemon, and ends with the code it answers. The arguments are the command; without
//! any it is a line of the standard input.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use netdatad::protocol::{Answer, MAX_COMMAND, socket_of_daemon};

/// Nobody answered.
const NO_ANSWER: u8 = 255;

fn command() -> String {
    let mut line = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        // without any input this stays empty, which the daemon refuses
        let _ = io::stdin().read_line(&mut line);
    }
    let end = line.floor_char_boundary(MAX_COMMAND);
    line.truncate(end);
    line
}

fn ask(stream: &mut UnixStream, command: &str) -> io::Result<Vec<u8>> {
    stream.write_all(command.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer)?;
    Ok(answer)
}

fn main() -> ExitCode {
    let path = socket_of_daemon();
    let mut stream = match UnixStream::connect(&path) {
        Ok(stream) => stream,
        Err(e) => {
            eprintln!(
                "{e}\nCannot connect to '{}'.\nMake sure the netdata service is running.",
                path.display()
            );
            return ExitCode::from(NO_ANSWER);
        }
    };
    let bytes = match ask(&mut stream, &command()) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("Cannot talk to the netdata service: {e}");
            return ExitCode::from(NO_ANSWER);
        }
    };
    // a daemon that shuts down closes without an answer
    if bytes.is_empty() {
        return ExitCode::from(NO_ANSWER);
    }
    let Some(answer) = Answer::decode(&bytes) else {
        eprintln!("Syntax error, failed to parse command response.");
        return ExitCode::from(NO_ANSWER);
    };
    if let Some(text) = answer.text {
        let written = if answer.informative {
            writeln!(io::stdout(), "{text}")
        } else {
            writeln!(io::stderr(), "{text}")
        };
        // a closed pipe is no reason to change the code of the daemon
        let _ = written;
    }
    ExitCode::from(answer.code)
}
