// SPDX-License-Identifier: GPL-3.0-or-later
use std::{ffi::OsString, path::PathBuf, sync::Arc};

use crate::{Options, Setup, modules::Shared};

/// What the modules need, on this host. `virtualization` is its label `_virtualization`; empty when it has none.
pub fn setup(
    options: Arc<dyn Options>,
    host_prefix: PathBuf,
    update_every: u32,
    virtualization: String,
    child_environment: Arc<[(String, OsString)]>,
) -> Arc<Setup> {
    Setup::new(
        options,
        host_prefix,
        update_every,
        child_environment,
        Shared::of_this_host(virtualization),
        Arc::default(),
    )
}
