// SPDX-License-Identifier: GPL-3.0-or-later
//! The records of what users changed.

use nd_functions::Reply;
use nd_plugin_proto::dyncfg::ConfigType;
use uuid::Uuid;

use crate::call::Pending;
use crate::node::{Action, is_success};

/// What the log says about a command of a user that succeeded.
pub(crate) struct Logged {
    kind: ConfigType,
    pub(crate) id: String,
    pub(crate) action: Action,
    name: Option<String>,
    command: String,
    source: String,
    transaction: Uuid,
}

impl Logged {
    pub fn of(kind: ConfigType, pending: &Pending) -> Self {
        Self {
            kind,
            id: pending.id.clone(),
            action: pending.action,
            name: pending.name.clone(),
            command: pending.command.clone(),
            source: pending.source.clone(),
            transaction: pending.transaction,
        }
    }

    pub fn log(&self, reply: &Reply) {
        if is_success(reply.status) {
            log_user_action(
                self.kind,
                &self.id,
                self.action,
                self.name.as_deref(),
                &self.command,
                &self.source,
                self.transaction,
            );
        }
    }
}

pub(crate) fn log_user_action(
    kind: ConfigType,
    id: &str,
    action: Action,
    name: Option<&str>,
    request: &str,
    source: &str,
    transaction: Uuid,
) {
    let field = |key| field(source, key);
    let kind = match kind {
        ConfigType::Single => "on",
        ConfigType::Template => "on template",
        ConfigType::Job => "on job",
    };
    let name = name.map_or_else(String::new, |n| format!("{n} "));
    let who = who(source);
    tracing::info!(
        // what C logs it at
        priority = "notice",
        module = "DYNCFG",
        msg_id = nd_log::msgid::DYNCFG_USER_ACTION,
        request,
        transaction = %transaction.simple(),
        account = field("account"),
        user = field("user"),
        role = field("role"),
        permissions = field("permissions"),
        src_ip = field("ip"),
        src_forwarded_for = field("forwarded_for"),
        "DYNCFG USER ACTION '{}' {name}{kind} '{id}' {who}",
        action.name()
    );
}

/// One value of `method=...,role=...,permissions=...,user=...,account=...,ip=...,forwarded_for=...`; empty when it is not
/// there.
fn field<'a>(source: &'a str, key: &str) -> &'a str {
    source
        .split(',')
        .filter_map(|part| part.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
        .unwrap_or("")
}

fn who(source: &str) -> String {
    // for a user of the Cloud only `forwarded_for` is known
    let address = match field(source, "forwarded_for") {
        "" => field(source, "ip"),
        forwarded => forwarded,
    };
    match field(source, "user") {
        "" => format!("from source: {source}"),
        user => format!("by user '{user}', IP '{address}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::who;

    #[test]
    fn the_address_is_that_of_the_user() {
        for (source, expected) in [
            ("user=a b,ip=10.0.0.1", "by user 'a b', IP '10.0.0.1'"),
            (
                "user=a,forwarded_for=10.0.0.2",
                "by user 'a', IP '10.0.0.2'",
            ),
            (
                "user=a,ip=10.0.0.1,forwarded_for=10.0.0.2",
                "by user 'a', IP '10.0.0.2'",
            ),
            (
                "method=none,ip=10.0.0.1",
                "from source: method=none,ip=10.0.0.1",
            ),
        ] {
            assert_eq!(who(source), expected);
        }
    }
}
