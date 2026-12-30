// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v2/claim` and `/api/v3/claim`: claiming the agent from its dashboard. `nd-cloud` checks the key and claims;
//! this endpoint reads the parameters and makes the answer. C: `api_v2_claim.c`.

use std::sync::Arc;

use nd_cloud::{ClaimApiReply, ClaimApiRequest, Cloud};
use nd_http::route::ApiVersion;
use tokio::runtime::Handle;

use super::{agent_member, pretty};
use crate::host::Hosts;
use crate::{ApiError, Call, Caller, Operation, Reply};

/// The parameters. Without a key it only asks for the state.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClaimRequest {
    pub key: Option<String>,
    pub token: Option<String>,
    pub rooms: Option<String>,
    pub url: Option<String>,
}

pub struct ClaimEndpoint {
    /// The answer says who the agent is. A claim changes its node id, so it is asked for at each call.
    pub agents: Arc<dyn Hosts>,
    pub cloud: Cloud,
    /// A runtime with worker threads: a claim asks Cloud and then waits for the connection.
    pub runtime: Handle,
    /// The agent runs in a container, which the command shown to the user must enter.
    pub docker: bool,
}

impl Operation for ClaimEndpoint {
    type Request = ClaimRequest;

    fn parse(&self, call: &Call<'_>) -> Result<ClaimRequest, ApiError> {
        let p = &call.params;
        Ok(ClaimRequest {
            key: p.string("key"),
            token: p.string("token"),
            rooms: p.string("rooms"),
            url: p.string("url"),
        })
    }

    fn run(&self, caller: &Caller<'_>, request: &ClaimRequest) -> Result<Reply, ApiError> {
        // before the claim: the answer names the agent as it was asked
        let agent = self.agents.localhost();
        let version = if caller.version == ApiVersion::V3 {
            3
        } else {
            2
        };
        let claim = ClaimApiRequest {
            key: request.key.as_deref(),
            token: request.token.as_deref(),
            rooms: request.rooms.as_deref(),
            url: request.url.as_deref(),
        };
        match self.runtime.block_on(self.cloud.claim_api(version, claim)) {
            ClaimApiReply::Refused(why) => Err(ApiError::bad_request(why)),
            ClaimApiReply::Json {
                http_code,
                success,
                message,
            } => {
                let mut json = pretty();
                self.cloud
                    .write_claim_api(&mut json, success, &message, self.docker, caller.now);
                agent_member(&mut json, &agent, caller.now);
                Ok(Reply::json(json.finalize()).code(http_code))
            }
        }
    }
}
