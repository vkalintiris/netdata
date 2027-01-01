// SPDX-License-Identifier: GPL-3.0-or-later
//! The event log for a program beside the daemon that has the fields of a line already, and no [`crate::Logger`]:
//! `systemd-cat-native --log-as-netdata`.

use std::io;

use super::calls::Publisher;
use super::service::publisher;
use crate::events::Event;

/// An open way to the event log as the publisher `Netdata`.
pub struct EventLog(Publisher);

impl EventLog {
    /// Fails, with what to do about it, when Windows does not know the publisher.
    pub fn open() -> io::Result<Self> {
        publisher().map(Self).map_err(io::Error::other)
    }

    /// Writes one line, given as fields under their names in the journal (`MESSAGE`, `PRIORITY`, `ND_ALERT_NAME`,
    /// ...). Names that are no field of Netdata are skipped. Fails when no channel takes events.
    pub fn write<'a>(
        &self,
        fields: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> io::Result<()> {
        self.0
            .write(&Event::of_journal_fields(fields, nd_base::now_us()))
    }
}
