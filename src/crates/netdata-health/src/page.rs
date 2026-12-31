// SPDX-License-Identifier: GPL-3.0-or-later
//! The page where people configure the alerts of both kinds: the dynamic configuration of the Agent.

use std::ffi::{CStr, CString};
use std::marker::PhantomData;

use netdata_agent::page::{self, Answers, Item};
pub use netdata_agent::page::{Answer, Command, Form, Origin, Status};

/// As HTTP statuses. The dynamic configuration has some of its own.
pub const OK: u16 = 200;
pub const ACCEPTED: u16 = 202;
pub const ACCEPTED_BUT_OFF: u16 = 298;
pub const REFUSED: u16 = 400;
pub const UNKNOWN: u16 = 404;
pub const NOT_IMPLEMENTED: u16 = 501;
pub const BUSY: u16 = 503;

/// Alerts that have a place of their own on the page.
pub trait Kind: 'static {
    /// The id of the place where people make new ones. The id of an alert is this, `:` and its name.
    const ROOT: &'static CStr;

    /// Where the page shows them.
    const PATH: &'static CStr;

    /// Whether they can be tried.
    const HAS_TEST: bool;

    /// How one is shown that somebody has switched on.
    const ON: Status;

    /// Does what somebody wants. A thread that lists something comes here before that returns.
    fn configure(request: &Request<'_>) -> Answer;
}

/// What somebody wants of alerts of one kind.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub command: Command,
    /// The name, empty for the place where people make new ones.
    pub alert: &'a [u8],
    /// The name of the new one. Never empty for `Add`.
    pub added: &'a [u8],
    pub payload: &'a [u8],
    /// Who asks, in words.
    pub source: &'a [u8],
    /// The change comes from the disk, not from a person.
    pub is_saved: bool,
}

#[must_use]
pub fn message(status: u16, text: impl Into<Vec<u8>>) -> Answer {
    Answer {
        status,
        form: Form::Message,
        text: text.into(),
    }
}

/// Finds the alert of a request by its id.
struct ById<K>(PhantomData<K>);

impl<K: Kind> Answers for ById<K> {
    const PATH: &'static CStr = K::PATH;
    const HAS_TEST: bool = K::HAS_TEST;

    fn answer(request: &page::Request<'_>) -> Answer {
        let Some(rest) = request.id.strip_prefix(K::ROOT.to_bytes()) else {
            return message(REFUSED, "this is not the id of an alert");
        };
        let request = Request {
            command: request.command,
            alert: rest.strip_prefix(b":").unwrap_or_default(),
            added: request.added,
            payload: request.payload,
            source: request.source,
            is_saved: request.is_saved,
        };
        K::configure(&request)
    }
}

fn text(bytes: &[u8]) -> CString {
    // neither a name nor a path has a NUL
    CString::new(bytes).unwrap_or_default()
}

/// Without a name, that of the place for new ones.
fn id_of<K: Kind>(name: &[u8]) -> CString {
    if name.is_empty() {
        return K::ROOT.into();
    }
    text(&[K::ROOT.to_bytes(), b":", name].concat())
}

/// Adds an alert. If somebody has changed it on the page, the change comes before this returns.
pub fn list<K: Kind>(name: &[u8], source: &[u8], origin: Origin, is_on: bool) {
    let status = if is_on {
        Status::Accepted
    } else {
        Status::Disabled
    };
    page::list::<ById<K>>(&Item {
        id: &id_of::<K>(name),
        source: &text(source),
        origin,
        status,
        is_place: false,
    });
}

/// Adds the place where people make new alerts. Those that they have made come before this returns.
pub fn list_place<K: Kind>() {
    page::list::<ById<K>>(&Item {
        id: K::ROOT,
        source: c"internal",
        origin: Origin::Internal,
        status: Status::Accepted,
        is_place: true,
    });
}

#[must_use]
pub fn is_listed<K: Kind>(name: &[u8]) -> bool {
    page::is_listed(&id_of::<K>(name))
}

/// Whether a person has switched an alert off, or all alerts of this kind. The page may not have the alert yet.
#[must_use]
pub fn is_switched_off<K: Kind>(name: &[u8]) -> bool {
    page::is_switched_off(&id_of::<K>(name))
}

/// Has an alert with new rules switched as the page says. A person can switch all alerts while the rules are replaced. The page notes
/// that before it asks for each alert, so a question after the rules are in use cannot miss it. `switch` gets whether the alert has to
/// be off, and returns whether nothing was left to do. Repeated until the last answer is the one in use.
pub fn follow<K: Kind>(name: &[u8], mut switch: impl FnMut(bool) -> bool) {
    while !switch(is_switched_off::<K>(name)) {}
}

/// Without a name it is the place for new alerts.
pub fn unlist<K: Kind>(name: &[u8]) {
    page::unlist(&id_of::<K>(name));
}

pub fn show<K: Kind>(name: &[u8], is_on: bool) {
    page::show(
        &id_of::<K>(name),
        if is_on { K::ON } else { Status::Disabled },
    );
}

/// Has a person switch an alert on or off. Whether that was done.
#[cfg(feature = "agent-tests")]
pub(crate) fn switch<K: Kind>(name: &[u8], is_on: bool) -> bool {
    let command = if is_on {
        Command::Enable
    } else {
        Command::Disable
    };
    let answer = ById::<K>::answer(&page::Request {
        id: id_of::<K>(name).to_bytes(),
        command,
        added: b"",
        payload: b"",
        source: b"health-trace",
        is_saved: false,
    });
    (200..300).contains(&answer.status)
}
