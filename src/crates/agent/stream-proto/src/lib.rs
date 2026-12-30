// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming between daemons, without sockets: how two daemons agree on a connection, and how its bytes are compressed.
//!
//! The commands that go over the connection, also those of replication, are in `nd-plugin-proto`.
//!
//! | Module | Contents |
//! |---|---|
//! | [`capabilities`] | the capability bits and their negotiation |
//! | [`handshake`] | the `STREAM` request, the admission of a child, the replies and the reason codes |
//! | [`compression`] | algorithm selection, the four codecs, frames on both sides |
//! | [`path`] | the stream path of a host and its JSON |
//! | [`conf`] | `stream.conf` as typed structs |

#![forbid(unsafe_code)]

pub mod capabilities;
pub mod compression;
pub mod conf;
pub mod handshake;
pub mod path;

pub use capabilities::Capabilities;

/// The most plaintext a frame may decompress to.
pub const COMPRESSION_MAX_CHUNK: usize = 0x4000;
/// The most plaintext a sender puts in a frame, and the most compressed bytes a receiver accepts in one.
pub(crate) const COMPRESSION_MAX_MSG_SIZE: usize = COMPRESSION_MAX_CHUNK - 128 - 1;
