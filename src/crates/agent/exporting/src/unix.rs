// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

/// The database of the names of services.
pub(crate) fn services_file() -> std::path::PathBuf {
    "/etc/services".into()
}
