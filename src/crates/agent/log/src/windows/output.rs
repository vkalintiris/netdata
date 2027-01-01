// SPDX-License-Identifier: GPL-3.0-or-later
//! Files, consoles and pipes as outputs, and the stderr of the process. Windows cannot be asked whether a pipe or a
//! console has room, so the writer of the queue waits for them as for a disk.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::io::{AsHandle as _, AsRawHandle as _};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::calls;

#[derive(Default)]
pub(crate) struct StreamState {
    /// The last line was cut, so the next one starts with a newline.
    cut: bool,
}

/// Writes a whole line. `false` when it, or its end, is lost.
fn write_line(output: &mut impl Write, state: &Mutex<StreamState>, line: &[u8]) -> bool {
    let mut state = nd_base::lock(state);
    if state.cut && output.write_all(b"\n").is_ok() {
        state.cut = false;
    }
    let mut written = 0;
    while let Some(rest) = line.get(written..).filter(|rest| !rest.is_empty()) {
        match output.write(rest) {
            Ok(n) if n > 0 => written += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            _ => break,
        }
    }
    if written > 0 {
        state.cut = written < line.len();
    }
    written == line.len()
}

/// The stderr of the process, as its logs have replaced it.
struct Stderr {
    /// The one that the process was given.
    given: Option<Arc<File>>,
    /// Those that took its place: the one in use and the one before, to which a thread may still be writing.
    used: [Option<File>; 2],
}

static STDERR: Mutex<Stderr> = Mutex::new(Stderr {
    given: None,
    used: [None, None],
});

/// For a child process. A service has no stderr, and then the copy is none either.
pub(crate) fn copy_of_stderr() -> io::Result<File> {
    Ok(io::stderr().as_handle().try_clone_to_owned()?.into())
}

/// Lets the stderr of the process lead to a log.
pub(crate) fn redirect_stderr(to: &LogFile) -> io::Result<()> {
    let new = to.file.try_clone()?;
    let mut stderr = nd_base::lock(&STDERR);
    let Stderr {
        given,
        used: [now, before],
    } = &mut *stderr;
    if now.is_none() && has_stderr() {
        // without a copy the redirection still counts for more
        *given = copy_of_stderr().ok().map(Arc::new);
    }
    calls::set_stderr(&new)?;
    *before = now.replace(new);
    Ok(())
}

/// Whoever started the process may wait for the end of its output, so a daemon in the background must not hold it.
pub(crate) fn let_go_of_output() {
    nd_base::lock(&STDERR).given = None;
    let done = copy_of_stderr().and_then(|file| {
        calls::set_stdout(&file)?;
        // it is the stdout of the process until its end
        std::mem::forget(file);
        Ok(())
    });
    if let Err(e) = done {
        tracing::error!("Cannot let go of the standard output: {e}");
    }
}

pub(crate) struct LogFile {
    file: File,
    state: Mutex<StreamState>,
}

impl LogFile {
    /// The daemon keeps its user here, and no output of the process has a path.
    pub(crate) fn open(
        path: &Path,
        _user: Option<u32>,
        _before: Option<&Self>,
    ) -> io::Result<Self> {
        let path = if path == Path::new("/dev/null") {
            Path::new("NUL")
        } else {
            path
        };
        // others may rename and delete it meanwhile, which is how logs are rotated
        let file = OpenOptions::new().append(true).create(true).open(path)?;
        Ok(Self {
            file,
            state: Mutex::default(),
        })
    }

    pub(crate) fn is_given_stderr(&self) -> bool {
        false
    }

    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn write(&self, line: &[u8], _deadline: Instant) -> bool {
        write_line(&mut &self.file, &self.state, line)
    }
}

/// The name of stderr, for messages.
pub(crate) fn name_of_stderr() -> String {
    "stderr".to_owned()
}

/// Whether the process has a stderr. The standard library says of a missing one that it took everything.
pub(super) fn has_stderr() -> bool {
    !io::stderr().as_raw_handle().is_null()
}

pub(crate) fn write_stderr(state: &Mutex<StreamState>, line: &[u8], _deadline: Instant) -> bool {
    // by the standard library, which knows how a console takes letters beyond ASCII
    has_stderr() && write_line(&mut io::stderr(), state, line)
}

/// For what no log takes: the stderr that the process was given.
pub(crate) fn write_given_stderr(
    state: &Mutex<StreamState>,
    line: &[u8],
    deadline: Instant,
) -> bool {
    // without the lock: a pipe that nobody reads would hold whoever opens the logs again
    let given = nd_base::lock(&STDERR).given.clone();
    match given {
        Some(file) => write_line(&mut &*file, state, line),
        None => write_stderr(state, line, deadline),
    }
}

pub(crate) fn write_stdout(state: &Mutex<StreamState>, line: &[u8], _deadline: Instant) -> bool {
    let mut stdout = io::stdout();
    !stdout.as_raw_handle().is_null()
        && write_line(&mut stdout, state, line)
        && stdout.flush().is_ok()
}
