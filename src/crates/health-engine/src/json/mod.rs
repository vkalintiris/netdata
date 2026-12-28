// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON as the Agent has always read and written it.

mod read;
mod write;

pub use read::Value;
pub(crate) use read::c_text;
pub(crate) use write::{Json, PIECE};
pub use write::{Place, Sink};
