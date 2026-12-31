// SPDX-License-Identifier: GPL-3.0-or-later
//! The thread that asks the daemon what cgroups are, so that no scan waits for an answer.

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::Instant,
};

use netipc::{
    protocol::{
        CGROUP_LOOKUP_KNOWN, CGROUP_LOOKUP_OVERSIZED_ITEM, CGROUP_LOOKUP_PAYLOAD_EXCEEDED,
        CGROUP_LOOKUP_UNKNOWN_PERMANENT, CgroupsLookupItemView, NipcError,
    },
    service::cgroups_lookup::{CgroupsLookupClient, ClientConfig},
};

use super::{Answer, Answered, Container, Outcome, RETRY};
use crate::ipc::{Endpoint, Latency, PREFERRED_PROFILE, PROFILES};

const SERVICE: &str = "cgroups-lookup";
/// Paths in one request.
const BATCH: usize = 256;
const TIMEOUT_MS: u32 = 5000;

/// Numbers for the charts about the plugin.
#[derive(Debug, Default)]
pub struct Requests {
    pub sent: AtomicU64,
    pub answered: AtomicU64,
    pub timed_out: AtomicU64,
    pub failed: AtomicU64,
    pub connects: AtomicU64,
    pub disconnects: AtomicU64,
    pub latency: Latency,
}

/// The thread lives as long as this.
pub struct Client {
    questions: Sender<Vec<Arc<str>>>,
    pub requests: Arc<Requests>,
}

impl Client {
    /// `answered` is called by the thread, and says whether somebody still wants the answers.
    pub fn start(
        endpoint: &Endpoint,
        answered: impl Fn(Answered) -> bool + Send + 'static,
    ) -> std::io::Result<Self> {
        let (questions, asked) = channel();
        let requests = Arc::new(Requests::default());
        let config = ClientConfig {
            supported_profiles: PROFILES,
            preferred_profiles: PREFERRED_PROFILE,
            auth_token: endpoint.token,
            ..ClientConfig::default()
        };
        let directory = endpoint.directory.clone();
        let counted = requests.clone();
        std::thread::Builder::new()
            .name("P[appscgroupipc]".into())
            .spawn(move || {
                let mut client = CgroupsLookupClient::new(&directory.path, SERVICE, config);
                client.set_call_timeout(TIMEOUT_MS);
                let connection = Connection {
                    client,
                    requests: counted,
                    connected: false,
                    missed: false,
                    failure_logged: false,
                    retry_at: None,
                };
                connection.run(&asked, answered);
            })?;
        Ok(Self {
            questions,
            requests,
        })
    }

    pub fn ask(&self, paths: Vec<Arc<str>>) {
        if !paths.is_empty() {
            // the thread only ends when we do
            let _ = self.questions.send(paths);
        }
    }
}

struct Connection {
    client: CgroupsLookupClient,
    requests: Arc<Requests>,
    connected: bool,
    /// It was logged that the daemon is not there.
    missed: bool,
    failure_logged: bool,
    retry_at: Option<Instant>,
}

impl Connection {
    fn run(mut self, asked: &Receiver<Vec<Arc<str>>>, answered: impl Fn(Answered) -> bool) {
        let mut waiting = VecDeque::new();
        loop {
            // new questions are taken at once, but only waited for when there is nothing else to do
            let more = if waiting.is_empty() {
                asked.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                let pause = self.retry_at.map(|at| at.duration_since(Instant::now()));
                asked.recv_timeout(pause.unwrap_or_default())
            };
            match more {
                Ok(paths) => waiting.extend(paths),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let lost = match self.connect() {
                Ok(()) => false,
                Err(lost) if lost => true,
                Err(_) => continue,
            };
            let count = if lost { 0 } else { waiting.len().min(BATCH) };
            let paths: Vec<Arc<str>> = waiting.drain(..count).collect();
            let outcome = if lost {
                Outcome::Lost
            } else {
                self.ask(&paths)
            };
            if !answered(Answered { paths, outcome }) {
                return;
            }
        }
    }

    /// Err when the daemon cannot be reached: true if it could be before.
    fn connect(&mut self) -> Result<(), bool> {
        if !self.client.ready() {
            if self.retry_at.is_some_and(|at| Instant::now() < at) {
                return Err(false);
            }
            self.requests.connects.fetch_add(1, Relaxed);
            self.client.refresh();
        }
        if self.client.ready() {
            if !self.connected {
                tracing::info!("connected to the service {SERVICE}");
            }
            self.connected = true;
            self.retry_at = None;
            return Ok(());
        }
        self.retry_at = Some(Instant::now() + RETRY);
        if self.connected {
            self.connected = false;
            self.requests.disconnects.fetch_add(1, Relaxed);
            tracing::warn!(
                "lost the service {SERVICE}; containers stay without names until it is back"
            );
            return Err(true);
        }
        if !self.missed {
            self.missed = true;
            tracing::info!("the service {SERVICE} is not there yet; it is tried again");
        }
        Err(false)
    }

    fn ask(&mut self, paths: &[Arc<str>]) -> Outcome {
        let names: Vec<&[u8]> = paths.iter().map(|path| path.as_bytes()).collect();
        self.requests.sent.fetch_add(1, Relaxed);
        let start = Instant::now();
        let response = self.client.call(&names);
        self.requests.latency.observe(start.elapsed());
        let answers = response.and_then(|response| {
            if response.item_count as usize != paths.len() {
                return Err(NipcError::BadItemCount);
            }
            let answers = (0..response.item_count)
                .map(|at| response.item(at).and_then(|item| answer(&item)))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((response.generation, answers))
        });
        match answers {
            Ok((generation, answers)) => {
                self.failure_logged = false;
                self.requests.answered.fetch_add(1, Relaxed);
                Outcome::Answers(generation, answers)
            }
            Err(error) => {
                let timeout = matches!(error, NipcError::Timeout);
                let count = if timeout {
                    &self.requests.timed_out
                } else {
                    &self.requests.failed
                };
                count.fetch_add(1, Relaxed);
                if !self.failure_logged {
                    self.failure_logged = true;
                    tracing::warn!("a request to the service {SERVICE} failed: {error:?}");
                }
                if timeout {
                    Outcome::Failed
                } else {
                    Outcome::Lost
                }
            }
        }
    }
}

fn answer(item: &CgroupsLookupItemView<'_>) -> Result<Answer, NipcError> {
    let text = |bytes: &[u8]| -> Box<str> { String::from_utf8_lossy(bytes).into() };
    match item.status {
        CGROUP_LOOKUP_KNOWN => {}
        // its labels do not fit into an answer, and will not later
        CGROUP_LOOKUP_UNKNOWN_PERMANENT | CGROUP_LOOKUP_OVERSIZED_ITEM => return Ok(Answer::Never),
        // the library asks again for these itself
        CGROUP_LOOKUP_PAYLOAD_EXCEEDED => return Err(NipcError::BadLayout),
        _ => return Ok(Answer::Later),
    }
    let labels = (0..u32::from(item.label_count))
        .map(|at| {
            let label = item.label(at)?;
            Ok((text(label.key.as_bytes()), text(label.value.as_bytes())))
        })
        .collect::<Result<_, NipcError>>()?;
    Ok(Answer::Known(Arc::new(Container {
        orchestrator: item.orchestrator,
        name: text(item.name.as_bytes()),
        labels,
    })))
}
