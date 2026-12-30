// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the plugins of `nd-process` over sessions.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use nd_functions::{Link, Remote};
use nd_model::Hosts;
use nd_process::Stdin;
use nd_process::plugins::{End, Handler, Lines, Plugin, Report};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::{Definers, Outcome, Outward, Session, Stop};

/// How much may wait for a plugin to read it. A plugin that reads gets thousands of calls at once when its jobs are set
/// up, so both are wide; one that does not read must not keep every call.
const QUEUE_BYTES: usize = 16 * 1024 * 1024;
const QUEUE_MESSAGES: usize = 8192;
const SAY_EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Waiting {
    bytes: AtomicUsize,
    messages: AtomicUsize,
}

impl Waiting {
    fn written(&self, length: usize) {
        self.bytes.fetch_sub(length, Ordering::Relaxed);
        self.messages.fetch_sub(1, Ordering::Relaxed);
    }
}

/// What the daemon writes to a plugin: queued, so that the sender never waits for the plugin.
pub struct StdinLink {
    queue: mpsc::UnboundedSender<Vec<u8>>,
    waiting: Arc<Waiting>,
    plugin: String,
    /// Messages refused since it was said last, and when that was.
    refused: Mutex<(u64, Option<Instant>)>,
}

impl StdinLink {
    fn new(plugin: &str) -> (Self, mpsc::UnboundedReceiver<Vec<u8>>) {
        let (queue, queued) = mpsc::unbounded_channel();
        let link = Self {
            queue,
            waiting: Arc::default(),
            plugin: plugin.to_owned(),
            refused: Mutex::default(),
        };
        (link, queued)
    }

    fn say_full(&self) {
        let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        refused.0 += 1;
        if refused.1.is_none_or(|said| said.elapsed() >= SAY_EVERY) {
            tracing::error!(
                plugin = %self.plugin,
                refused = refused.0,
                "the plugin does not read what it is sent; refusing what does not fit its queue"
            );
            *refused = (0, Some(Instant::now()));
        }
    }
}

impl Link for StdinLink {
    fn send(&self, message: Vec<u8>) -> bool {
        let length = message.len();
        let bytes = self.waiting.bytes.fetch_add(length, Ordering::Relaxed);
        let messages = self.waiting.messages.fetch_add(1, Ordering::Relaxed);
        // one that is alone is always taken; a cancel is owed for a call that was taken, so there are no more of them
        let is_full = messages >= QUEUE_MESSAGES
            || messages > 0 && bytes.saturating_add(length) > QUEUE_BYTES;
        if is_full && !message.starts_with(b"FUNCTION_CANCEL ") {
            self.waiting.written(length);
            self.say_full();
            return false;
        }
        self.queue.send(message).is_ok()
    }
    fn supports_progress(&self) -> bool {
        true
    }
}

/// What the daemon gives to each run of a plugin.
pub trait Connect: Send + Sync + 'static {
    type Out: Outward + 'static;
    /// `remote` is the provider of the functions and configurations of this run: hand it the results, and register them
    /// with it. It is closed when the run ends.
    fn connect(&self, plugin: &Plugin, remote: &Arc<Remote<StdinLink>>) -> Self::Out;
}

/// One run of a plugin. It ends when this is dropped, also by a panic: else its virtual nodes would stay online, and
/// the calls of its functions would wait.
struct Run<O: Outward> {
    session: Session<O>,
    remote: Arc<Remote<StdinLink>>,
    writer: JoinHandle<()>,
}

impl<O: Outward + 'static> Run<O> {
    /// Feeds a line on a thread for blocking work, so that only this plugin waits. A panic there closes the run and goes
    /// on here. `None` when the runtime ends.
    async fn feed_off_worker(mut self, line: Vec<u8>) -> Option<(Self, Result<Outcome, Stop>)> {
        let task = tokio::task::spawn_blocking(move || {
            let fed = self.session.feed(&line, &mut Vec::new());
            (self, fed)
        });
        match task.await {
            Ok(done) => Some(done),
            Err(e) => match e.try_into_panic() {
                Ok(panic) => resume_unwind(panic),
                Err(_) => None,
            },
        }
    }
}

impl<O: Outward> Drop for Run<O> {
    fn drop(&mut self) {
        // a second panic here would end the daemon
        if catch_unwind(AssertUnwindSafe(|| self.session.finish())).is_err() {
            tracing::error!("the end of a plugin's session panicked");
        }
        self.remote.close();
        // whoever still holds the provider keeps the queue open
        self.writer.abort();
    }
}

pub struct PluginHandler<C> {
    definers: Definers,
    hosts: Arc<Hosts>,
    connect: C,
}

impl<C: Connect> PluginHandler<C> {
    pub fn new(hosts: Arc<Hosts>, connect: C) -> Self {
        Self {
            definers: Definers::default(),
            hosts,
            connect,
        }
    }
}

impl<C: Connect> Handler for PluginHandler<C> {
    async fn serve(&self, plugin: &Plugin, lines: &mut Lines, stdin: &Stdin) -> Report {
        let Some(localhost) = self.hosts.localhost() else {
            return Report {
                collections: 0,
                end: End::Retry,
            };
        };
        let (link, mut queued) = StdinLink::new(&plugin.name);
        let waiting = link.waiting.clone();
        let stdin = stdin.clone();
        // a task of its own: a plugin that does not read must not stop us from reading it
        let writer = tokio::spawn(async move {
            while let Some(message) = queued.recv().await {
                if stdin.write_all(&message).await.is_err() {
                    break;
                }
                waiting.written(message.len());
            }
        });
        let remote = Arc::new(Remote::new(link));
        let out = self.connect.connect(plugin, &remote);
        let mut session = Session::plugin(
            self.hosts.clone(),
            localhost,
            &plugin.filename,
            plugin.update_every,
            out,
        );
        session.share_definers(&self.definers);
        let mut run = Run {
            session,
            remote,
            writer,
        };
        let mut end = End::Closed;
        // for plugins nothing is appended: only children are answered
        let mut reply = Vec::new();
        while let Some(line) = lines.next().await {
            let fed = if run.session.may_wait(line) {
                let line = line.to_vec();
                match run.feed_off_worker(line).await {
                    Some((back, fed)) => {
                        run = back;
                        fed
                    }
                    // the runtime ends
                    None => {
                        return Report {
                            collections: 0,
                            end: End::Closed,
                        };
                    }
                }
            } else {
                run.session.feed(line, &mut reply)
            };
            if let Err(stop) = fed {
                end = match stop {
                    Stop::Disable => End::Disabled,
                    Stop::Exit => End::Closed,
                    Stop::Retry => End::Retry,
                    Stop::Protocol(why) => {
                        tracing::error!(plugin = %plugin.name, %why, "disconnecting the plugin");
                        End::ProtocolError
                    }
                };
                break;
            }
            // lines that are already there do not yield by themselves
            tokio::task::consume_budget().await;
        }
        let collections = run.session.collections();
        drop(run);
        Report { collections, end }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_is_bounded_in_number_and_cancels_still_pass() {
        let (link, mut queued) = StdinLink::new("x");
        let taken = (0..2 * QUEUE_MESSAGES)
            .take_while(|_| link.send(vec![b'x']))
            .count();
        assert_eq!(taken, QUEUE_MESSAGES);
        assert!(link.send(b"FUNCTION_CANCEL 1\n".to_vec()));
        for _ in 0..2 {
            link.waiting.written(queued.try_recv().unwrap().len());
        }
        assert!(link.send(vec![b'x']));
    }
}
