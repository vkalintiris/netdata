// SPDX-License-Identifier: GPL-3.0-or-later
//! The registry: who visits which agents. It serves `/api/v1/registry`, in [`super::web`].
//!
//! - Needs: `[registry]`, and its directory, which the user of the daemon must be able to write.
//! - Gives: [`Registry`], for the web server and the charts of the daemon.
//! - Start: any time before the web server. Stop: none, as each change is on disk when it is answered.

use std::sync::Arc;

use nd_registry::Registry;

use crate::settings::Settings;

pub async fn start(settings: &Settings) -> Arc<Registry> {
    let config = settings.registry();
    let opened = tokio::task::spawn_blocking(move || Registry::open(config));
    match opened.await {
        Ok(registry) => Arc::new(registry),
        Err(_) => nd_log::fatal!("the registry panicked"),
    }
}
