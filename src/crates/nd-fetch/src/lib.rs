// SPDX-License-Identifier: GPL-3.0-or-later

//! Downloads signed releases of the Netdata Agent from OCI registries.
//!
//! Whoever reads what a registry sends may be attacked by it, so a process without privileges does that. The caller,
//! which runs as root, uses a [`Downloader`]. It starts that process for each task, gives it open files to fill, and
//! treats all it says as hostile. In between, the caller verifies the document of the release and chooses from it:
//!
//! ```no_run
//! # use nd_fetch::*;
//! # use nd_release::*;
//! # use std::{collections::BTreeSet, fs::{self, File}, ops::ControlFlow, path::Path, time::SystemTime};
//! # fn update(config: &Config, user: User, keys: &KeyRing, manager: Version, chosen: &BTreeSet<String>, staging: &Path)
//! # -> Result<(), Box<dyn std::error::Error>> {
//! let downloader = Downloader {
//!     program: "/usr/libexec/nd-fetch".into(),
//!     args: vec![],
//!     user,
//!     settings: Settings::load(config)?,
//! };
//! let mut observer = |event| {
//!     if let Event::Failed(failure) = event {
//!         eprintln!("{failure}");
//!     }
//!     ControlFlow::Continue(())
//! };
//! let accept = |signed| Release::verify(signed, keys, manager, SystemTime::now());
//! let found = downloader.document(&"stable".parse()?, accept, &mut observer)?;
//! let release = found.value;
//! let selection = release.select(chosen, &Platform::of_this_system())?;
//!
//! // A layout that nd-release can read, in a directory that only root can write to.
//! let blobs = staging.join("blobs/sha256");
//! fs::create_dir_all(&blobs)?;
//! fs::write(staging.join("oci-layout"), r#"{"imageLayoutVersion":"1.0.0"}"#)?;
//! let mut files = Vec::new();
//! for artifact in selection.components().values() {
//!     let mut options = File::options();
//!     let file = options.read(true).write(true).create(true).open(blobs.join(artifact.digest.hex()))?;
//!     files.push((artifact, file));
//! }
//! let archives: Vec<_> = files
//!     .iter()
//!     .map(|(artifact, file)| Archive { digest: artifact.digest, size: artifact.size, file })
//!     .collect();
//! downloader.archives(&archives, found.source, &mut observer)?;
//! // Store::install(&release, &selection, &Layout::open(staging)?) hashes all of it again.
//! # Ok(()) }
//! ```

#![cfg(target_os = "linux")]
#![deny(unsafe_code)]

mod auth;
mod cause;
pub mod child;
pub mod client;
mod config;
mod http;
mod names;
mod parent;
mod protocol;
mod sandbox;

pub use cause::{Cause, Certificate};
pub use client::Archive;
pub use config::{Config, ConfigError, Settings, Source};
pub use http::NoAuthorities;
pub use names::{BadName, Host, Proxy, Reference, Repository};
pub use parent::{Downloader, Error, Event, Failure, Found, Reason};
pub use sandbox::User;
