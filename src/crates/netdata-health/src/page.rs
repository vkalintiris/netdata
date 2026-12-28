// SPDX-License-Identifier: GPL-3.0-or-later
//! The page where people configure the alerts of both kinds: the dynamic configuration of the Agent.

use crate::interface::{self as c, Bytes};
pub use crate::interface::{Author, Command, Form, Kind};
use crate::{configuration, others};

/// As HTTP statuses. The dynamic configuration has some of its own.
pub const OK: u16 = 200;
pub const ACCEPTED: u16 = 202;
pub const ACCEPTED_BUT_OFF: u16 = 298;
pub const REFUSED: u16 = 400;
pub const UNKNOWN: u16 = 404;
pub const NOT_IMPLEMENTED: u16 = 501;
pub const BUSY: u16 = 503;

/// As `netdata_health_configure`.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub command: Command,
    pub alert: &'a [u8],
    pub added: &'a [u8],
    pub payload: &'a [u8],
    pub source: &'a [u8],
    pub is_saved: bool,
}

pub struct Answer {
    pub status: u16,
    pub form: Form,
    pub text: Vec<u8>,
}

impl Answer {
    pub fn message(status: u16, text: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            form: Form::Message,
            text: text.into(),
        }
    }

    pub(crate) fn of_form(form: Form, text: Vec<u8>) -> Self {
        let status = OK;
        Self { status, form, text }
    }
}

pub(crate) fn answer(kind: Kind, request: &Request<'_>) -> Answer {
    match (kind, others::get()) {
        (Kind::HealthD, _) => configuration::configure(request),
        (Kind::AlertsD, Some(others)) => others.configure(request),
        (Kind::AlertsD, None) => Answer::message(UNKNOWN, "there are no such alerts"),
    }
}

/// Adds an alert. If somebody has changed it on the page, the change comes before this returns.
pub fn list(kind: Kind, name: &[u8], source: &[u8], author: Author, is_on: bool) {
    // SAFETY: the texts are valid for the call.
    unsafe { c::nd_health_list(kind, Bytes::of(name), Bytes::of(source), author, is_on) }
}

/// Adds the place where people make new alerts. Those that they have made come before this returns.
pub fn list_place(kind: Kind) {
    // SAFETY: nothing is asked of the caller.
    unsafe { c::nd_health_list_place(kind) }
}

#[must_use]
pub fn is_listed(kind: Kind, name: &[u8]) -> bool {
    // SAFETY: the name is valid for the call.
    unsafe { c::nd_health_is_listed(kind, Bytes::of(name)) }
}

/// Without a name it is the place for new alerts.
pub fn unlist(kind: Kind, name: &[u8]) {
    // SAFETY: the name is valid for the call.
    unsafe { c::nd_health_unlist(kind, Bytes::of(name)) }
}

pub fn show(kind: Kind, name: &[u8], is_on: bool) {
    // SAFETY: the name is valid for the call.
    unsafe { c::nd_health_show(kind, Bytes::of(name), is_on) }
}
