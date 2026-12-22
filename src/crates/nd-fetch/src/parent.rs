// SPDX-License-Identifier: GPL-3.0-or-later

//! The privileged side: starts a downloader for each task and believes nothing it says.

use crate::cause::Cause;
use crate::child::MAX_FILES;
use crate::client::{Archive, Step};
use crate::config::Settings;
use crate::names::{Reference, Repository};
use crate::protocol::{Frame, Frames, Job, Report, Task, Violation};
use crate::sandbox::{self, Process, User};
use nd_release::{Digest, SignedDocument};
use rustix::net::sockopt::{Timeout, set_socket_timeout};
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use std::ffi::OsString;
use std::fmt::{self, Display};
use std::io::{self, IoSlice, Write};
use std::mem::MaybeUninit;
use std::ops::ControlFlow;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::time::{Duration, Instant};

/// How often the caller hears from us, and so how soon it can cancel.
const TICK: Duration = Duration::from_millis(250);
/// For the child to start, and then to take its job.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// For the document from one source, which is small. Then the next one is asked.
const DOCUMENT_TIMEOUT: Duration = Duration::from_secs(120);
/// The descriptors a child needs besides the archives.
const OWN_FILES: u64 = 32;

/// Downloads releases with the help of a process that has no privileges.
///
/// Call it from a thread that lives as long as the download: the kernel kills the child when that thread ends.
#[derive(Clone, Debug)]
pub struct Downloader {
    /// A program that calls [`crate::child::main`].
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub user: User,
    pub settings: Settings,
}

/// For the caller, who can end the download by returning `Break`.
#[derive(Clone, Debug)]
pub enum Event {
    /// Bytes of all archives together. It comes several times a second, also when nothing has changed.
    Progress { done: u64, total: u64 },
    /// A source failed. The download goes on with the next one, but the administrator should know.
    Failed(Failure),
}

type Observer<'a> = dyn FnMut(Event) -> ControlFlow<()> + 'a;

/// A verified document, or what the caller made of it.
#[derive(Clone, Debug)]
pub struct Found<T> {
    pub value: T,
    /// The number of the source that had it, which should have the archives too.
    pub source: usize,
}

#[derive(Clone, Debug)]
pub struct Failure {
    pub source: Repository,
    /// None if it was the document.
    pub archive: Option<Digest>,
    pub reason: Reason,
}

#[derive(Clone, Debug)]
pub enum Reason {
    Cause(Cause),
    /// The caller did not accept the document, for this reason.
    Rejected(String),
    /// It took too long to deliver the document.
    Timeout,
    /// The downloader died or did something that it never does. A registry may have attacked it.
    Downloader(Option<ExitStatus>),
}

impl Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: ", self.source)?;
        if let Some(digest) = &self.archive {
            write!(f, "archive {digest}: ")?;
        }
        match &self.reason {
            Reason::Cause(cause) => cause.fmt(f),
            Reason::Rejected(reason) => f.write_str(reason),
            Reason::Timeout => f.write_str("it did not deliver the release document in time"),
            Reason::Downloader(status) => {
                f.write_str("the downloader failed unexpectedly while it used this source")?;
                match status {
                    Some(status) => write!(f, " ({status})"),
                    None => Ok(()),
                }
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no source could deliver the release: {}", list(.0))]
    Sources(Vec<Failure>),
    #[error("the download was not finished within the time limit; the next attempt continues it{}", also(.0))]
    Timeout(Vec<Failure>),
    #[error("the download was cancelled")]
    Cancelled,
    #[error("cannot store the download: {0}")]
    File(io::Error),
    #[error("cannot start the downloader: {0}")]
    Start(io::Error),
    #[error(
        "this system has no certificate authorities: install its 'ca-certificates' package, or name a file with 'ca_file'"
    )]
    NoAuthorities,
    #[error("more than {MAX_FILES} archives cannot be downloaded at once")]
    TooMany,
}

fn list(failures: &[Failure]) -> String {
    let all: Vec<_> = failures.iter().map(Failure::to_string).collect();
    all.join("; ")
}

fn also(failures: &[Failure]) -> String {
    match failures {
        [] => String::new(),
        some => format!(" ({})", list(some)),
    }
}

/// How the work of one child ended without success.
enum End {
    Error(Error),
    /// Its last source failed. If it was for an archive, that is in the list of failures already.
    Failed(Cause),
    Timeout,
    Broken(Option<ExitStatus>),
}

impl From<Violation> for End {
    fn from(_: Violation) -> Self {
        End::Broken(None)
    }
}

impl From<Error> for End {
    fn from(error: Error) -> Self {
        End::Error(error)
    }
}

impl Downloader {
    /// Gets the document of a release from the first source that has one which `accept` accepts.
    ///
    /// `accept` has to verify the signature. If the caller wants to stop at a certain document, for example one that
    /// needs a newer manager, it accepts it and returns that as the value.
    pub fn document<T, E: Display>(
        &self,
        reference: &Reference,
        mut accept: impl FnMut(SignedDocument) -> Result<T, E>,
        observer: &mut Observer,
    ) -> Result<Found<T>, Error> {
        let mut failures = Vec::new();
        for source in 0..self.settings.0.sources.len() {
            let task = Task::Document {
                source,
                reference: reference.clone(),
            };
            let time = DOCUMENT_TIMEOUT.min(self.settings.0.total_timeout);
            let reason = match self.run(task, &[], time, &mut failures, observer) {
                Ok(Some(signed)) => match accept(signed) {
                    Ok(value) => return Ok(Found { value, source }),
                    Err(e) => Reason::Rejected(e.to_string()),
                },
                Ok(None) => Reason::Downloader(None),
                Err(End::Error(error)) => return Err(error),
                Err(End::Failed(cause)) => Reason::Cause(cause),
                Err(End::Timeout) => Reason::Timeout,
                Err(End::Broken(status)) => Reason::Downloader(status),
            };
            self.fail(source, None, reason, &mut failures, observer)?;
        }
        Err(Error::Sources(failures))
    }

    /// Downloads archives into files, which may hold the beginning of them from an earlier attempt.
    ///
    /// The digests must come from a verified document. The files must be open for reading and writing, in a directory
    /// that only root can write to. Afterwards they have the right size, but only `nd-release` decides about their
    /// contents. After an error, keep them for the next attempt.
    ///
    /// `first` is the number of the source to start with, usually that of the document.
    pub fn archives(
        &self,
        archives: &[Archive],
        first: usize,
        observer: &mut Observer,
    ) -> Result<(), Error> {
        if archives.is_empty() {
            return Ok(());
        }
        if archives.len() > MAX_FILES {
            return Err(Error::TooMany);
        }
        let end = Instant::now() + self.settings.0.total_timeout;
        let count = self.settings.0.sources.len();
        let mut failures = Vec::new();
        // A child that breaks takes its other sources with it, so another one starts with the next.
        for turn in 0..count {
            let order: Vec<_> = (0..count).map(|i| (first + turn + i) % count).collect();
            let source = order[0];
            let task = Task::Archives {
                archives: archives.iter().map(|a| (a.digest, a.size)).collect(),
                order,
            };
            let time = end.saturating_duration_since(Instant::now());
            let result = self.run(task, archives, time, &mut failures, observer);
            // The child is gone. What it reserved must not stay in the way of the next one.
            for archive in archives.iter().filter(|a| !takes_fair_space(a)) {
                archive.file.set_len(0).map_err(Error::File)?;
            }
            match result {
                Ok(_) => return Ok(()),
                Err(End::Error(error)) => return Err(error),
                Err(End::Failed(_)) => break,
                Err(End::Timeout) => return Err(Error::Timeout(failures)),
                Err(End::Broken(status)) => {
                    let reason = Reason::Downloader(status);
                    self.fail(source, None, reason, &mut failures, observer)?;
                }
            }
        }
        Err(Error::Sources(failures))
    }

    fn fail(
        &self,
        source: usize,
        archive: Option<Digest>,
        reason: Reason,
        failures: &mut Vec<Failure>,
        observer: &mut Observer,
    ) -> Result<(), Error> {
        let failure = Failure {
            source: self.settings.0.sources[source].source.repository.clone(),
            archive,
            reason,
        };
        failures.push(failure.clone());
        tell(observer, Event::Failed(failure))
    }

    /// Lets one child do one task. Returns what it sent if that was a document.
    fn run(
        &self,
        task: Task,
        archives: &[Archive],
        time: Duration,
        failures: &mut Vec<Failure>,
        observer: &mut Observer,
    ) -> Result<Option<SignedDocument>, End> {
        let deadline = Instant::now() + time;
        let largest = archives.iter().map(|a| a.size).max().unwrap_or(0);
        let descriptors = OWN_FILES + archives.len() as u64;
        let mut process =
            sandbox::start(&self.program, &self.args, self.user, largest, descriptors)
                .map_err(Error::Start)?;
        let sources = self.settings.0.sources.len();
        let mut job = Some(Job {
            settings: self.settings.0.clone(),
            task,
        });
        let start_deadline = Instant::now() + START_TIMEOUT;

        let mut frames = Frames::default();
        let mut buffer = vec![0; 64 << 10];
        let (mut document, mut signature) = (None, None);
        let mut done: Vec<u64> = vec![0; archives.len()];
        let total = archives.iter().map(|a| a.size).sum();
        // One source can fail once for each archive.
        let mut failures_left = sources * archives.len();
        let mut told = Instant::now();
        loop {
            if told.elapsed() >= TICK {
                told = Instant::now();
                let done = done.iter().sum();
                tell(observer, Event::Progress { done, total })?;
                if !archives.iter().all(takes_fair_space) {
                    return Err(Violation.into());
                }
            }
            if Instant::now() >= deadline {
                return Err(End::Timeout);
            }
            if job.is_some() && Instant::now() >= start_deadline {
                return Err(Error::Start(io::ErrorKind::TimedOut.into()).into());
            }
            if !process.wait_readable(TICK).map_err(Error::Start)? {
                // Something else may keep the pipe open after its end. Its last words may have come just now.
                match process.ended() {
                    Some(status)
                        if !process
                            .wait_readable(Duration::ZERO)
                            .map_err(Error::Start)? =>
                    {
                        return Err(End::Broken(status));
                    }
                    _ => continue,
                }
            }
            let n = rustix::io::read(&process.pipe, &mut buffer).map_err(|_| Violation)?;
            if n == 0 {
                return Err(End::Broken(settle(&mut process)));
            }
            frames.push(&buffer[..n]);
            while let Some(frame) = frames.next()? {
                match (frame, archives.is_empty()) {
                    (Frame::Report(Report::Ready), _) => {
                        let job = job.take().ok_or(Violation)?;
                        use io::ErrorKind::{BrokenPipe, ConnectionReset};
                        match send(&process, &job, archives) {
                            Ok(()) => {}
                            // It died before it took the job.
                            Err(e) if matches!(e.kind(), BrokenPipe | ConnectionReset) => {
                                return Err(End::Broken(settle(&mut process)));
                            }
                            Err(e) => return Err(Error::Start(e).into()),
                        }
                    }
                    (Frame::Report(Report::NotConfined), _) => {
                        let error = io::Error::other("it still has privileges, or no limits");
                        return Err(Error::Start(error).into());
                    }
                    // Nothing else may come before the job.
                    _ if job.is_some() => return Err(Violation.into()),
                    (Frame::Document(data), true) if document.is_none() => document = Some(data),
                    (Frame::Signature(data), true) if signature.is_none() => signature = Some(data),
                    (Frame::Document(_) | Frame::Signature(_), _) => return Err(Violation.into()),
                    (Frame::Report(Report::Step(step)), _) => match step {
                        Step::Waiting => {}
                        Step::Progress { archive, bytes } => {
                            let size = archives.get(archive).ok_or(Violation)?.size;
                            done[archive] = bytes.min(size);
                        }
                        Step::Failed {
                            source,
                            archive,
                            cause,
                        } => {
                            let archive = archive.and_then(|a| archives.get(a)).ok_or(Violation)?;
                            failures_left = failures_left.checked_sub(1).ok_or(Violation)?;
                            if source >= sources {
                                return Err(Violation.into());
                            }
                            let (archive, reason) = (Some(archive.digest), Reason::Cause(cause));
                            self.fail(source, archive, reason, failures, observer)?;
                        }
                    },
                    (Frame::Report(Report::Failed(cause)), _) => return Err(End::Failed(cause)),
                    (Frame::Report(Report::File(errno)), _) => {
                        let error = io::Error::from_raw_os_error(errno);
                        return Err(Error::File(error).into());
                    }
                    (Frame::Report(Report::NoAuthorities), _) => {
                        return Err(Error::NoAuthorities.into());
                    }
                    (Frame::Report(Report::Done), false) => {
                        // Before looking at the files, so that it cannot change them any more.
                        drop(process);
                        let fine = |a: &Archive| has_right_size(a) && takes_fair_space(a);
                        return match archives.iter().all(fine) {
                            true => Ok(None),
                            false => Err(Violation.into()),
                        };
                    }
                    (Frame::Report(Report::Done), true) => {
                        let (Some(document), Some(signature)) = (document, signature) else {
                            return Err(Violation.into());
                        };
                        return Ok(Some(SignedDocument {
                            document,
                            signature,
                        }));
                    }
                }
            }
        }
    }
}

fn tell(observer: &mut Observer, event: Event) -> Result<(), Error> {
    match observer(event) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(()) => Err(Error::Cancelled),
    }
}

fn has_right_size(archive: &Archive) -> bool {
    archive
        .file
        .metadata()
        .is_ok_and(|m| m.len() == archive.size)
}

/// The limit on file size does not cover space that is reserved behind the end of a file, on ext4 for one. What some file
/// systems reserve by themselves is about as large as the file.
fn takes_fair_space(archive: &Archive) -> bool {
    let most = archive.size.saturating_mul(4).saturating_add(64 << 20);
    archive
        .file
        .metadata()
        .is_ok_and(|m| m.blocks() * 512 <= most)
}

/// The end of the pipe comes a moment before the end of the process.
fn settle(process: &mut Process) -> Option<ExitStatus> {
    let end = Instant::now() + Duration::from_secs(1);
    loop {
        match process.ended() {
            Some(status) => return status,
            None if Instant::now() >= end => return None,
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// Sends the files with the first byte of the job.
fn send(process: &Process, job: &Job, archives: &[Archive]) -> io::Result<()> {
    let data = serde_json::to_vec(job)?;
    set_socket_timeout(&process.socket, Timeout::Send, Some(START_TIMEOUT))?;
    let files: Vec<BorrowedFd> = archives.iter().map(|a| a.file.as_fd()).collect();
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FILES))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !files.is_empty() {
        control.push(SendAncillaryMessage::ScmRights(&files));
    }
    let (first, rest) = data.split_at(1);
    sendmsg(
        &process.socket,
        &[IoSlice::new(first)],
        &mut control,
        SendFlags::NOSIGNAL,
    )?;
    let mut socket = UnixStream::from(process.socket.try_clone()?);
    socket.write_all(rest)?;
    socket.shutdown(std::net::Shutdown::Write)
}
