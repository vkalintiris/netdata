// SPDX-License-Identifier: GPL-3.0-or-later
//! The rules on the page of the dynamic configuration.

use std::sync::{Arc, Weak};

use nd_alerts::page::{self, Command, Form, Origin, Page};
use nd_dyncfg::{
    Action, Cmds, ConfigType, Configurable, Declaration, DynCfg, Request, SourceType, Status,
    message,
};
use nd_functions::{Access, Reply, status};
use nd_plugin_proto::command::ResultFormat;

use super::Rules;

pub struct RulesPage {
    dyncfg: Arc<DynCfg>,
    /// They own the page.
    rules: Weak<Rules>,
}

/// Answers for the rules that are on the page.
struct RuleAnswers(Weak<Rules>);

fn command(action: Action) -> Command {
    match action {
        Action::Get => Command::Get,
        Action::Schema => Command::Schema,
        Action::Update => Command::Update,
        Action::Add => Command::Add,
        Action::Test => Command::Test,
        Action::Remove => Command::Remove,
        Action::Enable => Command::Enable,
        Action::Disable => Command::Disable,
        Action::Restart => Command::Restart,
        Action::Userconfig => Command::ToFile,
    }
}

impl Configurable for RuleAnswers {
    fn handle(&self, request: &Request<'_>) -> Reply {
        let Some(rules) = self.0.upgrade() else {
            return message(status::SERVICE_UNAVAILABLE, "The agent is shutting down");
        };
        let answer = rules.configure(&page::Request {
            command: command(request.action),
            id: request.id,
            added: request.name.unwrap_or_default(),
            payload: &String::from_utf8_lossy(request.payload.unwrap_or_default()),
            source: request.source,
            is_saved: request.saved,
        });
        match answer.form {
            Form::Json => Reply::json(answer.status, answer.text),
            Form::Yaml => Reply::new(answer.status, ResultFormat::Yaml, answer.text),
            Form::Message => message(answer.status, &answer.text),
        }
    }
}

const COMMON: [Cmds; 5] = [
    Cmds::SCHEMA,
    Cmds::ENABLE,
    Cmds::DISABLE,
    Cmds::USERCONFIG,
    Cmds::TEST,
];

fn commands(more: &[Cmds]) -> Cmds {
    COMMON
        .iter()
        .chain(more)
        .fold(Cmds::NONE, |all, one| Cmds(all.0 | one.0))
}

impl RulesPage {
    pub fn new(dyncfg: Arc<DynCfg>, rules: Weak<Rules>) -> Self {
        Self { dyncfg, rules }
    }

    fn add(&self, id: &str, source: &str, origin: Origin, status: Status) {
        let is_place = origin == Origin::Internal;
        let declaration = Declaration {
            id,
            path: page::PATH,
            status,
            config_type: if is_place {
                ConfigType::Template
            } else {
                ConfigType::Job
            },
            source_type: match origin {
                Origin::Internal => SourceType::Internal,
                Origin::Stock => SourceType::Stock,
                Origin::User => SourceType::User,
                Origin::Page => SourceType::Dyncfg,
            },
            source,
            cmds: match origin {
                Origin::Internal => commands(&[Cmds::ADD]),
                Origin::Page => commands(&[Cmds::GET, Cmds::UPDATE, Cmds::REMOVE]),
                Origin::Stock | Origin::User => commands(&[Cmds::GET, Cmds::UPDATE]),
            },
            view_access: Access::default(),
            edit_access: Access::default(),
        };
        // an id that is refused is logged there
        let _ = self
            .dyncfg
            .add(&declaration, Arc::new(RuleAnswers(self.rules.clone())));
    }
}

impl Page for RulesPage {
    fn list(&self, id: &str, source: &str, origin: Origin, is_on: bool) {
        let status = if is_on {
            Status::Accepted
        } else {
            Status::Disabled
        };
        self.add(id, source, origin, status);
    }

    fn list_place(&self) {
        self.add(page::ROOT, "internal", Origin::Internal, Status::Accepted);
    }

    fn is_listed(&self, id: &str) -> bool {
        self.dyncfg.exists(id)
    }

    fn unlist(&self, id: &str) {
        self.dyncfg.remove(id);
    }

    fn show(&self, id: &str, is_on: bool) {
        let status = if is_on {
            Status::Running
        } else {
            Status::Disabled
        };
        self.dyncfg.status(id, status);
    }

    fn can_store(&self, id: &str) -> bool {
        DynCfg::can_store(id)
    }
}
