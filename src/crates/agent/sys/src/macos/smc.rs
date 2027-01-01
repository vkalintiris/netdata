// SPDX-License-Identifier: GPL-3.0-or-later
//! The system management controller, which has sensors and much else, each under a key of four letters. The driver
//! `AppleSMC` answers any user. Its calls have no documentation; those here are the ones that all programs about sensors use.

use std::ffi::c_void;
use std::mem::offset_of;
use std::{fmt, io};

use objc2_io_kit as sys;

use super::iokit::{self, Entry, check};

/// The names of the entry that answers: on Apple Silicon, and on some models.
const ENDPOINTS: [&str; 2] = ["AppleSMCKeysEndpoint", "AppleSMC"];

/// The one call of the driver, and what it is asked for.
const SELECTOR: u32 = 2;
const READ_VALUE: u8 = 5;
const KEY_AT: u8 = 8;
const DESCRIBE_KEY: u8 = 9;

const KEY_COUNT: Key = Key(*b"#KEY");
/// A limit for a count that makes no sense. An M2 has 1,800.
const KEYS_MAX: u32 = 8192;
const VALUE_SIZE: usize = 32;

/// Question and answer.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Message {
    key: u32,
    /// Versions and limits, which nobody asks for here.
    unused: [u32; 6],
    format: Format,
    result: u8,
    status: u8,
    command: u8,
    index: u32,
    value: [u8; VALUE_SIZE],
}
const _: () = assert!(
    size_of::<Message>() == 80
        && offset_of!(Message, format) == 28
        && offset_of!(Message, result) == 40
        && offset_of!(Message, command) == 42
        && offset_of!(Message, index) == 44
        && offset_of!(Message, value) == 48
);

/// What a key holds.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Format {
    size: u32,
    kind: u32,
    attributes: u8,
}

/// The name of a value, such as `Tp01`. Upper and lower case differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key(pub [u8; 4]);

impl Key {
    /// Printable names only.
    fn of(number: u32) -> Option<Self> {
        let letters = number.to_be_bytes();
        let is_printable = |letter: &u8| matches!(letter, b' '..=b'~');
        letters.iter().all(is_printable).then_some(Self(letters))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.0))
    }
}

/// A connection to the controller. It is closed when it is dropped.
pub struct Smc {
    connection: sys::io_connect_t,
}

impl Drop for Smc {
    fn drop(&mut self) {
        sys::IOServiceClose(self.connection);
    }
}

fn endpoint() -> io::Result<Option<Entry>> {
    let is_it = |entry: &Entry| {
        let name = entry.name();
        name.is_some_and(|name| ENDPOINTS.contains(&name.as_str()))
    };
    Ok(iokit::services(c"AppleSMC")?.into_iter().find(is_it))
}

impl Smc {
    /// Whether this machine has one. A virtual machine has none.
    pub fn exists() -> bool {
        matches!(endpoint(), Ok(Some(_)))
    }

    pub fn open() -> io::Result<Self> {
        let missing = || io::Error::new(io::ErrorKind::NotFound, "this machine has no SMC");
        let endpoint = endpoint()?.ok_or_else(missing)?;
        let mut connection = 0;
        #[allow(deprecated, reason = "the other way is a further dependency")]
        // SAFETY: it only reads a variable of the library
        let task = unsafe { libc::mach_task_self() };
        // SAFETY: the entry is a service, and there is a place for the handle
        check(unsafe { sys::IOServiceOpen(endpoint.object(), task, 0, &raw mut connection) })?;
        Ok(Self { connection })
    }

    fn call(&self, question: &Message) -> Option<Message> {
        let mut answer = Message::default();
        let mut size = size_of::<Message>();
        // SAFETY: both have the size that is told, and any bytes are a valid message
        let result = unsafe {
            sys::IOConnectCallStructMethod(
                self.connection,
                SELECTOR,
                (&raw const *question).cast::<c_void>(),
                size_of::<Message>(),
                (&raw mut answer).cast::<c_void>(),
                &raw mut size,
            )
        };
        (result == sys::kIOReturnSuccess && answer.result == 0).then_some(answer)
    }

    /// The keys that `wanted` takes, with their formats. It asks for each key that there is, which takes 30 ms.
    pub fn keys(&self, wanted: impl Fn(Key) -> bool) -> io::Result<Vec<(Key, Format)>> {
        let count = self
            .describe(KEY_COUNT)
            .and_then(|format| self.read(KEY_COUNT, format))
            .and_then(|value| value.bytes().first_chunk().copied())
            .ok_or_else(|| io::Error::other("the SMC does not tell its keys"))?;
        let count = u32::from_be_bytes(count).min(KEYS_MAX);
        let key_at = |index| {
            let question = Message {
                command: KEY_AT,
                index,
                ..Message::default()
            };
            let key = Key::of(self.call(&question)?.key)?;
            wanted(key)
                .then(|| Some((key, self.describe(key)?)))
                .flatten()
        };
        Ok((0..count).filter_map(key_at).collect())
    }

    fn describe(&self, key: Key) -> Option<Format> {
        let question = Message {
            key: u32::from_be_bytes(key.0),
            command: DESCRIBE_KEY,
            ..Message::default()
        };
        Some(self.call(&question)?.format)
    }

    pub fn read(&self, key: Key, format: Format) -> Option<Raw> {
        let question = Message {
            key: u32::from_be_bytes(key.0),
            format,
            command: READ_VALUE,
            ..Message::default()
        };
        Raw::new(
            format.kind.to_be_bytes(),
            format.size,
            self.call(&question)?.value,
        )
    }

    /// The value of a key that holds a number.
    pub fn number(&self, key: Key, format: Format) -> Option<f64> {
        self.read(key, format)?.number()
    }
}

/// A value as the controller has it.
#[derive(Clone, Copy, Debug)]
pub struct Raw {
    kind: [u8; 4],
    size: usize,
    value: [u8; VALUE_SIZE],
}

impl Raw {
    fn new(kind: [u8; 4], size: u32, value: [u8; VALUE_SIZE]) -> Option<Self> {
        let size = usize::try_from(size).ok()?;
        (size <= VALUE_SIZE).then_some(Self { kind, size, value })
    }

    fn bytes(&self) -> &[u8] {
        self.value.get(..self.size).unwrap_or_default()
    }

    /// `None` when it is none, or has a format that is not known.
    pub fn number(&self) -> Option<f64> {
        let bytes = self.bytes();
        let number = match &self.kind {
            b"flt " => f32::from_le_bytes(*bytes.first_chunk()?).into(),
            b"ioft" => i64::from_le_bytes(*bytes.first_chunk()?) as f64 / 65536.0,
            b"ui8 " => (*bytes.first()?).into(),
            b"ui16" => u16::from_be_bytes(*bytes.first_chunk()?).into(),
            b"ui32" => u32::from_be_bytes(*bytes.first_chunk()?).into(),
            b"si8 " => bytes.first()?.cast_signed().into(),
            b"si16" => i16::from_be_bytes(*bytes.first_chunk()?).into(),
            b"si32" => i32::from_be_bytes(*bytes.first_chunk()?).into(),
            // fixed point: the last letter is the number of bits after the point, in hex
            [b'f', b'p', _, bits] => {
                f64::from(u16::from_be_bytes(*bytes.first_chunk()?)) / after_point(*bits)?
            }
            [b's', b'p', _, bits] => {
                f64::from(i16::from_be_bytes(*bytes.first_chunk()?)) / after_point(*bits)?
            }
            _ => return None,
        };
        number.is_finite().then_some(number)
    }
}

fn after_point(bits: u8) -> Option<f64> {
    let bits = char::from(bits).to_digit(16)?;
    Some(f64::from(1_u32 << bits))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(kind: &[u8; 4], bytes: &[u8]) -> Option<f64> {
        let mut value = [0; VALUE_SIZE];
        value[..bytes.len()].copy_from_slice(bytes);
        Raw::new(*kind, bytes.len().try_into().unwrap(), value)?.number()
    }

    #[test]
    fn numbers_have_many_formats() {
        assert_eq!(number(b"flt ", &48.5_f32.to_le_bytes()), Some(48.5));
        assert_eq!(number(b"flt ", &f32::NAN.to_le_bytes()), None);
        assert_eq!(number(b"flt ", &[0, 0]), None);
        let fixed = |value: i64| number(b"ioft", &value.to_le_bytes());
        assert_eq!(fixed(3 << 15), Some(1.5));
        assert_eq!(fixed(-(3 << 15)), Some(-1.5));
        assert_eq!(number(b"ui8 ", &[200]), Some(200.0));
        assert_eq!(number(b"si8 ", &[200]), Some(-56.0));
        assert_eq!(number(b"ui16", &[1, 0]), Some(256.0));
        assert_eq!(number(b"si16", &[0xff, 0xfe]), Some(-2.0));
        assert_eq!(number(b"ui32", &[0, 1, 0, 0]), Some(65536.0));
        assert_eq!(number(b"si32", &[0xff; 4]), Some(-1.0));
        assert_eq!(number(b"sp78", &[0xe7, 0x80]), Some(-24.5));
        assert_eq!(number(b"fpe2", &[0x12, 0x34]), Some(1165.0));
        assert_eq!(number(b"ch8*", b"text"), None);
        assert_eq!(number(b"spxx", &[1, 1]), None);
        assert!(Raw::new(*b"flt ", 33, [0; 32]).is_none());
    }

    #[test]
    fn keys_are_printable() {
        let key = |letters: &[u8; 4]| Key::of(u32::from_be_bytes(*letters));
        assert_eq!(key(b"Tp01").unwrap().to_string(), "Tp01");
        assert_eq!(key(b"T\0\0\0"), None);
    }
}
