// SPDX-License-Identifier: GPL-3.0-or-later

//! The wire format of IPP (RFC 8010), as far as the two requests of this plugin need it.
//!
//! A message is a header (version, operation or status, request id), groups of attributes, each
//! opened by a delimiter tag, and an end tag. CUPS opens a new group for every printer and job.

mod request;
mod response;

pub use request::{Operation, Request};
pub use response::{ParseError, Response};

/// Delimiter tags (values below `0x10`).
pub mod delimiter {
    pub const OPERATION: u8 = 0x01;
    pub const JOB: u8 = 0x02;
    pub const END: u8 = 0x03;
    pub const PRINTER: u8 = 0x04;
}

/// Value tags.
pub mod tag {
    pub const INTEGER: u8 = 0x21;
    pub const BOOLEAN: u8 = 0x22;
    pub const ENUM: u8 = 0x23;
    pub const NAME_WITH_LANGUAGE: u8 = 0x36;
    pub const NAME: u8 = 0x42;
    pub const KEYWORD: u8 = 0x44;
    pub const URI: u8 = 0x45;
    pub const CHARSET: u8 = 0x47;
    pub const LANGUAGE: u8 = 0x48;
}
