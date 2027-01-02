// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    io::Read,
    ops::{Deref, DerefMut},
    process::{Child, Command, ExitStatus, Output},
};

/// A child that is killed when the test ends, also when it fails.
#[derive(Debug)]
pub struct Running(Child);

impl Running {
    #[track_caller]
    pub fn start(command: &mut Command) -> Self {
        match command.spawn() {
            Ok(child) => Self(child),
            Err(error) => panic!("{command:?}: {error}"),
        }
    }

    /// Waits for the end of the program.
    #[track_caller]
    pub fn end(&mut self) -> ExitStatus {
        crate::wait_for("the end of a program", || {
            self.0.try_wait().expect("a child of this process")
        })
    }

    /// Closes the stdin of the program, and waits for its end and for that of its pipes, as [`Child::wait_with_output`].
    #[track_caller]
    pub fn output(&mut self) -> Output {
        drop(self.0.stdin.take());
        let (stdout, stderr) = (self.0.stdout.take(), self.0.stderr.take());
        let [stdout, stderr] = [
            std::thread::spawn(|| read(stdout)),
            std::thread::spawn(|| read(stderr)),
        ];
        Output {
            status: self.end(),
            stdout: crate::end_of("the end of stdout", stdout),
            stderr: crate::end_of("the end of stderr", stderr),
        }
    }
}

fn read(pipe: Option<impl Read>) -> Vec<u8> {
    let mut all = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut all).expect("a pipe of a child");
    }
    all
}

impl Deref for Running {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for Running {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // it may have ended already
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
