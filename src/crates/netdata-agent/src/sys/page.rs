// SPDX-License-Identifier: GPL-3.0-or-later
//! The page of the dashboard where people configure the Agent, which is its dynamic configuration:
//! `src/daemon/dyncfg/dyncfg-rust.c`, and functions of `dyncfg.h`. All of it is about the Agent's own host.
//!
//! Each function takes locks of the page inside. No lock is held when `PageAnswer` is called. Who answers may use all of
//! these functions, so their caller holds no lock that the answers take.
use super::*;

agent_types! {
    /// Where an answer is written.
    BUFFER = struct web_buffer;
}

/// What somebody wants, as `DYNCFG_CMDS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageCommand {
    /// The form for the item, as a JSON schema.
    Schema,
    /// What the form shows.
    Get,
    /// To try the payload, and to change nothing.
    Test,
    /// A new item.
    Add,
    /// To replace what an item has with the payload.
    Update,
    /// An item goes.
    Remove,
    /// To switch an item on.
    Enable,
    /// To switch an item off.
    Disable,
    /// The payload as the text of a file.
    ToFile,
    /// To begin again.
    Restart,
}

given_by_c!(PageCommand: Schema, Get, Test, Add, Update, Remove, Enable, Disable, ToFile, Restart);

/// How the page shows an item.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum PageStatus {
    /// It is on.
    Accepted,
    /// It is on, and works.
    Running,
    /// It is off.
    Disabled,
}

/// Where an item comes from.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageOrigin {
    /// The code.
    Internal,
    /// A file of the package.
    Stock,
    /// A file of the user.
    User,
    /// The page itself.
    Page,
}

/// What the text of an answer is.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageForm {
    /// For a person.
    Message,
    /// What `Schema` and `Get` want.
    Json,
    /// Any text.
    Text,
    /// A file in YAML.
    Yaml,
}

/// What is asked of an item. The texts are valid for the call.
#[repr(C)]
pub struct PageRequest {
    /// Of the item.
    pub id: Bytes,
    /// What to do.
    pub command: MaybeUninit<PageCommand>,
    /// For `Add`: the name of the new item. The page lists it as the id, `:` and the name.
    pub added: Bytes,
    /// What was sent with it, mostly JSON.
    pub payload: Bytes,
    /// Who asks, in words.
    pub source: Bytes,
    /// The page read it from the disk, where it is when somebody asked for it earlier.
    pub is_saved: bool,
}

/// Answers a request. Calls `nd_agent_page_reply` once, with `to`, and returns what that returns.
pub type PageAnswer = unsafe extern "C" fn(request: *const PageRequest, to: *mut BUFFER) -> c_int;

/// Something on the page. All texts end with a NUL.
#[repr(C)]
pub struct PageItem {
    /// Words with `:` between them.
    pub id: *const c_char,
    /// Where the page shows it.
    pub path: *const c_char,
    /// The file and line, or in other words.
    pub source: *const c_char,
    /// The kind of `source`.
    pub origin: PageOrigin,
    /// How it is shown.
    pub status: PageStatus,
    /// People can add items there. Else it is one of these, whose id begins with that of the place.
    pub is_place: bool,
    /// It can be tried.
    pub has_test: bool,
    /// Who answers. Several threads may call it at once.
    pub answer: PageAnswer,
}

unsafe extern "C" {
    /// Adds an item, or replaces the one with this id. Before it returns, `answer` is called for what people have done with it on the
    /// page: that of an item with `Enable`, `Disable` or `Update`, that of a place with `Add` for each item that they have added.
    pub fn nd_agent_page_list(item: *const PageItem);

    /// Takes the item with this id from the page, if there is one.
    pub fn nd_agent_page_unlist(id: *const c_char);

    /// Whether the page has an item with this id. It forgets one that a person removes only after that is answered.
    pub fn dyncfg_exists(id: *const c_char) -> bool;

    /// Whether a person has switched the item with this id off, or the place that it belongs to. The page may not have the item yet.
    /// It notes a switch of the place before it asks `PageAnswer` for the items, and one of an item after the answer.
    pub fn dyncfg_job_is_user_disabled(id: *const c_char) -> bool;

    /// Shows the item with this id in another way.
    pub fn nd_agent_page_show(id: *const c_char, status: PageStatus);

    /// Writes an answer. `status` is an HTTP status, or one of the page. Returns what `PageAnswer` has to return.
    pub fn nd_agent_page_reply(to: *mut BUFFER, status: u16, form: PageForm, text: Bytes) -> c_int;
}
