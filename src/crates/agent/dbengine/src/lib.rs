// SPDX-License-Identifier: GPL-3.0-or-later
//! The dbengine storage engine: page codecs, files on disk, cache and queries.
//!
//! - [`page`]: the sample pages and their encodings.
//! - [`format`]: everything that is bytes on disk, and the startup recovery of a tier directory.
//!
//! - [`engine`]: the living engine on top of them. Start at [`Engine`].
//!
//! # In this order
//!
//! 1. [`Engine::open`] reads and repairs the files, so it takes a while and blocks. It fails without tier 0, and when another engine
//!    has a directory; without a higher tier it goes on, and [`Engine::missing_tiers`] names those.
//! 2. [`Engine::tier`] gives each tier as an `nd_storage::Tier`. A metric is made there, has one collector at a time, and its
//!    queries work at any time.
//! 3. At the end [`Engine::shutdown`], which dropping the engine does too. It stores also the pages of collectors that still
//!    exist, and they store nothing after it. With a disk that may not answer use [`Engine::shutdown_while_writing`].
//!
//! With `on_rotation` of [`EngineConfig`] the engine tells that it has deleted files: whoever keeps retentions asks again.

// only the module of Windows, which the standard library does not let read a file in parallel
#![cfg_attr(not(windows), forbid(unsafe_code))]

pub mod engine;
pub mod format;
pub mod page;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use engine::{Engine, EngineConfig, TierConfig};

/// The identity of a metric on disk.
pub type Uuid = [u8; 16];
