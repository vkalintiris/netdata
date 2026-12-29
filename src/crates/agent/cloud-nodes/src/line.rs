// SPDX-License-Identifier: GPL-3.0-or-later
//! The connection to Cloud, as far as this crate uses it. Tests have one that remembers what was sent.

use nd_cloud::proto::Topic;
use nd_cloud::{Cloud, Link, Outbound, SendError};

pub(crate) trait Line: Send + Sync + 'static {
    fn link(&self) -> Link;
    /// Online, and Cloud may see the data of the nodes (`[cloud] scope`).
    fn takes_data(&self) -> bool;
    /// Older Clouds do not know the list of functions.
    fn takes_manifests(&self) -> bool;
    /// Much waits to be sent.
    fn is_backed_up(&self) -> bool;
    fn proxy_label(&self) -> &'static str;
    /// Never waits.
    fn send(&self, message: Outbound<'_>) -> Result<(), SendError>;
}

impl Line for Cloud {
    fn link(&self) -> Link {
        *Cloud::link(self).borrow()
    }
    fn takes_data(&self) -> bool {
        self.online_for_data()
    }
    fn takes_manifests(&self) -> bool {
        self.has_topic(Topic::NodeInstanceManifest)
    }
    fn is_backed_up(&self) -> bool {
        Cloud::is_backed_up(self)
    }
    fn proxy_label(&self) -> &'static str {
        Cloud::proxy_label(self)
    }
    fn send(&self, message: Outbound<'_>) -> Result<(), SendError> {
        Cloud::send(self, message)
    }
}
