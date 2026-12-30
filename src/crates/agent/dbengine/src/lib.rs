// SPDX-License-Identifier: GPL-3.0-or-later
//! The dbengine storage engine: page codecs, files on disk, cache and queries.
//!
//! - [`page`]: the sample pages and their encodings.
//! - [`format`]: everything that is bytes on disk, and the startup recovery of a tier directory.
//!
//! - [`engine`]: the living engine on top of them. Start at [`Engine`].

#![forbid(unsafe_code)]

pub mod engine;
pub mod format;
pub mod page;

pub use engine::{Engine, EngineConfig, TierConfig};

/// The identity of a metric on disk.
pub type Uuid = [u8; 16];
