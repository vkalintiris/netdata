// SPDX-License-Identifier: GPL-3.0-or-later
//! What `logind` announces on the system bus of D-Bus: that the machine goes down, or sleeps.
//!
//! The daemon stops at the announcement, before systemd stops anything. After a SIGTERM the bus can be gone already, and then
//! nobody would know why. Only the little of D-Bus that this takes is here: one connection, three calls, and signals.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use nd_status_file::ExitReason;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(10);
const LOGIND: &str = "org.freedesktop.login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SHUTDOWN: &str = "PrepareForShutdown";
const SLEEP: &str = "PrepareForSleep";
/// What is expected here has some hundred bytes.
const MAX_MESSAGE: usize = 1 << 20;

const CALL: u8 = 1;
const REPLY: u8 = 2;
const SIGNAL: u8 = 4;

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

/// The socket of the system bus. `None` when the address is not one of a file.
fn socket(address: Option<OsString>) -> Option<PathBuf> {
    let Some(address) = address else {
        return Some("/run/dbus/system_bus_socket".into());
    };
    let address = address.into_string().ok()?;
    let mut addresses = address.split(';');
    addresses.find_map(|address| {
        let mut pairs = address.strip_prefix("unix:")?.split(',');
        pairs.find_map(|pair| pair.strip_prefix("path=").map(PathBuf::from))
    })
}

/// Writes values as D-Bus lays them out, little endian.
#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }

    fn number(&mut self, value: usize) {
        self.align(4);
        let value = u32::try_from(value).unwrap_or(u32::MAX);
        self.0.extend(value.to_le_bytes());
    }

    fn text(&mut self, text: &str) {
        self.number(text.len());
        self.0.extend(text.as_bytes());
        self.0.push(0);
    }

    fn field(&mut self, code: u8, kind: u8, text: &str) {
        self.align(8);
        self.0.extend([code, 1, kind, 0]);
        if kind == b'g' {
            self.0.push(u8::try_from(text.len()).unwrap_or(0));
            self.0.extend(text.as_bytes());
            self.0.push(0);
        } else {
            self.text(text);
        }
    }
}

/// A call of the bus itself, with a text as its argument or without one.
fn call(serial: u32, member: &str, argument: Option<&str>) -> Vec<u8> {
    let mut body = Writer::default();
    let mut fields = Writer::default();
    fields.field(1, b'o', "/org/freedesktop/DBus");
    fields.field(2, b's', "org.freedesktop.DBus");
    fields.field(3, b's', member);
    fields.field(6, b's', "org.freedesktop.DBus");
    if let Some(argument) = argument {
        fields.field(8, b'g', "s");
        body.text(argument);
    }
    let mut message = Writer(vec![b'l', CALL, 0, 1]);
    message.number(body.0.len());
    message.0.extend(serial.to_le_bytes());
    message.number(fields.0.len());
    // the fields begin at a multiple of 8, so their own alignment holds
    message.0.extend(fields.0);
    message.align(8);
    message.0.extend(body.0);
    message.0
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let taken = self.data.get(self.at..end)?;
        self.at = end;
        Some(taken)
    }

    fn align(&mut self, to: usize) {
        self.at = self.at.next_multiple_of(to);
    }

    fn number(&mut self) -> Option<u32> {
        self.align(4);
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn text(&mut self) -> Option<String> {
        let length = usize::try_from(self.number()?).ok()?;
        let text = std::str::from_utf8(self.take(length)?).ok()?.to_owned();
        self.take(1)?;
        Some(text)
    }
}

#[derive(Debug, Default, PartialEq)]
struct Message {
    kind: u8,
    reply_to: u32,
    interface: String,
    member: String,
    sender: String,
    body: Vec<u8>,
}

impl Message {
    fn parse_fields(&mut self, fields: &[u8]) -> Option<()> {
        let mut reader = Reader {
            data: fields,
            at: 0,
        };
        loop {
            reader.align(8);
            if reader.at >= fields.len() {
                return Some(());
            }
            // the code, and the type as a signature of one letter
            let &[code, _, kind, _] = reader.take(4)? else {
                return None;
            };
            match (code, kind) {
                (_, b'g') => {
                    let &[length] = reader.take(1)? else {
                        return None;
                    };
                    reader.take(usize::from(length) + 1)?;
                }
                (5, b'u') => self.reply_to = reader.number()?,
                (_, b'u') => drop(reader.number()?),
                (2, b's') => self.interface = reader.text()?,
                (3, b's') => self.member = reader.text()?,
                (7, b's') => self.sender = reader.text()?,
                (_, b's' | b'o') => drop(reader.text()?),
                _ => return None,
            }
        }
    }

    /// The argument of the signals of `logind`.
    fn flag(&self) -> Option<bool> {
        let mut body = Reader {
            data: &self.body,
            at: 0,
        };
        Some(body.number()? != 0)
    }

    fn text(&self) -> Option<String> {
        let mut body = Reader {
            data: &self.body,
            at: 0,
        };
        body.text()
    }
}

struct Bus {
    stream: UnixStream,
    serial: u32,
}

impl Bus {
    async fn connect(path: PathBuf) -> io::Result<Self> {
        let mut stream = UnixStream::connect(path).await?;
        // the user as text, in hexadecimal digits
        let uid = nix::unistd::Uid::effective().to_string();
        let uid: String = uid.bytes().map(|digit| format!("{digit:02x}")).collect();
        stream
            .write_all(format!("\0AUTH EXTERNAL {uid}\r\n").as_bytes())
            .await?;
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n") {
            answer.push(stream.read_u8().await?);
            if answer.len() > 1024 {
                return Err(bad("the answer to the login is too long"));
            }
        }
        if !answer.starts_with(b"OK ") {
            return Err(bad("the login is refused"));
        }
        stream.write_all(b"BEGIN\r\n").await?;
        Ok(Self { stream, serial: 0 })
    }

    async fn call(&mut self, member: &str, argument: Option<&str>) -> io::Result<u32> {
        self.serial += 1;
        let message = call(self.serial, member, argument);
        self.stream.write_all(&message).await?;
        Ok(self.serial)
    }

    async fn listen(path: PathBuf) -> io::Result<Self> {
        let mut bus = Self::connect(path).await?;
        bus.call("Hello", None).await?;
        for member in [SHUTDOWN, SLEEP] {
            let rule =
                format!("type='signal',sender='{LOGIND}',interface='{MANAGER}',member='{member}'");
            bus.call("AddMatch", Some(&rule)).await?;
        }
        Ok(bus)
    }

    async fn next(&mut self) -> io::Result<Message> {
        let mut head = [0; 16];
        self.stream.read_exact(&mut head).await?;
        let [b'l', kind, ..] = head else {
            return Err(bad("a message is not little endian"));
        };
        let mut numbers = Reader { data: &head, at: 4 };
        let (body, _, fields) = (numbers.number(), numbers.number(), numbers.number());
        let size = |number: Option<u32>| number.and_then(|n| usize::try_from(n).ok());
        let (Some(body), Some(fields)) = (size(body), size(fields)) else {
            return Err(bad("a message has no size"));
        };
        if body > MAX_MESSAGE || fields > MAX_MESSAGE {
            return Err(bad("a message is too large"));
        }
        let mut rest = vec![0; fields.next_multiple_of(8) + body];
        self.stream.read_exact(&mut rest).await?;
        let mut message = Message {
            kind,
            body: rest.split_off(fields.next_multiple_of(8)),
            ..Message::default()
        };
        rest.truncate(fields);
        match message.parse_fields(&rest) {
            Some(()) => Ok(message),
            None => Err(bad("a message cannot be read")),
        }
    }
}

/// An announcement that waits for the answer who `logind` is.
struct Heard {
    question: u32,
    message: Message,
}

/// Tells what a message announces. True when the machine goes down.
fn announce(message: &Message) -> bool {
    let Some(begins) = message.flag() else {
        return false;
    };
    let announced = &message.member;
    if announced == SLEEP {
        let what = if begins {
            "true (suspending)"
        } else {
            "false (resuming)"
        };
        tracing::info!(
            priority = "notice",
            "SYSTEMD DBUS: Received {SLEEP} signal: suspend={what}"
        );
        return false;
    }
    tracing::info!(
        priority = "notice",
        "SYSTEMD DBUS: Received {SHUTDOWN} signal: shutdown={begins}"
    );
    begins
}

async fn watch(bus: &mut Bus, exits: &UnboundedSender<ExitReason>) -> io::Result<()> {
    let mut heard: Vec<Heard> = Vec::new();
    loop {
        let message = bus.next().await?;
        if message.kind == SIGNAL
            && message.interface == MANAGER
            && [SHUTDOWN, SLEEP].contains(&message.member.as_str())
        {
            // every user can send this to us alone, past the rules above: only the owner of the name is believed
            let question = bus.call("GetNameOwner", Some(LOGIND)).await?;
            heard.push(Heard { question, message });
        } else if message.kind == REPLY
            && let Some(at) = heard.iter().position(|h| h.question == message.reply_to)
        {
            let heard = heard.remove(at);
            if message
                .text()
                .is_some_and(|owner| owner == heard.message.sender)
                && announce(&heard.message)
            {
                // nobody listens when it stops already
                let _ = exits.send(ExitReason::SYSTEM_SHUTDOWN);
            }
        }
    }
}

/// Listens until the bus is gone, which is usual without systemd.
pub async fn run(exits: UnboundedSender<ExitReason>) {
    let Some(path) = socket(std::env::var_os("DBUS_SYSTEM_BUS_ADDRESS")) else {
        tracing::error!("SYSTEMD DBUS: the address of the system bus is not a socket file");
        return;
    };
    let connected = timeout(PATIENCE, Bus::listen(path)).await;
    let mut bus = match connected.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())) {
        Ok(bus) => bus,
        Err(e) => {
            tracing::info!("SYSTEMD DBUS: Failed to connect to system bus: {e}");
            return;
        }
    };
    if let Err(e) = watch(&mut bus, &exits).await {
        tracing::info!("SYSTEMD DBUS: the system bus is gone: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_of_the_bus_is_that_of_the_environment() {
        for (address, path) in [
            (None, Some("/run/dbus/system_bus_socket")),
            (Some("unix:path=/a/b"), Some("/a/b")),
            (Some("tcp:host=x;unix:guid=1,path=/c"), Some("/c")),
            (Some("unix:abstract=/d"), None),
        ] {
            let found = socket(address.map(OsString::from));
            assert_eq!(found, path.map(PathBuf::from), "{address:?}");
        }
    }

    #[test]
    fn a_call_is_laid_out_as_the_specification_says() {
        let message = call(2, "AddMatch", Some("type='signal'"));
        assert_eq!(message.get(..4), Some(&[b'l', 1, 0, 1][..]));
        // the size of the body: a number, 13 letters and a zero
        assert_eq!(message.get(4..8), Some(&[18, 0, 0, 0][..]));
        assert_eq!(message.get(8..12), Some(&[2, 0, 0, 0][..]));
        let body = message.len() - 18;
        assert_eq!(body % 8, 0);
        assert_eq!(message.get(body..body + 4), Some(&[13, 0, 0, 0][..]));
        // every field can be read back, and what is cut is refused
        let fields = message.get(16..body).unwrap();
        let mut read = Message::default();
        assert_eq!(read.parse_fields(fields), Some(()));
        assert_eq!(read.interface, "org.freedesktop.DBus");
        assert_eq!(read.member, "AddMatch");
        assert_eq!(read.parse_fields(fields.get(..20).unwrap()), None);
    }
}
