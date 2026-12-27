// SPDX-License-Identifier: GPL-3.0-or-later
//! Netdata Cloud and the definitions of alerts: it asks for those that it does not know, and hears of those that a person makes.

use std::ffi::c_void;

use netdata_health_engine::cloud::{Definition, Kind, Provided, Request, read_id};
use prost::Message;
use uuid::Uuid;

use crate::interface::{self as c, Bytes};
use crate::node::copy_text;
use crate::sql::{Row, Statement, Value};

#[cfg(feature = "agent-tests")]
mod agent_tests;

const READ: Statement = Statement::new(
    "SELECT alarm, template, on_key, class, type, component, os, hosts, plugin, module, charts, lookup, every, units, green, \
     red, calc, warn, crit, to_key, exec, delay, repeat, info, options, host_labels, p_update_every, chart_labels, summary, \
     p_db_lookup_after <> '', p_db_lookup_after, p_db_lookup_before, p_db_lookup_dimensions, p_db_lookup_method, \
     p_db_lookup_options FROM alert_hash WHERE hash_id = @hash_id",
);

const IS_SENT: Statement =
    Statement::new("SELECT 1 FROM alert_hash_cloud WHERE hash_id = @hash_id");

const MARK_SENT: Statement =
    Statement::new("INSERT OR IGNORE INTO alert_hash_cloud (hash_id) VALUES (@hash_id)");

/// The Agent itself, as Cloud knows it.
struct Agent {
    id: Vec<u8>,
    name: Vec<u8>,
}

impl Agent {
    /// `None` if Cloud does not know it.
    fn find() -> Option<Self> {
        let mut agent = None;
        // SAFETY: the visitor gets what it expects.
        unsafe { c::nd_health_cloud_agent(take_agent, (&raw mut agent).cast()) };
        agent
    }
}

unsafe extern "C" fn take_agent(context: *mut c_void, node: *const c::CloudNode) {
    // SAFETY: the context is the option of the caller above, and the texts are valid for the call.
    unsafe {
        let node = &*node;
        *context.cast::<Option<Agent>>() = Some(Agent {
            id: node.id.get().into(),
            name: node.name.get().into(),
        });
    }
}

/// Does what a message of Cloud asks for. `false` if it cannot be read.
pub(crate) fn take(message: &[u8]) -> bool {
    let request = Request::read(Kind::SendAlarmConfiguration, message);
    let Some(Request::Definition { hash }) = request else {
        return false;
    };
    if let Some(agent) = Agent::find() {
        send(&agent, &hash);
    }
    true
}

/// Asks for a definition in the place of Cloud, unless Cloud has it.
pub(crate) fn tell_of(hash: &[u8; 16]) {
    let mut is_sent = false;
    IS_SENT.run(&[Value::uuid(hash)], |_| is_sent = true);
    if is_sent || Agent::find().is_none() {
        return;
    }
    let message = Request::for_definition(Uuid::from_bytes(*hash).to_string());
    // SAFETY: the message is valid for the call.
    unsafe { c::nd_health_ask_later(Bytes::of(&message)) };
}

/// `hash` is as Cloud wrote it, and so it goes back.
fn send(agent: &Agent, hash: &str) {
    let Some(id) = read_id(hash) else {
        return;
    };
    let config = read(&id);
    if config.is_none() {
        log_missing(agent, hash);
        return;
    }
    let config_hash = hash.into();
    let message = Provided {
        config_hash,
        config,
    };
    // SAFETY: the message is valid for the call.
    unsafe { c::nd_health_send_to_cloud(Bytes::of(&message.encode_to_vec())) };
    MARK_SENT.run_only(&[Value::uuid(&id)]);
}

fn log_missing(agent: &Agent, hash: &str) {
    let text = [
        b"ACLK STA [",
        &agent.id[..],
        b" (",
        &agent.name,
        b")]: Alert config for ",
        hash.as_bytes(),
        b" not found.",
    ]
    .concat();
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_health_log(c::Journal::Access, c::Severity::Warning, Bytes::of(&text)) };
}

fn read(hash: &[u8; 16]) -> Option<Definition> {
    let mut definition = None;
    READ.run(&[Value::uuid(hash)], |row| {
        definition = Some(definition_of(row));
    });
    definition
}

fn definition_of(row: &Row<'_>) -> Definition {
    let text = |column| row.text(column).to_vec();
    // as SQLite does it for C
    let number = |column| row.number(column) as i32;
    let mut definition = Definition {
        alarm: text(0),
        template: text(1),
        on_chart: text(2),
        classification: text(3),
        r#type: text(4),
        component: text(5),
        os: text(6),
        hosts: text(7),
        plugin: text(8),
        module: text(9),
        charts: text(10),
        lookup: text(11),
        every: text(12),
        units: text(13),
        green: text(14),
        red: text(15),
        calculation_expr: text(16),
        warning_expr: text(17),
        critical_expr: text(18),
        recipient: text(19),
        exec: text(20),
        delay: text(21),
        repeat: text(22),
        info: text(23),
        options: text(24),
        host_labels: text(25),
        p_update_every: number(26),
        chart_labels: text(27),
        summary: text(28),
        ..Definition::default()
    };
    let has_lookup = number(29) != 0;
    if has_lookup {
        definition.p_db_lookup_after = number(30);
        definition.p_db_lookup_before = number(31);
        definition.p_db_lookup_dimensions = text(32);
        definition.p_db_lookup_method = text(33);
        definition.p_db_lookup_options = names_of_options(number(34));
    }
    definition
}

fn names_of_options(options: i32) -> Vec<u8> {
    let mut names = Vec::new();
    // SAFETY: the visitor gets what it expects.
    unsafe { c::nd_health_lookup_options(options, copy_text, (&raw mut names).cast()) };
    names
}
