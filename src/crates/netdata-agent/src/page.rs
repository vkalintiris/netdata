// SPDX-License-Identifier: GPL-3.0-or-later
//! The page of the dashboard where people configure the Agent: its dynamic configuration.
//!
//! A component lists a place, where people add items, and its items, whose ids begin with that of the place and `:`. What people do
//! there comes to its [`Answers`].
use crate::sys::{Bytes, page as sys};
use std::ffi::{CStr, c_int};

pub use sys::{
    PageCommand as Command, PageForm as Form, PageOrigin as Origin, PageStatus as Status,
};

/// What is asked of an item.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// Of the item.
    pub id: &'a [u8],
    /// What to do.
    pub command: Command,
    /// For [`Command::Add`]: the name of the new item. The page lists it as the id, `:` and the name.
    pub added: &'a [u8],
    /// What was sent with it, mostly JSON.
    pub payload: &'a [u8],
    /// Who asks, in words.
    pub source: &'a [u8],
    /// Somebody asked for it earlier, and the page read it from the disk now.
    pub is_saved: bool,
}

/// What people see.
pub struct Answer {
    /// An HTTP status, or one of the page.
    pub status: u16,
    /// What the text is.
    pub form: Form,
    /// For a person, or for the page.
    pub text: Vec<u8>,
}

/// Who answers for a place and its items.
pub trait Answers {
    /// Where the page shows the items.
    const PATH: &'static CStr;

    /// Whether an item can be tried.
    const HAS_TEST: bool;

    /// The page prepares its file before it asks for a change, so one that cannot be stored seldom comes here. Several threads may ask
    /// at once, and also a thread that lists an item, before that returns. A panic ends the Agent.
    fn answer(request: &Request<'_>) -> Answer;
}

/// Something on the page.
#[derive(Clone, Copy, Debug)]
pub struct Item<'a> {
    /// Words with `:` between them.
    pub id: &'a CStr,
    /// The file and line, or in other words.
    pub source: &'a CStr,
    /// The kind of `source`. People can remove items of [`Origin::Page`].
    pub origin: Origin,
    /// How it is shown.
    pub status: Status,
    /// People can add items there.
    pub is_place: bool,
}

/// Adds an item, or replaces the one with this id. What people have done with it on the page is asked of `A` before this returns:
/// that of an item is on, off or changed, and that of a place is each item that they have added.
pub fn list<A: Answers>(item: &Item<'_>) {
    let item = sys::PageItem {
        id: item.id.as_ptr(),
        path: A::PATH.as_ptr(),
        source: item.source.as_ptr(),
        origin: item.origin,
        status: item.status,
        is_place: item.is_place,
        has_test: A::HAS_TEST,
        answer: answer::<A>,
    };
    // SAFETY: the texts are valid for the call, and the function gets what it expects.
    unsafe { sys::nd_agent_page_list(&item) }
}

/// # Safety
/// `request` is valid for the call, and C has written it. `to` is for one answer.
unsafe extern "C" fn answer<A: Answers>(
    request: *const sys::PageRequest,
    to: *mut sys::BUFFER,
) -> c_int {
    // SAFETY: the caller promises it.
    let request = unsafe {
        let request = &*request;
        Request {
            id: request.id.get(),
            command: sys::PageCommand::known(request.command).unwrap_or(Command::Restart),
            added: request.added.get(),
            payload: request.payload.get(),
            source: request.source.get(),
            is_saved: request.is_saved,
        }
    };
    let Answer { status, form, text } = A::answer(&request);
    // SAFETY: the caller promises it, and the text is valid for the call.
    unsafe { sys::nd_agent_page_reply(to, status, form, Bytes::of(&text)) }
}

/// Takes an item from the page, if it is there.
pub fn unlist(id: &CStr) {
    // SAFETY: the id is valid for the call.
    unsafe { sys::nd_agent_page_unlist(id.as_ptr()) }
}

/// Whether the page has an item. It forgets one that a person removes only after that is answered.
pub fn is_listed(id: &CStr) -> bool {
    // SAFETY: the id is valid for the call.
    unsafe { sys::dyncfg_exists(id.as_ptr()) }
}

/// Whether a person has switched an item off, or its place. The page may not have the item yet. It notes a switch of the place before
/// [`Answers`] hear of it, and one of an item after the answer.
pub fn is_switched_off(id: &CStr) -> bool {
    // SAFETY: the id is valid for the call.
    unsafe { sys::dyncfg_job_is_user_disabled(id.as_ptr()) }
}

/// Shows an item in another way.
pub fn show(id: &CStr, status: Status) {
    // SAFETY: the id is valid for the call.
    unsafe { sys::nd_agent_page_show(id.as_ptr(), status) }
}
