// SPDX-License-Identifier: GPL-3.0-or-later
//! `config` of v1 and v3: dynamic configuration, which is the function `config`. C: `api_v1_config.c`.

use nd_dyncfg::api_command;

use super::function::{FunctionCalls, check_payload, reply};
use crate::{ApiError, Call, Caller, Operation, Reply};

/// Seconds a configuration call may take, and the least a client can ask for.
const TIMEOUT: i32 = 120;
const MIN_TIMEOUT: i32 = 10;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigRequest {
    /// Empty or `tree` lists the configurations.
    pub action: String,
    pub path: String,
    pub id: String,
    pub name: String,
    pub timeout_s: i32,
    pub payload: Vec<u8>,
}

pub struct ConfigEndpoint(pub FunctionCalls);

impl Operation for ConfigEndpoint {
    type Request = ConfigRequest;

    fn parse(&self, call: &Call<'_>) -> Result<ConfigRequest, ApiError> {
        let p = &call.params;
        let text = |name| p.string(name).unwrap_or_default();
        Ok(ConfigRequest {
            action: text("action"),
            path: text("path"),
            id: text("id"),
            name: text("name"),
            timeout_s: p.int("timeout").map_or(TIMEOUT, |t| {
                i32::try_from(t).unwrap_or(TIMEOUT).max(MIN_TIMEOUT)
            }),
            payload: call.request.body.clone(),
        })
    }

    fn run(&self, caller: &Caller<'_>, r: &ConfigRequest) -> Result<Reply, ApiError> {
        // C checks the payload before the command
        check_payload(&r.payload)?;
        match api_command(&r.action, &r.path, &r.id, &r.name) {
            Ok(command) => self.0.run(caller, &command, r.timeout_s, &r.payload),
            Err(refusal) => Ok(reply(refusal, caller.now).cacheable(false)),
        }
    }
}
