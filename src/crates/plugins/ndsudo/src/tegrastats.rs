// SPDX-License-Identifier: GPL-3.0-or-later
//! `ndsudo tegrastats`: runs `/usr/bin/tegrastats --interval 1000` as root and stays behind it.
//!
//! The collector of NVIDIA Jetson boards needs it for as long as it runs, but may not send a signal to a process of
//! root. So this program stays between the two: it stops the command when the collector asks for it over a pipe or
//! goes away, and tells the collector when nothing of the command is left.
//!
//! The caller passes two pipes, descriptor 3 to control and descriptor 4 for the status, on which it reads lines:
//!
//! - `NDSUP1 refused <reason>`: nothing was started. After `privilege` and `missing` the collector may run the command
//!   without root; `unsafe`, `arguments` and `setup` do not allow that.
//! - `NDSUP1 started` or, if the program could not be executed, `NDSUP1 failed`;
//! - then `NDSUP1 cleaned <raw wait status>`, when no process of the command is left.
//!
//! Without the last line the collector must assume that something still runs. The exit code repeats how the command
//! ended; it is 126 for all that went wrong here.

use std::ffi::{CStr, OsString};
use std::fs::File;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;

use exec_helpers::supervision::{ProtocolPipes, Remaining, Supervisor, reap_ended};
use exec_helpers::{complain, exit_code_of, signals, sys};
use nix::errno::Errno;
use nix::fcntl::OFlag;
use nix::sys::prctl;
use nix::sys::signal::{Signal, kill};
use nix::unistd::{Pid, chdir, fexecve, getpid, getppid, pipe2, read, setpgid, write};

use crate::privileges::Suspended;
use crate::trusted::{self, Origin, Untrusted};

const PROGRAM: &str = "/usr/bin/tegrastats";
const COMMAND_LINE: [&CStr; 3] = [c"/usr/bin/tegrastats", c"--interval", c"1000"];

const CONTROL: i32 = 3;
const STATUS: i32 = 4;

const FAILED: u8 = 126;

/// Runs the command to its end and returns the exit code of this program.
pub fn supervise(arguments: &[OsString], privileges: Suspended) -> u8 {
    let Some(pipes) = ProtocolPipes::claim(CONTROL, STATUS, &[]) else {
        complain("ndsudo: tegrastats requires private control/status pipes on fd 3/4");
        return FAILED;
    };
    match start(arguments, privileges) {
        Ok(command) => command.supervise(&pipes),
        Err(reason) => {
            pipes.send(&format!("NDSUP1 refused {reason}\n"));
            FAILED
        }
    }
}

/// The command from its fork to its end.
struct Running {
    supervisor: Supervisor,
    /// The first process, which leads the process group of the command.
    leader: Pid,
    /// Ends without a byte when the program was executed; a byte says that it was not.
    execution: OwnedFd,
}

fn start(arguments: &[OsString], privileges: Suspended) -> Result<Running, &'static str> {
    if !arguments.is_empty() {
        return Err("arguments");
    }
    privileges.become_root().map_err(|_| "privilege")?;
    // Those of this process; the command inherits the limits.
    crate::drop_timers_and_limits_of_caller().map_err(|_| "setup")?;
    sys::close_from(STATUS + 1).map_err(|_| "setup")?;
    chdir("/").map_err(|_| "setup")?;
    let program = open_program()?;
    fork_command(&program).map_err(|_| "setup")
}

fn open_program() -> Result<File, &'static str> {
    let program = trusted::open(Path::new(PROGRAM), Origin::Build)
        .map_err(|error| match error {
            Untrusted::Missing => "missing",
            Untrusted::Unsafe(..) => "unsafe",
        })?
        .file;
    // No scripts: the interpreter would open the file again, by a descriptor that is closed by then. And no
    // capabilities of its own, which would limit what root has.
    let mut magic = [0; 4];
    let is_elf = program.read_exact_at(&mut magic, 0).is_ok() && &magic == b"\x7fELF";
    if is_elf && sys::has_file_capabilities(program.as_fd()) == Ok(false) {
        Ok(program)
    } else {
        Err("unsafe")
    }
}

fn fork_command(program: &File) -> nix::Result<Running> {
    let supervisor = Supervisor::begin()?;
    let (execution, failure) = pipe2(OFlag::O_CLOEXEC | OFlag::O_NONBLOCK)?;
    let parent = getpid();
    let leader = sys::fork(|| {
        // Returns only when it failed. The descriptors of the supervisor close when the program is executed.
        if execute(program, parent).is_err() {
            let _ = write(&failure, b"!");
        }
        127
    })?;
    Ok(Running {
        supervisor,
        leader,
        execution,
    })
}

/// In the child: becomes the command.
fn execute(program: &File, parent: Pid) -> nix::Result<()> {
    setpgid(Pid::from_raw(0), Pid::from_raw(0))?;
    // The command ends with its supervisor, also if that ended before this call.
    prctl::set_pdeathsig(Signal::SIGKILL)?;
    if getppid() != parent {
        return Err(Errno::ESRCH);
    }
    signals::reset_all();
    let no_environment: [&CStr; 0] = [];
    match fexecve(program, &COMMAND_LINE, &no_environment)? {}
}

impl Running {
    /// Waits until the command ends or has to, kills what is left of its process group, and reaps all of it.
    ///
    /// The group is known by the number of its leader. The leader is therefore not reaped before the group was killed:
    /// until then nobody else can get the number, and after it no signal is sent any more. A process that left the
    /// group is not hunted; it only delays the last line of the status until it ends by itself.
    fn supervise(self, pipes: &ProtocolPipes) -> u8 {
        let mut stop = self.make_group_leader().is_err();
        let mut execution = Some(self.execution);
        let mut killed = false;
        let mut ended = None;
        loop {
            if !killed {
                match sys::has_ended(self.leader) {
                    Ok(has_ended) => stop |= has_ended,
                    Err(Errno::EINTR) => {}
                    // Without the leader the number of the group may be that of another one.
                    Err(_) => return FAILED,
                }
            }
            if let Some(pipe) = &execution {
                match read(pipe, &mut [0]) {
                    Ok(bytes) => {
                        let started = bytes == 0;
                        let line = if started {
                            "NDSUP1 started\n"
                        } else {
                            "NDSUP1 failed\n"
                        };
                        stop |= !pipes.send(line) || !started;
                        execution = None;
                    }
                    Err(Errno::EAGAIN | Errno::EINTR) => {}
                    Err(_) => stop = true,
                }
            }
            if stop && !killed {
                match kill(Pid::from_raw(-self.leader.as_raw()), Signal::SIGKILL) {
                    Ok(()) | Err(Errno::ESRCH) => killed = true,
                    Err(_) => return FAILED,
                }
            }
            let mut pause = 1000;
            if killed {
                let reaped = reap_ended(self.leader);
                ended = ended.or(reaped.command);
                if let (Remaining::Nothing, None, Some(status)) =
                    (&reaped.remaining, &execution, ended)
                {
                    let sent = pipes.send(&format!("NDSUP1 cleaned {}\n", status.into_raw()));
                    return if sent { exit_code_of(status) } else { FAILED };
                }
                if reaped.remaining == Remaining::Unknown {
                    pause = 0;
                }
            }
            let caller = (!stop).then_some(pipes);
            stop |= self
                .supervisor
                .wait(caller, execution.as_ref().map(AsFd::as_fd), pause);
        }
    }

    /// The child does the same. Whoever is first, the group exists before anybody sends a signal to it.
    fn make_group_leader(&self) -> nix::Result<()> {
        match setpgid(self.leader, self.leader) {
            // It is executed already, or has ended.
            Err(Errno::EACCES | Errno::ESRCH) => Ok(()),
            result => result,
        }
    }
}
