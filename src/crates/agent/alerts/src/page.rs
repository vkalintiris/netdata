// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-health/src/page.rs at 5e09cda807: the part that the rules of alerts.d use.
//! The alerts in the dynamic configuration of the daemon. The daemon implements [`Page`], and gives what users do there
//! to [`Alerts::configure`](crate::Alerts::configure).

/// The id of the place where people make new alerts. The id of an alert is this, `:` and its name.
pub const ROOT: &str = "health:alert:rule";
/// Where the dashboard shows them.
pub const PATH: &str = "/alerts/rules";

/// As HTTP statuses. The dynamic configuration has some of its own.
pub const OK: u16 = 200;
pub const ACCEPTED_BUT_OFF: u16 = 298;
pub const REFUSED: u16 = 400;
pub const UNKNOWN: u16 = 404;
pub const BUSY: u16 = 503;

/// Where a configuration comes from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Origin {
    Stock,
    User,
    /// A person changed or made it on the dashboard.
    Page,
    /// The place for new ones.
    Internal,
}

/// The list of the dynamic configuration. An alert can be tried (`test`). No method may wait for the rules.
///
/// [`Alerts::configure`](crate::Alerts::configure) may be called from inside [`list`](Self::list) and
/// [`list_place`](Self::list_place), with what a user changed before.
pub trait Page {
    /// Adds an alert, with its full id. One that is there is replaced.
    fn list(&self, id: &str, source: &str, origin: Origin, is_on: bool);

    /// Adds the place [`ROOT`], where people make new alerts.
    fn list_place(&self);

    fn is_listed(&self, id: &str) -> bool;

    fn unlist(&self, id: &str);

    /// Shows an alert as switched on or off.
    fn show(&self, id: &str, is_on: bool);

    /// Whether a change of this id can be stored: its file name must not be too long.
    fn can_store(&self, id: &str) -> bool;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command {
    Add,
    Update,
    Remove,
    Enable,
    Disable,
    Schema,
    Get,
    /// `userconfig`: the change as a text for a file.
    ToFile,
    Test,
    Restart,
}

/// What somebody wants of the alerts.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub command: Command,
    /// [`ROOT`], or [`ROOT`], `:` and the name.
    pub id: &'a str,
    /// The name of the new one. Never empty for `Add`.
    pub added: &'a str,
    pub payload: &'a str,
    /// Who asks, in words.
    pub source: &'a str,
    /// The change comes from the disk, not from a person.
    pub is_saved: bool,
}

/// What the text of an answer is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Form {
    /// For a person; the daemon puts it into `{"status": ..., "message": ...}`.
    Message,
    Json,
    Yaml,
}

#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub form: Form,
    pub text: String,
}

pub(crate) fn message(status: u16, text: impl Into<String>) -> Answer {
    Answer {
        status,
        form: Form::Message,
        text: text.into(),
    }
}
