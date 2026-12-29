// SPDX-License-Identifier: GPL-3.0-or-later
//! `functions` of v2 and v3: the functions of the nodes that a request selects. The selection of the nodes and the
//! rest of the answer are those of [`Describe`]. C: `api_v2_contexts.c` with `CONTEXTS_V2_FUNCTIONS`.

use std::sync::Arc;

use nd_functions::FunctionsAcrossHosts;

use super::describe::{AgentView, Describe, DescribeRequest, What};
use super::function::NodeFunctions;
use crate::{ApiError, Call, Caller, Operation, Reply};

pub struct FunctionsEndpoint {
    describe: Describe,
    nodes: Arc<dyn NodeFunctions>,
}

impl FunctionsEndpoint {
    pub fn new(view: Arc<AgentView>, nodes: Arc<dyn NodeFunctions>) -> Self {
        let what = What::Functions;
        Self {
            describe: Describe { what, view },
            nodes,
        }
    }
}

impl Operation for FunctionsEndpoint {
    type Request = DescribeRequest;

    fn parse(&self, call: &Call<'_>) -> Result<DescribeRequest, ApiError> {
        self.describe.parse(call)
    }

    fn timeout_ms(&self, request: &DescribeRequest) -> u64 {
        request.timeout
    }

    fn run(&self, caller: &Caller<'_>, request: &DescribeRequest) -> Result<Reply, ApiError> {
        self.describe
            .answer(caller, request, &|json, listed, for_model| {
                let mut all = FunctionsAcrossHosts::default();
                for (index, node) in listed.iter().enumerate() {
                    if let Some(functions) = self.nodes.of(&node.machine_guid) {
                        all.add(index as u64, &functions);
                    }
                }
                all.write_json(json, for_model);
            })
    }
}
