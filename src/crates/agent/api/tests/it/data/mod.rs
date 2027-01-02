// SPDX-License-Identifier: GPL-3.0-or-later
//! Data, badges and weights of the charts and samples of a recording. `recorded.rs` compares with the C daemon.

mod answers;
mod recorded;
mod stopping;

use std::sync::Arc;

use nd_api::data::DataRequest;
use nd_api::endpoints::{Badge, BadgeRequest, Data, MetricWeights, WeightsRequest, WeightsShape};
use nd_api::selection::QueryData;
use nd_api::{ApiError, Caller, Control, Operation, Params, Transactions};
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, Response, Transport};
use nd_query::Smoothing;
use serde_json::Value;
use uuid::Uuid;

use crate::support::{Nodes, Quiet, node};

/// The nodes of a recording, ready to be queried.
pub struct World {
    pub data: Arc<QueryData>,
    nodes: Arc<Nodes>,
}

impl World {
    /// `spec` is that of [`nd_model_test::World::recorded`].
    pub fn new(spec: &Value) -> Self {
        let model = nd_model_test::World::recorded(spec);
        let list = spec["hosts"].as_array().map_or(&[][..], Vec::as_slice);
        let own = list.iter().find(|h| h["local"] == true);
        let own = own.unwrap_or(&spec["agent"]);
        let others = list.iter().filter(|h| h["local"] != true);
        let nodes = std::iter::once(own)
            .chain(others)
            .enumerate()
            .map(|(at, host)| {
                let guid = host["guid"].as_str().unwrap().parse().unwrap();
                node(guid, host["hostname"].as_str().unwrap(), at == 0)
            });
        let nodes = Arc::new(Nodes(nodes.collect()));
        let data = Arc::new(QueryData {
            hosts: model.hosts,
            contexts: model.contexts,
            agents: nodes.clone(),
            health: Arc::new(Quiet { started: 0 }),
            smoothing: Smoothing::default(),
            max_cells: 20_000_000,
            threads: 2,
            nodes_version: Box::new(|| 1),
            transactions: Transactions::new(),
        });
        Self { data, nodes }
    }

    /// The node and the rest of a URL, which may start with `/host/NAME`.
    pub fn caller<'a>(&self, url: &'a str, now: i64, auth: &'a Auth) -> (Caller<'a>, &'a str) {
        use nd_api::Hosts as _;

        let (host, url) = match url.strip_prefix("/host/") {
            Some(rest) => {
                let (name, url) = rest.split_at(rest.find('/').unwrap());
                (self.nodes.by_hostname(name).unwrap(), url)
            }
            None => (self.nodes.localhost(), url),
        };
        let version = match url.get(..8) {
            Some("/api/v1/") => ApiVersion::V1,
            Some("/api/v2/") => ApiVersion::V2,
            _ => ApiVersion::V3,
        };
        let caller = Caller {
            version,
            host,
            auth,
            acl: Acl::NONE,
            transport: Transport::Tcp,
            client_ip: "",
            forwarded_for: "",
            transaction: Uuid::nil(),
            now,
            control: Control::default(),
            room: Default::default(),
            can_wait: false,
            counter: None,
        };
        (caller, url)
    }
}

pub struct Answer {
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

fn refused(error: ApiError) -> Answer {
    let mut response = Response::default();
    error.write(&mut response);
    Answer {
        status: response.code,
        content_type: response.content_type.header_value().to_string(),
        body: String::from_utf8_lossy(&response.body).into_owned(),
    }
}

/// What a request answers, without the router.
pub fn operate<O: Operation>(
    operation: &O,
    caller: &Caller<'_>,
    request: Result<O::Request, ApiError>,
) -> Answer {
    match request.and_then(|request| operation.run(caller, &request)) {
        Ok(reply) => {
            let mut response = Response::default();
            reply.write(&mut response);
            Answer {
                status: response.code,
                content_type: response.content_type.header_value().to_string(),
                body: String::from_utf8_lossy(&response.body).into_owned(),
            }
        }
        Err(error) => refused(error),
    }
}

pub fn ask(world: &World, url: &str, now: i64, control: Control<'_>) -> Answer {
    let auth = Auth::default();
    let (mut caller, rest) = world.caller(url, now, &auth);
    caller.control = control;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    // the router decodes the query before it is parsed
    let query = query.replace("%20", " ");
    let params = Params::new(&query);
    let tiers = world.data.tier_count();
    let weights = |shape| {
        let operation = MetricWeights {
            data: world.data.clone(),
            shape,
            transactions: Transactions::new(),
        };
        let request = WeightsRequest::parse(shape, &params, tiers, now);
        operate(&operation, &caller, Ok(request))
    };
    if path.ends_with("/data") {
        let request = DataRequest::parse(caller.version, &params, tiers);
        operate(&Data(world.data.clone()), &caller, request)
    } else if path.ends_with("/badge.svg") {
        let request = BadgeRequest::parse(&params);
        operate(&Badge(world.data.clone()), &caller, request)
    } else if path.ends_with("/metric_correlations") {
        weights(WeightsShape::Correlations)
    } else if path.ends_with("/v1/weights") {
        weights(WeightsShape::Contexts)
    } else {
        weights(WeightsShape::Multinode)
    }
}
