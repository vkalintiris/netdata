// SPDX-License-Identifier: GPL-3.0-or-later
//! `[host labels]`.

use super::Settings;

const SECTION: &str = "host labels";

/// The labels of the file as it is now.
pub fn reload(settings: &Settings) -> Vec<(String, String)> {
    let config = &settings.config;
    settings.files.reload_section(config, SECTION);
    config.read_section(SECTION)
}
