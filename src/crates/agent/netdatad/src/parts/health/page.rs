// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts on the page of the dynamic configuration.

use std::sync::{Arc, OnceLock, Weak};

use nd_dyncfg::{
    Action, Cmds, ConfigType, Configurable, Declaration, DynCfg, Request, SourceType, Status,
    message,
};
use nd_functions::{Access, Reply, status};
use nd_health::Health;
use nd_health::page::{self, Command, Form, Item, Origin, Page};

pub struct Dashboard {
    dyncfg: Arc<DynCfg>,
    /// It owns the page.
    health: OnceLock<Weak<Health>>,
}

/// Answers for the alerts that are on the page.
struct Alerts(Weak<Health>);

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

impl Configurable for Alerts {
    fn handle(&self, request: &Request<'_>) -> Reply {
        let Some(health) = self.0.upgrade() else {
            return message(status::SERVICE_UNAVAILABLE, "The agent is shutting down");
        };
        let answer = health.configure(&page::Request {
            command: command(request.action),
            id: request.id,
            added: request.name.unwrap_or_default().as_bytes(),
            payload: request.payload.unwrap_or_default(),
            is_saved: request.saved,
        });
        match answer.form {
            Form::Json => Reply::json(answer.status, answer.text),
            Form::Text => Reply::new(
                answer.status,
                nd_plugin_proto::command::ResultFormat::Plain,
                answer.text,
            ),
            Form::Message => message(answer.status, &String::from_utf8_lossy(&answer.text)),
        }
    }
}

const fn status_of(is_on: bool) -> Status {
    if is_on {
        Status::Accepted
    } else {
        Status::Disabled
    }
}

fn commands_of(item: &Item<'_>) -> Cmds {
    let mut commands = vec![Cmds::SCHEMA, Cmds::ENABLE, Cmds::DISABLE, Cmds::USERCONFIG];
    if item.is_place {
        commands.push(Cmds::ADD);
    } else {
        commands.extend([Cmds::GET, Cmds::UPDATE]);
        if item.origin == Origin::Page {
            commands.push(Cmds::REMOVE);
        }
    }
    commands
        .into_iter()
        .fold(Cmds::NONE, |all, one| Cmds(all.0 | one.0))
}

impl Dashboard {
    pub fn new(dyncfg: Arc<DynCfg>) -> Self {
        Self {
            dyncfg,
            health: OnceLock::new(),
        }
    }

    pub fn connect(&self, health: &Arc<Health>) {
        // there is one
        let _ = self.health.set(Arc::downgrade(health));
    }
}

impl Page for Dashboard {
    fn list(&self, item: &Item<'_>) {
        let declaration = Declaration {
            id: item.id,
            path: page::PATH,
            status: status_of(item.is_on),
            config_type: if item.is_place {
                ConfigType::Template
            } else {
                ConfigType::Job
            },
            source_type: match item.origin {
                Origin::Internal => SourceType::Internal,
                Origin::Stock => SourceType::Stock,
                Origin::User => SourceType::User,
                Origin::Page => SourceType::Dyncfg,
            },
            source: item.source,
            cmds: commands_of(item),
            view_access: Access::default(),
            edit_access: Access::default(),
        };
        let health = self.health.get().cloned().unwrap_or_default();
        // an id that is refused is logged there
        let _ = self.dyncfg.add(&declaration, Arc::new(Alerts(health)));
    }

    fn unlist(&self, id: &str) {
        self.dyncfg.remove(id);
    }

    fn show(&self, id: &str, is_on: bool) {
        self.dyncfg.status(id, status_of(is_on));
    }

    fn is_user_disabled(&self, id: &str) -> bool {
        self.dyncfg.is_user_disabled(id) || self.dyncfg.is_user_disabled(page::ROOT)
    }

    fn can_store(&self, id: &str) -> bool {
        DynCfg::can_store(id)
    }
}
