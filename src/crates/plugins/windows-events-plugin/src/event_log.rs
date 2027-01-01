// SPDX-License-Identifier: GPL-3.0-or-later
//! What is asked of the event log of Windows.

use std::{fmt, io};

use logs_query::Direction;

/// The event log. A call takes microseconds to milliseconds, [`EventLog::account`] excepted.
pub trait EventLog: Send + Sync + 'static {
    /// An event, as long as its texts may be asked for.
    type Handle;
    /// A publisher that was found.
    type Publisher;
    type Reader: Reader<Handle = Self::Handle>;

    /// The names of all channels, most of which are empty.
    fn channels(&self) -> io::Result<Vec<String>>;
    fn config(&self, channel: &str) -> io::Result<ChannelConfig>;
    fn size(&self, channel: &str) -> io::Result<Size>;
    /// Starts to read the events of a channel that an XPath selects.
    fn read(&self, channel: &str, xpath: &str, direction: Direction) -> io::Result<Self::Reader>;

    /// It fails for a program that is not installed here.
    fn publisher(&self, name: &str) -> io::Result<Self::Publisher>;
    fn names(&self, publisher: &Self::Publisher) -> Names;
    /// What the system calls a number of an event.
    fn name(
        &self,
        publisher: Option<&Self::Publisher>,
        event: &Self::Handle,
        kind: NameKind,
    ) -> Option<String>;
    /// The event as XML, with its message when the publisher is given.
    fn xml(&self, publisher: Option<&Self::Publisher>, event: &Self::Handle) -> io::Result<String>;
    /// It needs the publisher: without one Windows takes the id of the event for the number of an error of its own.
    fn message(&self, publisher: &Self::Publisher, event: &Self::Handle) -> io::Result<String>;

    /// The id of a user as `S-1-5-18`, from its bytes.
    fn sid_text(&self, sid: &[u8]) -> Option<String>;
    /// The name of a user. It may ask another machine, and take very long.
    fn account(&self, sid: &[u8]) -> Option<Account>;
}

/// The events that a question found, one after the other.
pub trait Reader {
    type Handle;

    /// Makes the event with this position the next one; the first has zero. False when there are fewer.
    fn go_to(&mut self, position: u64) -> io::Result<bool>;

    /// Writes the next event into `event`. `None` is the end. It waits only for a moment: after
    /// [`io::ErrorKind::TimedOut`] it can be called again.
    fn next(&mut self, event: &mut Event) -> io::Result<Option<Self::Handle>>;
}

/// The values that the system gives to every event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// Microseconds since 1970.
    pub time_usec: u64,
    /// Empty for none.
    pub channel: String,
    pub computer: String,
    pub provider: String,
    pub provider_id: Option<Guid>,
    /// The bytes of a SID; empty for none.
    pub user: Vec<u8>,
    pub record: u64,
    pub id: u16,
    pub qualifiers: u16,
    pub version: u8,
    pub level: u8,
    pub task: u16,
    pub opcode: u8,
    pub keywords: u64,
    pub process: u32,
    pub thread: u32,
    pub activity: Option<Guid>,
    pub related_activity: Option<Guid>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, node @ ..] = self.3;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{a:02x}{b:02x}-",
            self.0, self.1, self.2
        )?;
        node.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// Only Windows makes them.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChannelType {
    Admin,
    Operational,
    Analytic,
    Debug,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default)]
pub struct ChannelConfig {
    pub channel_type: ChannelType,
    /// It can be read with the interface of before Vista too.
    pub is_classic: bool,
    pub is_enabled: bool,
    /// Who made the channel. Empty for most that are classic.
    pub owner: String,
    /// Old events are not overwritten.
    pub keeps_old: bool,
    /// A full log is put aside, and a new one begins.
    pub is_archived: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Size {
    pub bytes: u64,
    pub events: u64,
}

/// The names that a publisher has for its numbers, in its order.
#[derive(Clone, Debug, Default)]
pub struct Names {
    pub levels: Vec<(u64, String)>,
    pub tasks: Vec<(u64, String)>,
    pub opcodes: Vec<(u64, String)>,
    /// Each is a bit, or some.
    pub keywords: Vec<(u64, String)>,
    /// It has files with texts.
    pub has_files: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NameKind {
    Level,
    Task,
    Opcode,
    Keywords,
}

/// A user, a group or a service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub domain: String,
    pub name: String,
}
