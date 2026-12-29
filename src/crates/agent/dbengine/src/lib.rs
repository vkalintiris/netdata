// SPDX-License-Identifier: GPL-3.0-or-later
//! The dbengine storage engine: page codecs, files on disk, cache and queries.
//!
//! - [`page`]: the sample pages and their encodings.
//! - [`format`]: everything that is bytes on disk, and the startup recovery of a tier directory.
//!
//! Caches, the metric registry and the event loop build on these. They plug into recovery through
//! [`format::Registry`].

pub mod format;
pub mod page;

/// The identity of a metric on disk.
pub type Uuid = [u8; 16];
