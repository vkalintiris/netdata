// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming between daemons: the formats and the state machines of the protocol, without sockets.
//!
//! | Module | Contents |
//! |---|---|
//! | [`capabilities`] | the capability bits and their negotiation |
//! | [`handshake`] | the `STREAM` request, the admission of a child, the replies and the reason codes |
//! | [`compression`] | algorithm selection, the four codecs, frames on both sides |
//! | [`path`] | the stream path of a host and its JSON |
//! | [`replication`] | the text of the replication commands |
//! | [`conf`] | `stream.conf` as typed structs |

pub mod capabilities;
pub mod compression;
pub mod conf;
pub mod handshake;
mod number;
pub mod path;
pub mod replication;
mod words;

pub use capabilities::Capabilities;

/// The most plaintext a frame may decompress to.
pub const COMPRESSION_MAX_CHUNK: usize = 0x4000;
/// The most plaintext a sender puts in a frame, and the most compressed bytes a receiver accepts in one.
pub const COMPRESSION_MAX_MSG_SIZE: usize = COMPRESSION_MAX_CHUNK - 128 - 1;
/// The longest protocol line.
pub const PLUGINSD_LINE_MAX: usize = COMPRESSION_MAX_MSG_SIZE - 768;
