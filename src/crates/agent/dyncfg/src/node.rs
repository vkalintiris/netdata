// SPDX-License-Identifier: GPL-3.0-or-later
//! One configuration and its states.

use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use nd_functions::{Access, Provider};
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType, Status};
use uuid::Uuid;

use crate::daemon::Configurable;

/// A command that a user can send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Get,
    Schema,
    Update,
    Add,
    Test,
    Remove,
    Enable,
    Disable,
    Restart,
    Userconfig,
}

impl Action {
    const ALL: [Self; 10] = [
        Self::Get,
        Self::Schema,
        Self::Update,
        Self::Add,
        Self::Test,
        Self::Remove,
        Self::Enable,
        Self::Disable,
        Self::Restart,
        Self::Userconfig,
    ];

    pub fn from_name(name: &[u8]) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.name().as_bytes() == name)
    }

    pub const fn cmd(self) -> Cmds {
        match self {
            Self::Get => Cmds::GET,
            Self::Schema => Cmds::SCHEMA,
            Self::Update => Cmds::UPDATE,
            Self::Add => Cmds::ADD,
            Self::Test => Cmds::TEST,
            Self::Remove => Cmds::REMOVE,
            Self::Enable => Cmds::ENABLE,
            Self::Disable => Cmds::DISABLE,
            Self::Restart => Cmds::RESTART,
            Self::Userconfig => Cmds::USERCONFIG,
        }
    }

    pub fn name(self) -> &'static str {
        self.cmd().names().next().unwrap_or_default()
    }

    /// Changes something in the owner, or restarts it.
    pub(crate) fn is_mutation(self) -> bool {
        matches!(
            self,
            Self::Add | Self::Update | Self::Remove | Self::Enable | Self::Disable | Self::Restart
        )
    }

    pub(crate) fn takes_name(self) -> bool {
        matches!(self, Self::Add | Self::Test | Self::Userconfig)
    }

    pub(crate) fn takes_payload(self) -> bool {
        matches!(
            self,
            Self::Add | Self::Update | Self::Test | Self::Userconfig
        )
    }
}

pub(crate) const RUNNING: u16 = 200;
pub(crate) const ACCEPTED: u16 = 202;
pub(crate) const ACCEPTED_DISABLED: u16 = 298;
pub(crate) const RESTART_REQUIRED: u16 = 299;

pub(crate) fn is_success(code: u16) -> bool {
    (200..300).contains(&code)
}

/// The status that a successful answer gives.
pub(crate) fn status_of(code: u16) -> Status {
    match code {
        ACCEPTED_DISABLED => Status::Disabled,
        RUNNING => Status::Running,
        _ => Status::Accepted,
    }
}

/// Ids and names become file names, words of protocol lines and arguments of plugins that run as root.
pub(crate) fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\'' || c == '"')
}

/// The commands that a configuration of this kind and origin has, out of those its owner declared.
pub(crate) fn sanitize_cmds(kind: ConfigType, source_type: SourceType, cmds: Cmds) -> Cmds {
    let mut bits = cmds.0 | Cmds::SCHEMA.0;
    let toggles = Cmds::ENABLE.0 | Cmds::DISABLE.0;
    if bits & toggles != 0 {
        bits |= toggles;
    }
    if kind == ConfigType::Template {
        bits |= Cmds::ADD.0;
        bits &= !(Cmds::GET.0 | Cmds::UPDATE.0);
    } else {
        bits &= !Cmds::ADD.0;
    }
    if kind == ConfigType::Job && source_type == SourceType::Dyncfg {
        bits |= Cmds::REMOVE.0;
    } else {
        bits &= !Cmds::REMOVE.0;
    }
    Cmds(bits)
}

/// The template of a job: its id without the last `:name`.
pub(crate) fn template_of(id: &str) -> Option<&str> {
    id.rsplit_once(':').map(|(template, _)| template)
}

/// Whether `id` is a job of `template`, directly.
pub(crate) fn is_job_of(id: &str, template: &str) -> bool {
    let name = id.strip_prefix(template).and_then(|r| r.strip_prefix(':'));
    name.is_some_and(|name| !name.is_empty() && !name.contains(':'))
}

pub(crate) fn now_ut() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

/// Who runs the commands of a configuration.
#[derive(Clone)]
pub(crate) enum Owner {
    /// A plugin's connection.
    Plugin(Arc<dyn Provider>),
    Daemon(Arc<dyn Configurable>),
}

impl Owner {
    pub(crate) fn is_available(&self) -> bool {
        match self {
            Self::Plugin(provider) => provider.is_available(),
            Self::Daemon(_) => true,
        }
    }

    /// Whether `self` is a connection of a plugin that `now` took the place of. The daemon's own handlers come and go
    /// with each registration.
    pub(crate) fn is_replaced_by(&self, now: Option<&Self>) -> bool {
        matches!((self, now), (Self::Plugin(_), Some(Self::Plugin(p))) if !self.is_connection(p))
    }

    pub(crate) fn is_connection(&self, other: &Arc<dyn Provider>) -> bool {
        matches!(self, Self::Plugin(p) if std::ptr::addr_eq(Arc::as_ptr(p), Arc::as_ptr(other)))
    }
}

/// What the owner last said, or what was accepted from a user since.
#[derive(Clone, Debug, Default)]
pub(crate) struct Current {
    pub status: Status,
    pub source_type: SourceType,
    pub source: String,
    pub created_ut: u64,
    pub modified_ut: u64,
}

/// What users changed, which is what the file holds.
#[derive(Clone, Debug, Default)]
pub(crate) struct Saved {
    pub saves: u32,
    pub user_disabled: bool,
    pub status: Status,
    pub source_type: SourceType,
    pub source: String,
    pub payload: Option<Arc<[u8]>>,
    pub content_type: String,
    /// The file has settings that cannot be trusted.
    pub invalid_payload: bool,
    pub created_ut: u64,
    pub modified_ut: u64,
}

/// Where a registration of the restore protocol stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The owner does not take part in it.
    #[default]
    Legacy,
    Adding,
    Pending,
    Uncertain,
    Adopted,
    Blocked,
    Withdrawn,
}

/// The restore protocol's view of one registration. All of it is dropped when a new one replaces it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Restore {
    pub phase: Phase,
    pub generation: String,
    /// The binding of the template this job belongs to.
    pub parent: u64,
    pub binding: u64,
    /// Orders decisions and edits.
    pub revision: u64,
    /// The last message sent, whose answer counts.
    pub delivery: u64,
    /// Counts the status reports of the owner.
    pub health: u64,
    pub edit_revision: u64,
    pub stock_add: u64,
    pub deadline: Option<Instant>,
    pub edit_deadline: Option<Instant>,
    pub published: bool,
    pub via_template: bool,
    pub add_saved: bool,
    pub hidden: bool,
    pub disable_requested: bool,
    pub policy_pending: bool,
    pub mutation: Option<Action>,
}

pub(crate) struct Node {
    /// Tells a node from an earlier one with the same id.
    pub serial: u64,
    pub host: Uuid,
    pub path: String,
    pub cmds: Cmds,
    pub kind: ConfigType,
    pub view_access: Access,
    pub edit_access: Access,
    pub current: Current,
    pub saved: Saved,
    pub restart_required: bool,
    pub plugin_rejected: bool,
    pub sync: bool,
    /// The Function `config <id>` is registered.
    pub listed: bool,
    pub owner: Option<Owner>,
    /// Counts the registrations by an owner.
    pub registrations: u64,
    /// Counts what the daemon repeated to the owner.
    pub replays: u64,
    /// Counts what the owner said about it: registrations, statuses, answers to what was repeated.
    pub reports: u64,
    /// The owner took it back while its file was written: without a file nothing of it stays.
    pub let_go: bool,
    pub restore: Restore,
}

impl Node {
    pub(crate) fn is_available(&self) -> bool {
        self.listed && self.owner.as_ref().is_some_and(Owner::is_available)
    }

    /// It was offered to the plugin through its template, but in the end its settings were not saved.
    pub(crate) fn is_abandoned(&self) -> bool {
        self.restore.via_template && !self.restore.published && !self.has_replacement()
    }

    /// The user's settings have to replace what the owner registered.
    pub(crate) fn has_replacement(&self) -> bool {
        self.saved.source_type == SourceType::Dyncfg || self.saved.invalid_payload
    }

    /// The owner took the saved settings.
    pub(crate) fn adopted(&mut self, code: u16) {
        self.plugin_rejected = false;
        self.restart_required = code == RESTART_REQUIRED;
        self.current.status = self.saved.status;
        self.current.source_type = self.saved.source_type;
        self.current.source.clone_from(&self.saved.source);
        if self.saved.created_ut != 0 {
            self.current.created_ut = self.current.created_ut.min(self.saved.created_ut);
        }
        self.current.modified_ut = self.current.modified_ut.max(self.saved.modified_ut);
    }
}
