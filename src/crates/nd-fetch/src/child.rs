// SPDX-License-Identifier: GPL-3.0-or-later

//! The process that talks to the network.

use crate::client::{Archive, Client, Stop};
use crate::protocol::{Frame, Job, Report, Task};
use crate::sandbox;
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
use rustix::process::{DumpableBehavior, set_dumpable_behavior};
use std::fs::File;
use std::io::{self, IoSliceMut, Read};
use std::mem::MaybeUninit;
use std::ops::ControlFlow;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

/// The most files that the kernel passes in one message.
pub(crate) const MAX_FILES: usize = 253;

const MAX_JOB_SIZE: u64 = 32 << 20;

/// Does what [`crate::Downloader`] asks for. This must be all that the process does: it closes every descriptor that it
/// inherited, and takes over its standard input and output.
pub fn main() -> ExitCode {
    close_inherited();
    let stdout = io::stdout().as_fd().try_clone_to_owned();
    let stdin = io::stdin().as_fd().try_clone_to_owned();
    let (Ok(stdin), Ok(stdout)) = (stdin, stdout) else {
        return ExitCode::FAILURE;
    };
    let answers = File::from(stdout);
    let send = |frame: Frame| frame.write(&answers);
    let report = |report| send(Frame::Report(report));

    // Other processes of the same user could otherwise read the credentials and the files from this one.
    if !sandbox::is_confined() || set_dumpable_behavior(DumpableBehavior::NotDumpable).is_err() {
        let _ = report(Report::NotConfined);
        return ExitCode::FAILURE;
    }
    sandbox::forbid_namespaces();
    let received = report(Report::Ready).and_then(|()| receive(stdin.into()));
    let Ok((job, files)) = received else {
        return ExitCode::FAILURE;
    };
    let result = match run(job, &files, &send) {
        Ok(()) => Report::Done,
        Err(Problem::NoAuthorities) => Report::NoAuthorities,
        Err(Problem::Stop(Stop::Source(cause))) => Report::Failed(cause),
        Err(Problem::Stop(Stop::File(e))) => Report::File(e.raw_os_error().unwrap_or_default()),
        // The parent is gone.
        Err(Problem::Stop(Stop::Cancelled)) => return ExitCode::FAILURE,
    };
    match report(result) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

enum Problem {
    NoAuthorities,
    Stop(Stop),
}

impl From<Stop> for Problem {
    fn from(stop: Stop) -> Self {
        Problem::Stop(stop)
    }
}

fn run(job: Job, files: &[File], send: &dyn Fn(Frame) -> io::Result<()>) -> Result<(), Problem> {
    let mut observer = |step| match send(Frame::Report(Report::Step(step))) {
        Ok(()) => ControlFlow::Continue(()),
        Err(_) => ControlFlow::Break(()),
    };
    let settings = crate::config::Settings(job.settings);
    let mut client = Client::new(&settings).map_err(|_| Problem::NoAuthorities)?;
    match job.task {
        Task::Document { source, reference } => {
            let signed = client.document(source, &reference, &mut observer)?;
            send(Frame::Document(signed.document))
                .and_then(|()| send(Frame::Signature(signed.signature)))
                .map_err(|_| Stop::Cancelled)?;
        }
        Task::Archives { archives, order } => {
            let archives: Vec<_> = archives
                .into_iter()
                .zip(files)
                .map(|((digest, size), file)| Archive { digest, size, file })
                .collect();
            client.archives(&archives, &order, &mut observer)?;
        }
    }
    Ok(())
}

/// The files come with the first byte.
fn receive(socket: UnixStream) -> io::Result<(Job, Vec<File>)> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FILES))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut data = vec![0; 1];
    recvmsg(
        &socket,
        &mut [IoSliceMut::new(&mut data)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    let mut files = Vec::new();
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(fds) = message {
            files.extend(fds.map(|fd: OwnedFd| File::from(fd)));
        }
    }
    socket.take(MAX_JOB_SIZE).read_to_end(&mut data)?;
    Ok((serde_json::from_slice(&data)?, files))
}

/// The parent may have files open that are none of our business.
fn close_inherited() {
    let close = |fd| {
        // One of the numbers was that of the directory with the numbers, which is closed already.
        // SAFETY: nothing in this process has opened a file yet, so nobody relies on this number.
        #[allow(unsafe_code)]
        let _ = unsafe { rustix::io::try_close(fd) };
    };
    let open: Vec<i32> = match std::fs::read_dir("/proc/self/fd") {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect(),
        // Without /proc. A process has seldom more.
        Err(_) => (3..1 << 16).collect(),
    };
    open.into_iter().filter(|fd| *fd > 2).for_each(close);
}
