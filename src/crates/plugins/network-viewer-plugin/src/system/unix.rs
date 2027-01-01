// SPDX-License-Identifier: GPL-3.0-or-later
//! What Linux, FreeBSD and macOS answer alike.

use std::path::PathBuf;

use nd_text::fields::FieldOptions;

use crate::table::{HIDDEN, VISIBLE};

/// Whether the kernel tells what it measured on a TCP connection: round trips and retransmissions. macOS does not.
pub const TCP_MEASURED: bool = !cfg!(target_os = "macos");

/// How the columns with these numbers are shown.
pub const MEASURED: FieldOptions = if TCP_MEASURED { VISIBLE } else { HIDDEN };

/// How the columns of the queues of a socket are shown.
pub const QUEUED: FieldOptions = VISIBLE;

pub const MORE_GROUPS: &[(&str, &str)] = &[];

/// The file with the names of the ports.
pub fn services_file() -> PathBuf {
    "/etc/services".into()
}

pub fn host_name() -> Option<Vec<u8>> {
    Some(nix::unistd::gethostname().ok()?.into_encoded_bytes())
}

/// The number of a user as topologies show it.
pub fn shown_uid(uid: Option<u32>) -> Option<u32> {
    uid
}
