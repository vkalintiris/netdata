// SPDX-License-Identifier: GPL-3.0-or-later
//! Text formats of the daemon: patterns, sanitizers, numbers, JSON, durations, sizes and dates.
//!
//! The C daemon works with bytes that end at the first NUL, so the functions here take byte slices (anything
//! `AsRef<[u8]>`), stop at a NUL where C would, and write to a `Vec<u8>`: the text is not always valid UTF-8.

#![forbid(unsafe_code)]

pub mod console;
mod cstr;
pub mod datetime;
pub mod duration;
pub mod fields;
pub mod json;
pub mod json_keys;
mod localtime;
pub mod number;
pub mod option;
pub mod pattern;
pub mod sanitize;
pub mod size;
pub mod split;
pub mod units;
pub mod url;
pub mod uuid;

pub use json::{JsonOptions, JsonWriter};
pub use pattern::{PatternMatch, PrefixMode, SimplePattern};
