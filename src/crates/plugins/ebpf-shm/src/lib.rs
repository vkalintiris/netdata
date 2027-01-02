// SPDX-License-Identifier: GPL-3.0-or-later
//! What `ebpf-go.plugin` counted in the kernel, for the programs that draw charts of it: `apps.plugin` for applications, the daemon for
//! cgroups and services, `network-viewer.plugin` for connections.
//!
//! Only `ebpf-go.plugin` writes this memory; `ebpf.plugin` draws its charts for applications and cgroups itself and shares nothing.
//! There are two segments, one with a row for each [`Process`] and one with the last [`DnsQuery`]s:
//!
//! ```no_run
//! use ebpf_shm::{Process, Segment};
//!
//! let mut segment = Segment::<Process>::system();
//! // each time that numbers are wanted
//! if let Some(published) = segment.refresh() {
//!     if published.header.has_files() {
//!         let opened = published.process(1).map(|init| init.files.opened);
//!     }
//! }
//! ```
//!
//! The numbers of a row are those of the last interval of the writer, which can last for many of the reader's. `ct` of each part changes
//! when they are new.
//!
//! `ebpf-go.plugin` is only on Linux. Elsewhere this finds no segment.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod bytes;
mod dns;
mod header;
mod lock;
mod process;
mod segment;

pub use dns::DnsQuery;
pub use header::Header;
pub use lock::{Lock, Refusal};
pub use process::{DirectoryCache, Files, Lookups, PageCache, Process, SAMPLE, Sockets};
pub use segment::{Published, Row, Segment};
