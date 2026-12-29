// SPDX-License-Identifier: GPL-3.0-or-later
//! The supervision of external plugins (C: `plugins.d`): which files are plugins, their options, when one is started
//! again and when it is given up.
//!
//! The daemon gives a [`Handler`] that reads what a plugin prints and tells how the connection went.

mod discovery;
mod lines;
mod policy;
mod supervisor;

pub use lines::{Lines, LinesEnd};
pub use policy::{End, GiveUp, Report};
pub use supervisor::{Handler, Plugin, Settings, Supervisor};

/// The options of netdata.conf that concern plugins. The daemon implements it with its configuration; each call
/// passes the default, so that the configuration can show the option as C does.
pub trait PluginConfig: Send + Sync + 'static {
    /// Whether netdata.conf has this option.
    fn exists(&self, section: &str, name: &str) -> bool;
    fn boolean(&self, section: &str, name: &str, default: bool) -> bool;
    fn seconds(&self, section: &str, name: &str, default: u32) -> u32;
    fn text(&self, section: &str, name: &str, default: &str) -> String;
}

/// The section with one switch per plugin.
pub(crate) const PLUGINS: &str = "plugins";
