// SPDX-License-Identifier: GPL-3.0-or-later
//! The page where people configure the alerts of `health.d`: the dynamic configuration of the Agent.

/// The id of the place where people make new alerts. The id of an alert is this, `:` and its name.
pub const ROOT: &str = "health:alert:prototype";

/// Where the page shows them.
pub const PATH: &str = "/health/alerts/prototypes";

/// As HTTP statuses. The dynamic configuration has some of its own.
pub const OK: u16 = 200;
pub const ACCEPTED: u16 = 202;
pub const ACCEPTED_BUT_OFF: u16 = 298;
pub const REFUSED: u16 = 400;
pub const UNKNOWN: u16 = 404;
pub const NOT_IMPLEMENTED: u16 = 501;

/// Who an alert is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The place for new alerts.
    Internal,
    Stock,
    User,
    Page,
}

#[derive(Clone, Copy, Debug)]
pub struct Item<'a> {
    pub id: &'a str,
    /// The file and the line.
    pub source: &'a str,
    pub origin: Origin,
    pub is_on: bool,
    /// The place where people make new ones, else an alert.
    pub is_place: bool,
}

/// What the alerts need of the dynamic configuration. It is called without a lock of this crate, and may call
/// [`Health::configure`](crate::Health::configure) before it returns.
pub trait Page: Send + Sync {
    /// Shows an item at [`PATH`]. If somebody has changed it before, the change comes to `configure` before this returns.
    fn list(&self, item: &Item<'_>);

    fn unlist(&self, id: &str);

    /// An alert was switched on or off.
    fn show(&self, id: &str, is_on: bool);

    /// Whether a user has switched off the alert with this id, or the place for new ones.
    fn is_user_disabled(&self, id: &str) -> bool;

    /// Whether a change of it can be kept over a restart.
    fn can_store(&self, id: &str) -> bool;
}

/// A daemon without dynamic configuration.
impl Page for () {
    fn list(&self, _: &Item<'_>) {}
    fn unlist(&self, _: &str) {}
    fn show(&self, _: &str, _: bool) {}
    fn is_user_disabled(&self, _: &str) -> bool {
        false
    }
    fn can_store(&self, _: &str) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Get,
    Schema,
    Update,
    Add,
    Test,
    Remove,
    Enable,
    Disable,
    Restart,
    /// As a text for an alert file.
    ToFile,
}

/// What somebody wants of the alerts.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub command: Command,
    pub id: &'a str,
    /// The name of the new alert.
    pub added: &'a [u8],
    pub payload: &'a [u8],
    /// The change comes from the disk, not from a person.
    pub is_saved: bool,
}

/// What the text of an answer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Json,
    /// For a file.
    Text,
    /// A sentence, for the usual envelope of the dynamic configuration.
    Message,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub form: Form,
    pub text: Vec<u8>,
}

pub(crate) fn message(status: u16, text: impl Into<Vec<u8>>) -> Answer {
    Answer {
        status,
        form: Form::Message,
        text: text.into(),
    }
}

pub(crate) fn id_of(name: &[u8]) -> String {
    format!("{ROOT}:{}", String::from_utf8_lossy(name))
}
