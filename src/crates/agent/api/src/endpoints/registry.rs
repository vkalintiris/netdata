// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/registry`, served by `nd-registry`. It checks the access lists by itself: `hello` needs the dashboard, the
//! rest the registry.

use std::sync::Arc;

use nd_http::{Acl, ContentType};
use nd_registry::{Hello, Node, Registry, Request};

use crate::bearer::BearerTokens;
use crate::host::{Host, Hosts};
use crate::{ApiError, Call, Handler, Reply, params};

/// What `hello` tells the dashboard besides the nodes.
pub trait RegistryFacts: Send + Sync + 'static {
    /// The claim id of a node, for the menu of the dashboard.
    fn claim_id(&self, host: &Host) -> Option<String>;
    /// `online`, `indirect`, `available`, `banned` or `offline`.
    fn cloud_status(&self) -> &'static str;
    fn cloud_url(&self) -> String;
    /// Telemetry is enabled.
    fn anonymous_statistics(&self) -> bool;
    /// Somebody opened the dashboard.
    fn count_dashboard_hit(&self) {}
    /// What the registry calls a node; `[registry] registry hostname` renames the agent.
    fn registry_hostname(&self, host: &Host) -> String {
        host.hostname.clone()
    }
}

pub struct RegistryEndpoint {
    pub registry: Arc<Registry>,
    pub hosts: Arc<dyn Hosts>,
    pub tokens: Arc<BearerTokens>,
    pub facts: Arc<dyn RegistryFacts>,
}

impl RegistryEndpoint {
    fn node(&self, host: &Host) -> Node {
        Node {
            machine_guid: host.machine_guid.to_string(),
            node_id: host.node_id.map(|id| *id.as_bytes()),
            hostname: self.facts.registry_hostname(host),
        }
    }

    fn hello(&self, host: &Host) -> Hello {
        let agent = self.hosts.localhost();
        Hello {
            agent_machine_guid: agent.machine_guid.to_string(),
            agent_node_id: agent.node_id.map(|id| *id.as_bytes()),
            claim_id: self.facts.claim_id(host),
            bearer_protection: self.tokens.is_protected(),
            cloud_status: self.facts.cloud_status(),
            cloud_base_url: self.facts.cloud_url(),
            anonymous_statistics: self.facts.anonymous_statistics(),
            nodes: self.hosts.all().iter().map(|h| self.node(h)).collect(),
        }
    }
}

impl Handler for RegistryEndpoint {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let (req, host) = (call.request, &call.caller.host);
        let request = Request {
            query: &req.query,
            cookie: &req.registry_cookie,
            bearer: req
                .verified_bearer
                .as_deref()
                .and_then(params::uuid)
                .map(uuid::Uuid::into_bytes),
            do_not_track: req.do_not_track,
            can_access_dashboard: req.acl.contains(Acl::DASHBOARD),
            can_access_registry: req.acl.contains(Acl::REGISTRY),
            now: call.caller.now,
        };
        let answer = self
            .registry
            .handle(&request, &self.node(host), || self.hello(host));
        if answer.dashboard_hit {
            self.facts.count_dashboard_hit();
        }
        let content_type = match answer.content_type {
            nd_registry::ContentType::Json => ContentType::Json,
            nd_registry::ContentType::Text => ContentType::TextPlain,
        };
        let mut reply = Reply::new(content_type, answer.body)
            .code(answer.status)
            .header_lines(&answer.headers);
        reply.has_cookies = answer.has_cookies;
        reply.tracking_required = answer.tracking_required;
        Ok(reply)
    }
}
