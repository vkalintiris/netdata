// SPDX-License-Identifier: GPL-3.0-or-later

//! Signed releases of the Netdata Agent: what they are, whether to trust them, and how they get on disk.
//!
//! This code runs as root on input that anyone may have written, and has no network code. The order of trust is:
//! a [`Layout`] is not trusted at all; its document is, once [`Release::verify`] has checked it against pinned keys; an
//! archive is, once its digest is the one in that document; and the [`Store`] holds only what passed all of this.
//!
//! ```no_run
//! # use nd_release::*;
//! # fn update(keys: &KeyRing, manager: Version, chosen: &std::collections::BTreeSet<String>)
//! # -> Result<(), Box<dyn std::error::Error>> {
//! let layout = Layout::open("/var/lib/netdata-manager/staging".as_ref())?;
//! let release = Release::verify(layout.signed_document(None)?, keys, manager, std::time::SystemTime::now())?;
//! let selection = release.select(chosen, &Platform::of_this_system())?;
//! let wanted = Wanted { channel: Channel::Stable, rollback: None };
//!
//! let mut store = Store::open("/opt/netdata".as_ref(), manager)?;
//! store.check(&release, wanted)?;
//! let id = store.install(&release, &selection, &layout)?;
//! store.activate(&id, wanted)?;
//! // Restart the Agent from store.active(), then:
//! store.prune(&[])?;
//! # Ok(()) }
//! ```

#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

#[cfg(any(test, feature = "builder"))]
pub mod builder;
mod digest;
pub mod document;
mod files;
pub mod layout;
mod release;
mod signature;
mod store;
mod sys;
mod unpack;
mod version;

pub use digest::{BadDigest, Digest};
pub use document::{Document, DocumentError, Platform};
pub use files::FileChange;
pub use layout::{Layout, LayoutError, SignedDocument};
pub use release::{BadReleaseId, Release, ReleaseError, ReleaseId, SelectError, Selection};
pub use signature::{KeyError, KeyRing, MAX_SIZE as MAX_SIGNATURE_SIZE, SignatureError};
pub use store::{Installed, Store, StoreError};
pub use sys::IoError;
pub use unpack::{EntryError, UnpackError};
pub use version::{BadVersion, Build, Channel, Refused, Version, Wanted, admit};
