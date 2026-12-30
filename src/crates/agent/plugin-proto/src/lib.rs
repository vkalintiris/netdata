// SPDX-License-Identifier: GPL-3.0-or-later
//! The line protocol that external plugins and streaming peers speak: parsing and writing lines.
//!
//! The C daemon is the reference: word splitting, missing words, defaults and number encodings behave as there.
//! Nothing here holds charts, hosts or processes. What depends on them (the current chart scope, whether a chart
//! or a transaction exists) is for the caller to check.
//!
//! Lines are bytes, not UTF-8. Parsed commands borrow from the line they came from.
//!
//! - Plugin or child to daemon: [`LineBuffer`] cuts the stream into lines and [`Parser`] turns each into a
//!   [`Command`].
//! - Parent to child: [`ParentParser`] turns lines into [`ParentCommand`]s. Commands are bounded by [`LINE_MAX`]:
//!   cut them with [`LineBuffer::next_line_within`] and [`ParentParser::line_limit`].
//! - Daemon to plugin, child to parent and parent to child: the functions of [`mod@write`].
//!
//! ```
//! use nd_plugin_proto::{Command, Event, LineBuffer, Parser, Repertoire};
//!
//! let mut lines = LineBuffer::new();
//! let mut parser = Parser::new(Repertoire::Streaming);
//! let mut input: &[u8] = b"SET2 SLOT:2 'user' 10 # A\n";
//! while let Some(line) = lines.next_line(&mut input).unwrap() {
//!     let Some(Event::Command(Command::Set2(set))) = parser.parse(line).unwrap() else { panic!() };
//!     assert_eq!((set.slot.unwrap().get(), set.dimension, set.collected.as_i64()), (2, &b"user"[..], 10));
//!     assert!(set.value.is_none()); // "#": the value is the collected one
//! }
//! ```
//!
//! What a caller must do:
//!
//! - Use one [`Parser`] for each connection, and give it each line with its newline. Disconnect the peer on an error.
//! - Ask [`ParentParser::line_limit`] before each line of a parent.
//! - Sanitize ids, names and texts before [`mod@write`] gets them: it escapes nothing. A quote or a newline would end a
//!   word or a line.
//! - Validate the body of a function call before [`write::call_function`], or the body can carry commands.
//! - Check what needs state: the current chart or host, whether a chart or a transaction exists, and what the peer can
//!   do.
//!
//! To read the code, begin with `parser.rs` (a plugin or a child), `parent.rs` (a parent) and `write.rs`.

#![forbid(unsafe_code)]

pub mod command;
pub mod dyncfg;
pub mod number;
pub mod parent;
pub mod parser;
pub mod write;

pub use command::Command;
/// The most words a line can have; the rest are dropped.
pub use nd_text::split::PLUGINSD_MAX_WORDS as MAX_WORDS;
pub use nd_text::split::Words;
pub use number::{Encoded, Encoding};
pub use parent::{ParentCommand, ParentEvent, ParentParser};
pub use parser::{Body, BodyKind, Error, Event, LineBuffer, Parser, Repertoire};

/// The longest line the daemon puts on a stream in one piece; C sizes its read buffers with it.
pub const LINE_MAX: usize = 0x4000 - 128 - 1 - 768;
/// The most a deferred body may grow to. Also the bound of [`LineBuffer`] for one line.
pub const DEFERRED_MAX: usize = 100 * 1024 * 1024;
/// Chart slots above this are not used as cache indexes.
pub const CHART_SLOT_MAX: u32 = 1_000_000;
/// Dimension slots above this are not used as cache indexes.
pub const DIMENSION_SLOT_MAX: u32 = 65_535;
/// The timeout of a function that declares none, in seconds.
pub const FUNCTION_TIMEOUT_DEFAULT: i32 = 10;
/// The priority of a function that declares none.
pub const FUNCTION_PRIORITY_DEFAULT: i32 = 100;
