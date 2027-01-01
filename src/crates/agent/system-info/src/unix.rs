// SPDX-License-Identifier: GPL-3.0-or-later
//! What is done in its own way on Unix.

pub(crate) mod guid;
mod script;
pub(crate) mod timezone;

/// Only the file of the installer tells it.
pub(crate) const INSTALL_TYPE: Option<&str> = None;
