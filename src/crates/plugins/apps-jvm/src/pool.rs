// SPDX-License-Identifier: GPL-3.0-or-later
//! The reader processes and the threads that feed them.
//!
//! Each of the two lanes is a thread with a reader of its own. Looking a file up and reading it
//! can hang (a file system of the watched process that does not answer), so neither happens on the
//! caller's thread: a lane that hangs keeps its one job, and the other goes on. A reader that
//! is late, dies or talks nonsense is killed and replaced, after a growing pause.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::IoSlice;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{
    AddressFamily, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags,
    SocketType, socketpair,
};

use crate::perfdata::{DecodeError, Reading};
use crate::program::ReaderProgram;
use crate::source::{self, Owner, SourceError};
use crate::wire;

const LANES: usize = 2;
const START_LIMIT: Duration = Duration::from_secs(1);
const READ_LIMIT: Duration = Duration::from_millis(350);
const FIRST_PAUSE: Duration = Duration::from_millis(100);
const LONGEST_PAUSE: Duration = Duration::from_secs(5);

/// Why there is no reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    Source(SourceError),
    Decode(DecodeError),
    TimedOut,
    ReaderExited,
    Channel,
    BadReply,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ReaderState {
    #[default]
    Offline,
    Online,
    Lost,
    Incompatible,
}

/// Failures of reader processes since the start, one for each reader given up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Failures {
    pub timeouts: u64,
    pub exits: u64,
    pub invalid_replies: u64,
    pub startup: u64,
    pub transport: u64,
}

pub type Outcomes = HashMap<Owner, Result<Reading, Miss>>;

#[derive(Default)]
struct State {
    queue: VecDeque<(u64, Owner)>,
    stop: bool,
    /// No JVM is left: end the readers.
    sleep: bool,
    failures: Failures,
    ready: [bool; LANES],
    /// The lane pauses after a failure and takes no job.
    resting: [bool; LANES],
    lost: Option<ReaderState>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    proc_root: PathBuf,
    program: ReaderProgram,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // the state is plain counters and flags: usable whatever happened to a lane
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Done {
    round: u64,
    owner: Owner,
    outcome: Result<Reading, Miss>,
}

pub struct Pool {
    shared: Arc<Shared>,
    done: Receiver<Done>,
    sender: Sender<Done>,
    /// Queued or being read. An owner whose lane hangs is not queued a second time.
    busy: HashSet<Owner>,
    round: u64,
    started: bool,
}

impl Pool {
    pub fn new(proc_root: PathBuf, program: ReaderProgram) -> Pool {
        let (sender, done) = channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            proc_root,
            program,
        });
        Pool {
            shared,
            done,
            sender,
            busy: HashSet::new(),
            round: 0,
            started: false,
        }
    }

    fn start(&mut self) -> std::io::Result<()> {
        if self.started {
            return Ok(());
        }
        for lane in 0..LANES {
            let shared = Arc::clone(&self.shared);
            let sender = self.sender.clone();
            std::thread::Builder::new()
                .name(format!("jvm-reader-{lane}"))
                .spawn(move || Lane::new(lane, shared, sender).run())?;
        }
        self.started = true;
        Ok(())
    }

    /// Reads the files of `owners`, waiting no longer than `budget`. An owner without an entry
    /// in the answer was not read in time.
    pub fn read(&mut self, owners: &[Owner], budget: Duration) -> Outcomes {
        let mut outcomes = Outcomes::new();
        if owners.is_empty() || self.start().is_err() {
            return outcomes;
        }
        self.round += 1;
        let mut waiting = HashSet::new();
        {
            let mut state = self.shared.lock();
            state.sleep = false;
            // what was not begun in time is asked again, in the order of this round
            for (_, owner) in state.queue.drain(..) {
                self.busy.remove(&owner);
            }
            for &owner in owners {
                if self.busy.insert(owner) {
                    state.queue.push_back((self.round, owner));
                    waiting.insert(owner);
                } else {
                    // a lane still hangs on it
                    outcomes.insert(owner, Err(Miss::TimedOut));
                }
            }
        }
        self.shared.wake.notify_all();

        let deadline = Instant::now() + budget;
        while !waiting.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.done.recv_timeout(left.min(Duration::from_millis(10))) {
                Ok(done) => {
                    self.busy.remove(&done.owner);
                    if done.round == self.round {
                        waiting.remove(&done.owner);
                        outcomes.insert(done.owner, done.outcome);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.shared.lock().resting.iter().all(|&resting| resting) {
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        outcomes
    }

    /// Ends the reader processes until the next [`Pool::read`].
    pub fn sleep(&mut self) {
        let mut state = self.shared.lock();
        state.sleep = true;
        state.lost = None;
        drop(state);
        self.shared.wake.notify_all();
    }

    pub fn state(&self) -> (ReaderState, Failures) {
        let state = self.shared.lock();
        let reader = if state.sleep {
            ReaderState::Offline
        } else if state.ready.contains(&true) {
            ReaderState::Online
        } else {
            state.lost.unwrap_or_default()
        };
        (reader, state.failures)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
        // the lanes are not joined: one may hang in a file system, and the program must end
        let deadline = Instant::now() + Duration::from_millis(100);
        while Arc::strong_count(&self.shared) > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

struct Lane {
    index: usize,
    shared: Arc<Shared>,
    done: Sender<Done>,
    reader: Option<Reader>,
    /// A killed reader that has not ended yet: no new one before it has.
    dying: Option<Child>,
    retry_at: Instant,
    pause: Duration,
}

impl Lane {
    fn new(index: usize, shared: Arc<Shared>, done: Sender<Done>) -> Lane {
        Lane {
            index,
            shared,
            done,
            reader: None,
            dying: None,
            retry_at: Instant::now(),
            pause: FIRST_PAUSE,
        }
    }

    fn run(mut self) {
        while let Some((round, owner)) = self.next_job() {
            let outcome = self.read(owner);
            let done = Done {
                round,
                owner,
                outcome,
            };
            if self.done.send(done).is_err() {
                break;
            }
        }
        self.end_reader();
    }

    fn set(&self, change: impl FnOnce(&mut State, usize)) {
        change(&mut self.shared.lock(), self.index);
    }

    fn next_job(&mut self) -> Option<(u64, Owner)> {
        let shared = Arc::clone(&self.shared);
        let mut state = shared.lock();
        loop {
            if state.stop {
                return None;
            }
            if state.sleep && state.queue.is_empty() && self.reader.is_some() {
                drop(state);
                self.end_reader();
                state = shared.lock();
                if let Some(ready) = state.ready.get_mut(self.index) {
                    *ready = false;
                }
                self.pause = FIRST_PAUSE;
                continue;
            }
            let rest = self.retry_at.saturating_duration_since(Instant::now());
            if let Some(resting) = state.resting.get_mut(self.index) {
                *resting = !rest.is_zero();
            }
            if rest.is_zero() {
                if let Some(job) = state.queue.pop_front() {
                    return Some(job);
                }
            }
            state = if rest.is_zero() {
                shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner)
            } else {
                shared
                    .wake
                    .wait_timeout(state, rest)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            };
        }
    }

    fn end_reader(&mut self) {
        if let Some(reader) = self.reader.take() {
            self.dying = reader.end();
        }
    }

    /// Gives the reader up after a failure.
    fn lose(&mut self, count: impl FnOnce(&mut Failures), state_then: ReaderState) {
        self.end_reader();
        self.retry_at = Instant::now() + self.pause;
        self.pause = (self.pause * 2).min(LONGEST_PAUSE);
        self.set(|state, lane| {
            count(&mut state.failures);
            state.lost = Some(state_then);
            if let Some(ready) = state.ready.get_mut(lane) {
                *ready = false;
            }
            if let Some(resting) = state.resting.get_mut(lane) {
                *resting = true;
            }
        });
    }

    fn ensure_reader(&mut self) -> Result<(), Miss> {
        if self.reader.is_some() {
            return Ok(());
        }
        if let Some(child) = &mut self.dying {
            if matches!(child.try_wait(), Ok(None)) {
                return Err(Miss::ReaderExited);
            }
            self.dying = None;
        }
        match Reader::start(&self.shared.program) {
            Ok(reader) => {
                self.reader = Some(reader);
                self.set(|state, lane| {
                    if let Some(ready) = state.ready.get_mut(lane) {
                        *ready = true;
                    }
                });
                Ok(())
            }
            Err(failure) => {
                let state = match failure {
                    StartFailure::Incompatible => ReaderState::Incompatible,
                    StartFailure::Failed => ReaderState::Lost,
                };
                self.lose(|f| f.startup += 1, state);
                Err(Miss::ReaderExited)
            }
        }
    }

    fn read(&mut self, owner: Owner) -> Result<Reading, Miss> {
        self.ensure_reader()?;
        let source = source::open(&self.shared.proc_root, owner).map_err(Miss::Source)?;
        let Some(reader) = &mut self.reader else {
            return Err(Miss::ReaderExited);
        };
        let outcome = match reader.read(source.file.as_fd()) {
            Ok(outcome) => outcome,
            Err(miss) => {
                let count: fn(&mut Failures) = match miss {
                    Miss::TimedOut => |f| f.timeouts += 1,
                    Miss::ReaderExited => |f| f.exits += 1,
                    Miss::BadReply => |f| f.invalid_replies += 1,
                    _ => |f| f.transport += 1,
                };
                self.lose(count, ReaderState::Lost);
                return Err(miss);
            }
        };
        self.pause = FIRST_PAUSE;
        // the reader saw some file; make sure it is still the one of this process
        source.verify(owner).map_err(Miss::Source)?;
        outcome.map_err(Miss::Decode)
    }
}

#[derive(Debug)]
enum StartFailure {
    Failed,
    Incompatible,
}

struct Reader {
    child: Child,
    socket: OwnedFd,
    requests: u64,
}

impl Reader {
    fn start(program: &ReaderProgram) -> Result<Reader, StartFailure> {
        use StartFailure::{Failed, Incompatible};

        let flags = SocketFlags::CLOEXEC;
        let (ours, theirs) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None)
            .map_err(|_| Failed)?;
        let (mut command, _pinned) = program.command().map_err(|_| Failed)?;
        let child = command
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::from(theirs))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failed)?;
        // the command still holds the reader's end: without it, its death is seen
        drop(command);

        let mut reader = Reader {
            child,
            socket: ours,
            requests: 0,
        };
        let mut hello = [0; wire::HELLO_BYTES + 1];
        match reader.receive(&mut hello, START_LIMIT) {
            Ok(n) if hello.get(..n) == Some(&wire::hello()[..]) => Ok(reader),
            received => {
                let failure = if received.is_ok() {
                    Incompatible
                } else {
                    Failed
                };
                // nothing was sent to it: it ends on its own
                let _ = reader.child.kill();
                let _ = reader.child.wait();
                Err(failure)
            }
        }
    }

    /// The outer error is a failure of the reader, the inner one of the file.
    fn read(&mut self, file: BorrowedFd<'_>) -> Result<wire::Outcome, Miss> {
        self.requests += 1;
        let request = wire::request(self.requests);
        let files = [file];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        control.push(SendAncillaryMessage::ScmRights(&files));
        rustix::net::sendmsg(
            &self.socket,
            &[IoSlice::new(&request)],
            &mut control,
            SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
        )
        .map_err(|error| match error {
            rustix::io::Errno::PIPE | rustix::io::Errno::CONNRESET => Miss::ReaderExited,
            _ => Miss::Channel,
        })?;
        let mut reply = [0; wire::REPLY_BYTES + 1];
        let n = self.receive(&mut reply, READ_LIMIT)?;
        reply
            .get(..n)
            .and_then(|bytes| wire::decode_reply(bytes, self.requests))
            .ok_or(Miss::BadReply)
    }

    fn receive(&self, buffer: &mut [u8], limit: Duration) -> Result<usize, Miss> {
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let timeout = Timespec {
                tv_sec: left.as_secs() as i64,
                tv_nsec: left.subsec_nanos().into(),
            };
            let mut polled = [PollFd::new(&self.socket, PollFlags::IN)];
            match poll(&mut polled, Some(&timeout)) {
                Ok(0) => return Err(Miss::TimedOut),
                Ok(_) => break,
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => return Err(Miss::Channel),
            }
        }
        match rustix::net::recv(&self.socket, buffer, RecvFlags::DONTWAIT) {
            Ok((0, _)) | Err(rustix::io::Errno::CONNRESET) => Err(Miss::ReaderExited),
            Ok((n, _)) => Ok(n),
            Err(_) => Err(Miss::Channel),
        }
    }

    /// Kills the process. Returns it if it has not ended yet, as when it hangs in a read.
    fn end(mut self) -> Option<Child> {
        let _ = self.child.kill();
        for _ in 0..20 {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Some(self.child)
    }
}
