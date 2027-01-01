// SPDX-License-Identifier: GPL-3.0-or-later
//! What Linux and FreeBSD answer alike.

use std::path::PathBuf;

use nd_text::fields::FieldOptions;

use crate::table::VISIBLE;

/// How the columns are shown with what the kernel measures on a socket.
pub const MEASURED: FieldOptions = VISIBLE;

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
