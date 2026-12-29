// SPDX-License-Identifier: GPL-3.0-or-later
//! `function` of v1 and v3, which runs a function, and `functions` of v1, which lists those of a node.
//! C: `api_v1_function.c`.

use std::sync::Arc;

use nd_functions::{
    Access, Caller as Waiter, Functions, HostFunctions, Request, gone_when, validate_payload,
};
use nd_http::{AuthMethod, ContentType};
use tokio::runtime::Handle;
use uuid::Uuid;

use super::pretty;
use crate::call::Control;
use crate::transactions::Transactions;
use crate::{ApiError, Call, Caller, Operation, Reply};

/// Where the functions of each node are.
pub trait NodeFunctions: Send + Sync + 'static {
    /// `None` for a node that has none.
    fn of(&self, machine_guid: &Uuid) -> Option<Arc<HostFunctions>>;
}

/// What it takes to run a function for a request.
#[derive(Clone)]
pub struct FunctionCalls {
    pub functions: Arc<Functions>,
    pub nodes: Arc<dyn NodeFunctions>,
    /// A runtime with worker threads: the request blocks its thread until the function answers.
    pub runtime: Handle,
    /// Where the progress of a function is shown.
    pub transactions: Arc<Transactions>,
}

/// Whoever waits for the answer of a call.
struct Waiting<'a> {
    control: Control<'a>,
    transactions: &'a Transactions,
    transaction: Uuid,
}

impl Waiter for Waiting<'_> {
    fn progress(&self, done: u64, all: u64) {
        self.transactions.report(self.transaction, done, all);
    }

    async fn gone(&self) {
        let control = self.control;
        gone_when(move || control.check().is_err()).await;
    }
}

/// Who calls, as the protocols with plugins and children write it. C: `user_auth_to_source_buffer()`.
fn source(caller: &Caller<'_>) -> String {
    let auth = caller.auth;
    let method = match auth.method {
        AuthMethod::None => "none",
        AuthMethod::Cloud => "NC",
        AuthMethod::Bearer => "api-bearer",
        AuthMethod::God => "god",
    };
    let role = if auth.method == AuthMethod::God {
        "god"
    } else {
        auth.role.name()
    };
    let mut source = format!(
        "method={method},role={role},permissions=0x{:x}",
        auth.access
    );
    let account = (!auth.account_id.is_nil()).then(|| auth.account_id.simple().to_string());
    for (name, value) in [
        ("user", auth.user_name.as_str()),
        ("account", account.as_deref().unwrap_or_default()),
        ("ip", caller.client_ip),
        ("forwarded_for", caller.forwarded_for),
    ] {
        if !value.is_empty() {
            source = source + "," + name + "=" + value;
        }
    }
    source
}

/// The answer of a function as an HTTP answer.
pub(super) fn reply(answer: nd_functions::Reply, now: i64) -> Reply {
    use nd_functions::ResultFormat as Format;

    // pages that a plugin made must not run as pages of this server
    let page = matches!(answer.format, Format::Html | Format::Xml | Format::TextXml);
    let cacheable = answer.status < 400 && answer.expires > now;
    let mut reply = Reply::new(ContentType::from_name(answer.format.name()), answer.body)
        .code(answer.status)
        .cacheable(cacheable);
    reply.expires = answer.expires;
    if page { reply.untrusted() } else { reply }
}

/// Refuses a body that a function could not be given.
pub(super) fn check_payload(payload: &[u8]) -> Result<(), ApiError> {
    if payload.is_empty() {
        return Ok(());
    }
    validate_payload(payload).map_err(|reason| ApiError::json(400, reason))
}

impl FunctionCalls {
    /// Runs `command` on the node of the caller and waits for the answer. `timeout_s` of 0 or less means the
    /// timeout of the function.
    pub(super) fn run(
        &self,
        caller: &Caller<'_>,
        command: &str,
        timeout_s: i32,
        payload: &[u8],
    ) -> Result<Reply, ApiError> {
        check_payload(payload)?;
        let Some(node) = self.nodes.of(&caller.host.machine_guid) else {
            return Err(ApiError::json(
                404,
                "This feature is not available on this host at this time.",
            ));
        };
        let source = source(caller);
        let request = Request {
            command: command.as_bytes(),
            source: source.as_bytes(),
            access: Access(caller.auth.access),
            timeout_s,
            allow_restricted: false,
            transaction: (!caller.transaction.is_nil()).then_some(caller.transaction),
            payload: (!payload.is_empty()).then(|| payload.to_vec()),
        };
        let waiting = Waiting {
            control: caller.control,
            transactions: &self.transactions,
            transaction: caller.transaction,
        };
        let answer = self
            .runtime
            .block_on(self.functions.call(&node, request, &waiting));
        // a deadline that passed is not a client that left
        if answer.status == 499 {
            caller.control.check()?;
        }
        Ok(reply(answer, caller.now))
    }
}

/// The number at the start of the value, in decimal, octal or hexadecimal, as C's `strtoul()` with base 0 reads it.
fn timeout_seconds(text: &str) -> i32 {
    let text = text.trim_start();
    let text = text.strip_prefix('+').unwrap_or(text);
    let (digits, radix) = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => (hex, 16),
        None if text.starts_with('0') => (text, 8),
        None => (text, 10),
    };
    let end = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    let digits = digits.get(..end).unwrap_or_default();
    if digits.is_empty() {
        return 0;
    }
    i32::try_from(u64::from_str_radix(digits, radix).unwrap_or(u64::MAX)).unwrap_or(i32::MAX)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FunctionRequest {
    /// The name of the function and its arguments.
    pub function: String,
    /// 0 or less for the timeout of the function.
    pub timeout_s: i32,
    /// Empty when there is none.
    pub payload: Vec<u8>,
}

/// `/api/v1/function` and `/api/v3/function`.
pub struct FunctionEndpoint(pub FunctionCalls);

impl Operation for FunctionEndpoint {
    type Request = FunctionRequest;

    fn parse(&self, call: &Call<'_>) -> Result<FunctionRequest, ApiError> {
        Ok(FunctionRequest {
            function: call.params.string("function").unwrap_or_default(),
            timeout_s: call.params.get("timeout").map_or(0, timeout_seconds),
            payload: call.request.body.clone(),
        })
    }

    fn run(&self, caller: &Caller<'_>, request: &FunctionRequest) -> Result<Reply, ApiError> {
        if request.function.is_empty() {
            return Err(ApiError::json(400, "No function given to execute."));
        }
        self.0.run(
            caller,
            &request.function,
            request.timeout_s,
            &request.payload,
        )
    }
}

/// `/api/v1/functions`.
pub struct FunctionsV1(pub Arc<dyn NodeFunctions>);

impl Operation for FunctionsV1 {
    type Request = ();

    fn parse(&self, _: &Call<'_>) -> Result<(), ApiError> {
        Ok(())
    }

    fn run(&self, caller: &Caller<'_>, _: &()) -> Result<Reply, ApiError> {
        let mut json = pretty();
        if let Some(node) = self.0.of(&caller.host.machine_guid) {
            node.write_json(&mut json);
        }
        Ok(Reply::json(json.finalize()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_is_read_as_c_reads_it() {
        for (text, seconds) in [
            ("120", 120),
            ("120000x", 120_000),
            ("0x10", 16),
            ("010", 8),
            ("x", 0),
            ("-5", 0),
            ("99999999999999999999", i32::MAX),
        ] {
            assert_eq!(timeout_seconds(text), seconds, "{text}");
        }
    }
}
