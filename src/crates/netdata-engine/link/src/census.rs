//! The census: a dummy service, in two versions, that counts the nodes of a
//! subtree. It belongs to no engine; it exists, for tests and for the
//! development probe, as the model of a service that asks its children. The
//! schemas are `proto/census_v1.proto` and `proto/census_v2.proto`; version 2
//! adds the host name of each node.
//!
//! An engine answers for itself, asks its direct children through the
//! manager its handler finds in the request, with less time than it has, and
//! returns one entry per node of its subtree, never fewer than the nodes it
//! knows of. Its request carries the nodes whose engines already asked, so
//! two parents that stream to each other do not ask each other without end.
//!
//! Its limit: one reply is one message, and a message is at most the part of
//! the link (64 MiB by default): about 800 000 nodes in version 1, about
//! 650 000 in version 2 with host names of 20 bytes. Every engine on the way
//! holds a whole reply while it merges it, and the account of the link does
//! not count that copy. A real service streams its result; the census is a
//! proof.
//!
//! The servers and the clients lift tonic's own limit on a received message
//! (4 MiB): the link refuses what can never fit its part.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::{CallError, Callers, Deadline, LinkChannel, Manager, Repeat, Services};

/// Messages and the client and server of version 1, generated from
/// `proto/census_v1.proto`.
pub mod v1 {
    include!("generated/netdata.engine.census.v1.rs");
}

/// Messages and the client and server of version 2, generated from
/// `proto/census_v2.proto`.
pub mod v2 {
    include!("generated/netdata.engine.census.v2.rs");
}

/// The time a handler has when its caller set none.
const NO_DEADLINE: Duration = Duration::from_secs(30);

/// A version of the census.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    V1,
    V2,
}

impl Version {
    /// The number in the `version` field of an entry.
    pub fn number(self) -> u32 {
        match self {
            Version::V1 => 1,
            Version::V2 => 2,
        }
    }
}

/// The handlers of the census of one engine, which has version 1 only or
/// both versions.
///
/// For tests, it waits before every handler answers, as long as
/// [`CensusService::set_wait`] says, and counts the handlers that ran.
#[derive(Debug, Clone)]
pub struct CensusService {
    newest: Version,
    wait: Arc<Mutex<Duration>>,
    ran: Arc<tokio::sync::watch::Sender<usize>>,
}

impl CensusService {
    /// The census of an engine whose newest version is `newest`: version 1
    /// only, or both.
    pub fn new(newest: Version) -> CensusService {
        CensusService {
            newest,
            wait: Arc::new(Mutex::new(Duration::ZERO)),
            ran: Arc::new(tokio::sync::watch::channel(0).0),
        }
    }

    /// The newest version this engine has, the one its own census answers
    /// in.
    pub fn newest(&self) -> Version {
        self.newest
    }

    /// From now on every handler waits `wait` before it answers.
    pub fn set_wait(&self, wait: Duration) {
        *self.wait.lock().unwrap_or_else(|e| e.into_inner()) = wait;
    }

    /// The number of handlers that ran, of both versions; it moves when a
    /// handler starts. A call refused by its callers runs no handler.
    pub fn ran(&self) -> tokio::sync::watch::Receiver<usize> {
        self.ran.subscribe()
    }

    /// `services` with the census added for [`Callers::Above`]: version 1,
    /// and version 2 when this engine has it.
    pub fn add_to(&self, services: Services) -> Services {
        let services = services.add(
            Callers::Above,
            v1::census_server::CensusServer::new(self.clone())
                .max_decoding_message_size(usize::MAX),
        );

        match self.newest {
            Version::V1 => services,
            Version::V2 => services.add(
                Callers::Above,
                v2::census_server::CensusServer::new(self.clone())
                    .max_decoding_message_size(usize::MAX),
            ),
        }
    }

    /// The census of this engine's subtree, as a handler of version
    /// `answer_in` answers it, or as the engine's own code asks for it
    /// (`asked` empty, `answer_in` its newest). `within` is the time this
    /// engine has; its children get four fifths of it. A version 1 entry has
    /// no host name. `None` once the manager is gone.
    ///
    /// 1. Its own entry first: answered, reported by itself, with the version
    ///    it answers in and, in version 2, its host name.
    /// 2. The nodes that already asked are `asked` plus this one.
    /// 3. Its direct children are the nodes below it whose next hop is
    ///    themselves and that are not already asked.
    /// 4. It calls them with [`Manager::each`], safe to repeat, within four
    ///    fifths of `within`, with the list of rule 2.
    /// 5. An engine with both versions calls version 2 on a child and, on
    ///    `UNIMPLEMENTED`, version 1 on the same channel in the same attempt;
    ///    the nodes of a version 1 answer have version 1 and no host name.
    /// 6. The nodes of a child that answered are appended in order. A child
    ///    that did not answer is entered with its outcome, reported by this
    ///    engine, version 0. A node has one entry, the first one, except that
    ///    an answer takes the place of a report that the node did not answer.
    /// 7. Last, every node below this one that is not in the list of rule 2
    ///    and has no entry is entered as unreachable, reported by this node.
    ///    A node that arrives through a node of that list is left out. With
    ///    parents P1 and P2 that stream to each other and a child C of P2,
    ///    P1 gets C through P2: in a census that P2 started, the entry of C
    ///    is P2's to make.
    pub async fn subtree(
        &self,
        manager: &Manager,
        asked: &[String],
        within: Duration,
        answer_in: Version,
    ) -> Option<Vec<v2::Node>> {
        let local = manager.local()?;
        let me = local.machine_guid.to_ascii_lowercase();

        let hostname = match answer_in {
            Version::V1 => String::new(),
            Version::V2 => local.hostname,
        };
        let mut entries = Entries::default();
        entries.enter(v2::Node {
            machine_guid: me.clone(),
            outcome: v2::Outcome::Answered as i32,
            reported_by: me.clone(),
            version: answer_in.number(),
            hostname,
        });

        let mut asked = asked.to_vec();
        asked.push(me.clone());

        let below = manager.below();
        let mut children = Vec::new();
        for node in &below {
            let direct = node.next_hop.as_deref() == Some(node.machine_guid.as_str());
            if direct && !asked.contains(&node.machine_guid) {
                children.push(node.machine_guid.clone());
            }
        }

        let newest = self.newest;
        let outcomes = manager
            .each(
                &children,
                within * 4 / 5,
                Repeat::Safe,
                |_child: &str, channel: LinkChannel| ask(channel, asked.clone(), newest),
            )
            .await;

        for (child, outcome) in children.iter().zip(outcomes) {
            match outcome {
                Ok(nodes) => {
                    for node in nodes {
                        entries.enter(node);
                    }
                }
                Err(err) => entries.enter(not_answered(child, outcome_of(&err), &me)),
            }
        }

        for node in &below {
            if asked.contains(&node.machine_guid) || entries.has(&node.machine_guid) {
                continue;
            }
            // It arrives through a node that already asked, which has it
            // in its own table.
            if let Some(next_hop) = &node.next_hop
                && asked.contains(next_hop)
            {
                continue;
            }

            entries.enter(not_answered(
                &node.machine_guid,
                v2::Outcome::Unreachable,
                &me,
            ));
        }
        Some(entries.list)
    }

    /// Counts the handler, and reads the manager of its link and the time
    /// it has from its request.
    fn start<T>(&self, request: &tonic::Request<T>) -> Result<(Manager, Duration), tonic::Status> {
        self.ran.send_modify(|n| *n += 1);

        let Some(manager) = request.extensions().get::<Manager>().cloned() else {
            return Err(tonic::Status::failed_precondition(
                "the link of this call has no manager",
            ));
        };
        let within = match request.extensions().get::<Deadline>() {
            Some(deadline) => deadline
                .0
                .saturating_duration_since(tokio::time::Instant::now()),
            None => NO_DEADLINE,
        };
        Ok((manager, within))
    }

    /// A handler's entries, after the wait set for tests.
    async fn answer(
        &self,
        manager: &Manager,
        asked: &[String],
        within: Duration,
        answer_in: Version,
    ) -> Result<Vec<v2::Node>, tonic::Status> {
        let Some(nodes) = self.subtree(manager, asked, within, answer_in).await else {
            return Err(tonic::Status::failed_precondition(
                "the manager of this call's link is gone",
            ));
        };

        let wait = *self.wait.lock().unwrap_or_else(|e| e.into_inner());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        Ok(nodes)
    }
}

#[tonic::async_trait]
impl v1::census_server::Census for CensusService {
    async fn count(
        &self,
        request: tonic::Request<v1::CountRequest>,
    ) -> Result<tonic::Response<v1::CountReply>, tonic::Status> {
        let (manager, within) = self.start(&request)?;
        let v1::CountRequest { asked } = request.into_inner();
        let entries = self.answer(&manager, &asked, within, Version::V1).await?;

        let mut nodes = Vec::with_capacity(entries.len());
        for entry in entries {
            nodes.push(v1::Node {
                machine_guid: entry.machine_guid,
                outcome: entry.outcome,
                reported_by: entry.reported_by,
                version: entry.version,
            });
        }
        Ok(tonic::Response::new(v1::CountReply { nodes }))
    }
}

#[tonic::async_trait]
impl v2::census_server::Census for CensusService {
    async fn count(
        &self,
        request: tonic::Request<v2::CountRequest>,
    ) -> Result<tonic::Response<v2::CountReply>, tonic::Status> {
        let (manager, within) = self.start(&request)?;
        let v2::CountRequest { asked } = request.into_inner();
        let nodes = self.answer(&manager, &asked, within, Version::V2).await?;

        Ok(tonic::Response::new(v2::CountReply { nodes }))
    }
}

/// The entries of one census, one per node.
#[derive(Default)]
struct Entries {
    list: Vec<v2::Node>,
    // The place of each node's entry in the list.
    places: HashMap<String, usize>,
}

impl Entries {
    fn has(&self, machine_guid: &str) -> bool {
        self.places.contains_key(machine_guid)
    }

    /// Enters `node` after the others. A node that has an entry keeps it,
    /// except that an answer takes the place of a report that the node did
    /// not answer: while a node moves between parents, the tables of two
    /// engines can list it, and only one of them reaches it.
    fn enter(&mut self, node: v2::Node) {
        let Some(&place) = self.places.get(&node.machine_guid) else {
            self.places
                .insert(node.machine_guid.clone(), self.list.len());
            self.list.push(node);
            return;
        };

        let answered = v2::Outcome::Answered as i32;
        if node.outcome == answered && self.list[place].outcome != answered {
            self.list[place] = node;
        }
    }
}

/// One attempt at a child's census: version 2 when this engine has it, and
/// version 1 on the same channel when the child does not have version 2.
async fn ask(
    channel: LinkChannel,
    asked: Vec<String>,
    newest: Version,
) -> Result<Vec<v2::Node>, tonic::Status> {
    if newest == Version::V2 {
        let request = v2::CountRequest {
            asked: asked.clone(),
        };
        let mut client = v2::census_client::CensusClient::new(channel.clone())
            .max_decoding_message_size(usize::MAX);
        match client.count(request).await {
            Ok(reply) => return Ok(reply.into_inner().nodes),
            Err(status) if !is_unimplemented(&status) => return Err(status),
            Err(_) => {}
        }
    }

    let mut client =
        v1::census_client::CensusClient::new(channel).max_decoding_message_size(usize::MAX);
    let reply = client.count(v1::CountRequest { asked }).await?;

    let mut nodes = Vec::new();
    for node in reply.into_inner().nodes {
        // A version 1 answer says nothing newer, whoever made its entries.
        let version = match node.version {
            0 => 0,
            _ => Version::V1.number(),
        };
        nodes.push(v2::Node {
            machine_guid: node.machine_guid,
            outcome: node.outcome,
            reported_by: node.reported_by,
            version,
            hostname: String::new(),
        });
    }
    Ok(nodes)
}

fn is_unimplemented(status: &tonic::Status) -> bool {
    matches!(CallError::from(status.clone()), CallError::Unimplemented)
}

/// The entry of a node that did not answer, as `reporter` saw it.
fn not_answered(machine_guid: &str, outcome: v2::Outcome, reporter: &str) -> v2::Node {
    v2::Node {
        machine_guid: machine_guid.to_owned(),
        outcome: outcome as i32,
        reported_by: reporter.to_owned(),
        version: 0,
        hostname: String::new(),
    }
}

fn outcome_of(err: &CallError) -> v2::Outcome {
    match err {
        CallError::Unreachable => v2::Outcome::Unreachable,
        CallError::LinkLost => v2::Outcome::LinkLost,
        CallError::Refused(_) => v2::Outcome::Refused,
        CallError::DeadlineExceeded => v2::Outcome::Deadline,
        CallError::Cancelled => v2::Outcome::Cancelled,
        CallError::Unimplemented => v2::Outcome::Unimplemented,
        CallError::Service(_) => v2::Outcome::ServiceError,
    }
}
