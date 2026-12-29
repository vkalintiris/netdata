//! Messages about the Agent and its nodes: `connection.cc`, `node_connection.cc`, `node_creation.cc`,
//! `node_info.cc`, `node_manifest.cc` and `capability.cc`.

use std::collections::BTreeMap;

use prost::Message;

use crate::Timeval;
use crate::pb::{aclk_lib, agent, nodeinstance};

/// `struct capability`. C ends a list of them with a NULL name; here the slice ends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capability<'a> {
    pub name: &'a str,
    pub version: u32,
    pub enabled: bool,
}

fn capabilities(list: &[Capability]) -> Vec<aclk_lib::v1::Capability> {
    list.iter()
        .map(|c| aclk_lib::v1::Capability {
            name: c.name.into(),
            version: c.version,
            enabled: c.enabled,
        })
        .collect()
}

/// `UpdateAgentConnection`, also the MQTT last will (`generate_update_agent_connection`).
#[derive(Clone, Copy, Debug, Default)]
pub struct AgentConnectionUpdate<'a> {
    pub claim_id: &'a [u8],
    pub reachable: bool,
    pub session_id: i64,
    /// The message is the last will, which the broker publishes if the link is lost.
    pub lwt: bool,
    /// The time of writing.
    pub updated_at: Timeval,
    pub capabilities: &'a [Capability<'a>],
}

impl AgentConnectionUpdate<'_> {
    pub fn encode(&self) -> Vec<u8> {
        use agent::v1::ConnectionUpdateSource as Source;
        let source = if self.lwt { Source::Lwt } else { Source::Agent };
        agent::v1::UpdateAgentConnection {
            claim_id: self.claim_id.into(),
            reachable: self.reachable,
            session_id: self.session_id,
            update_source: source.into(),
            updated_at: Some(self.updated_at.timestamp()),
            capabilities: capabilities(self.capabilities),
            ..Default::default()
        }
        .encode_to_vec()
    }
}

/// `UpdateNodeInstanceConnection` (`generate_node_instance_connection`).
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeInstanceConnection<'a> {
    pub claim_id: &'a [u8],
    pub node_id: &'a [u8],
    pub live: bool,
    pub queryable: bool,
    pub session_id: i64,
    pub hops: i32,
    /// The time of writing.
    pub updated_at: Timeval,
    pub capabilities: &'a [Capability<'a>],
}

impl NodeInstanceConnection<'_> {
    pub fn encode(&self) -> Vec<u8> {
        nodeinstance::v1::UpdateNodeInstanceConnection {
            claim_id: self.claim_id.into(),
            node_id: self.node_id.into(),
            liveness: self.live,
            queryable: self.queryable,
            session_id: self.session_id,
            updated_at: Some(self.updated_at.timestamp()),
            hops: self.hops,
            capabilities: capabilities(self.capabilities),
            ..Default::default()
        }
        .encode_to_vec()
    }
}

/// `CreateNodeInstance` (`generate_node_instance_creation`).
#[derive(Clone, Copy, Debug, Default)]
pub struct CreateNodeInstance<'a> {
    pub claim_id: &'a [u8],
    pub machine_guid: &'a [u8],
    pub hostname: &'a [u8],
    pub hops: i32,
}

impl CreateNodeInstance<'_> {
    pub fn encode(&self) -> Vec<u8> {
        nodeinstance::create::v1::CreateNodeInstance {
            claim_id: self.claim_id.into(),
            machine_guid: self.machine_guid.into(),
            hostname: self.hostname.into(),
            hops: self.hops,
            ..Default::default()
        }
        .encode_to_vec()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MachineLearningInfo {
    pub ml_capable: bool,
    pub ml_enabled: bool,
}

impl MachineLearningInfo {
    fn message(self) -> nodeinstance::info::v1::MachineLearningInfo {
        nodeinstance::info::v1::MachineLearningInfo {
            ml_capable: self.ml_capable,
            ml_enabled: self.ml_enabled,
        }
    }
}

/// `struct aclk_node_info`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeInfo<'a> {
    pub name: &'a [u8],
    pub os: &'a [u8],
    pub os_name: &'a [u8],
    pub os_version: &'a [u8],
    pub kernel_name: &'a [u8],
    pub kernel_version: &'a [u8],
    pub architecture: &'a [u8],
    pub cpus: u32,
    pub cpu_frequency: &'a [u8],
    pub memory: &'a [u8],
    pub disk_space: &'a [u8],
    pub version: &'a [u8],
    pub release_channel: &'a [u8],
    pub timezone: &'a [u8],
    pub virtualization_type: &'a [u8],
    pub container_type: &'a [u8],
    pub custom_info: &'a [u8],
    pub machine_guid: &'a [u8],
    /// Name and value. Of two with one name the first counts. They go out sorted by name; C++ writes a map in
    /// no particular order.
    pub host_labels: &'a [(&'a [u8], &'a [u8])],
    pub ml_info: MachineLearningInfo,
}

impl NodeInfo<'_> {
    fn message(&self) -> nodeinstance::info::v1::NodeInfo {
        let mut labels = BTreeMap::new();
        for &(name, value) in self.host_labels {
            labels.entry(name).or_insert(value);
        }
        nodeinstance::info::v1::NodeInfo {
            name: self.name.into(),
            os: self.os.into(),
            os_name: self.os_name.into(),
            os_version: self.os_version.into(),
            kernel_name: self.kernel_name.into(),
            kernel_version: self.kernel_version.into(),
            architecture: self.architecture.into(),
            cpus: self.cpus,
            cpu_frequency: self.cpu_frequency.into(),
            memory: self.memory.into(),
            disk_space: self.disk_space.into(),
            version: self.version.into(),
            release_channel: self.release_channel.into(),
            timezone: self.timezone.into(),
            virtualization_type: self.virtualization_type.into(),
            container_type: self.container_type.into(),
            custom_info: self.custom_info.into(),
            machine_guid: self.machine_guid.into(),
            host_labels: labels
                .into_iter()
                .map(|(name, value)| nodeinstance::info::v1::HostLabel {
                    key: Some(name.into()),
                    value: Some(value.into()),
                })
                .collect(),
            ml_info: Some(self.ml_info.message()),
        }
    }
}

/// `UpdateNodeInfo` (`generate_update_node_info_message`). The session id of the message is never set.
#[derive(Clone, Copy, Debug, Default)]
pub struct UpdateNodeInfo<'a> {
    pub node_id: &'a [u8],
    pub claim_id: &'a [u8],
    pub data: NodeInfo<'a>,
    pub updated_at: Timeval,
    pub machine_guid: &'a [u8],
    pub child: bool,
    pub ml_info: MachineLearningInfo,
    /// Of the node. With none, the message has no `node_info`.
    pub node_capabilities: &'a [Capability<'a>],
    /// Of the node as this Agent serves it. With none, the message has no `node_instance_info`.
    pub node_instance_capabilities: &'a [Capability<'a>],
}

impl UpdateNodeInfo<'_> {
    pub fn encode(&self) -> Vec<u8> {
        use nodeinstance::info::v1::{NodeInfo2, NodeInstanceInfo};
        let node = self.node_capabilities;
        let instance = self.node_instance_capabilities;
        nodeinstance::info::v1::UpdateNodeInfo {
            node_id: self.node_id.into(),
            claim_id: self.claim_id.into(),
            data: Some(self.data.message()),
            updated_at: Some(self.updated_at.timestamp()),
            machine_guid: self.machine_guid.into(),
            child: self.child,
            ml_info: Some(self.ml_info.message()),
            node_info: (!node.is_empty()).then(|| NodeInfo2 {
                capabilities: capabilities(node),
            }),
            node_instance_info: (!instance.is_empty()).then(|| NodeInstanceInfo {
                capabilities: capabilities(instance),
            }),
            ..Default::default()
        }
        .encode_to_vec()
    }
}

/// `struct collector_info`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Collector<'a> {
    pub plugin: &'a [u8],
    pub module: &'a [u8],
}

/// `UpdateNodeCollectors` (`generate_update_node_collectors_message`).
#[derive(Clone, Copy, Debug, Default)]
pub struct UpdateNodeCollectors<'a> {
    pub claim_id: &'a [u8],
    pub node_id: &'a [u8],
    pub collectors: &'a [Collector<'a>],
}

impl UpdateNodeCollectors<'_> {
    pub fn encode(&self) -> Vec<u8> {
        nodeinstance::info::v1::UpdateNodeCollectors {
            claim_id: self.claim_id.into(),
            node_id: self.node_id.into(),
            collectors: self
                .collectors
                .iter()
                .map(|c| nodeinstance::info::v1::CollectorInfo {
                    plugin: c.plugin.into(),
                    module: c.module.into(),
                })
                .collect(),
        }
        .encode_to_vec()
    }
}

/// `NRPC_PRIORITY_DEFAULT`.
const PRIORITY_DEFAULT: u32 = 100;

/// The bits of `HTTP_ACCESS`: bit `n` is the value `n + 1` of the proto's `HttpAccess`.
const ACCESS_BITS: u32 = 11;

/// A function of a node: `struct nrpc_manifest_entry` and its name.
#[derive(Clone, Copy, Debug, Default)]
pub struct Function<'a> {
    pub name: &'a [u8],
    pub help: &'a [u8],
    /// One text, split at spaces and tabs.
    pub tags: &'a [u8],
    /// 0 or less is sent as the default, 100.
    pub priority: i32,
    pub version: u32,
    /// `HTTP_ACCESS` flags. Bits that C does not define are dropped.
    pub access: u32,
}

impl Function<'_> {
    fn message(&self) -> nodeinstance::manifest::v1::Function {
        nodeinstance::manifest::v1::Function {
            name: self.name.into(),
            help: self.help.into(),
            tags: self
                .tags
                .split(|&b| b == b' ' || b == b'\t')
                .filter(|tag| !tag.is_empty())
                .map(Vec::from)
                .collect(),
            priority: u32::try_from(self.priority)
                .ok()
                .filter(|&p| p > 0)
                .unwrap_or(PRIORITY_DEFAULT),
            version: self.version,
            access: (0..ACCESS_BITS)
                .filter(|bit| self.access & (1 << bit) != 0)
                .map(|bit| bit as i32 + 1)
                .collect(),
        }
    }
}

/// `UpdateNodeInstanceManifest` (`generate_update_node_instance_manifest_message`). The list of functions is in
/// the message even when it is empty, which tells Cloud that the node has none.
#[derive(Clone, Copy, Debug, Default)]
pub struct UpdateNodeInstanceManifest<'a> {
    pub node_id: &'a [u8],
    pub claim_id: &'a [u8],
    pub updated_at: Timeval,
    pub functions: &'a [Function<'a>],
}

impl UpdateNodeInstanceManifest<'_> {
    pub fn encode(&self) -> Vec<u8> {
        use nodeinstance::manifest::v1::{Functions, update_node_instance_manifest::Payload};
        nodeinstance::manifest::v1::UpdateNodeInstanceManifest {
            node_id: self.node_id.into(),
            claim_id: self.claim_id.into(),
            updated_at: Some(self.updated_at.timestamp()),
            payload: Some(Payload::Functions(Functions {
                items: self.functions.iter().map(Function::message).collect(),
            })),
        }
        .encode_to_vec()
    }
}
