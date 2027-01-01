// SPDX-License-Identifier: GPL-3.0-or-later
//! The event log of this machine, by the calls of `wevtapi.dll`.
//!
//! All `unsafe` code of the program is here. Two kinds of it come again and again. A call gets handles that are open as long
//! as their [`Handle`] lives, and buffers together with their sizes. And what a call wrote is read as a [`Value`], whose
//! type says which member is set; what it points to lies in the same buffer.

// the names of Windows
#![allow(non_upper_case_globals)]

use std::{io, ptr, slice, vec};

use logs_query::Direction;
use nd_sys::windows::{Sid, account_of, enable_security_privilege};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_EVT_MAX_INSERTS_REACHED, ERROR_EVT_UNRESOLVED_PARAMETER_INSERT,
            ERROR_EVT_UNRESOLVED_VALUE_INSERT, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS,
            ERROR_NOT_FOUND, ERROR_TIMEOUT, WAIT_TIMEOUT,
        },
        System::EventLog::*,
    },
    core::BOOL,
};

use crate::event_log::{
    Account, ChannelConfig, ChannelType, Event, EventLog, Guid, NameKind, Names, Reader, Size,
};

/// How long the next events may take before others get a chance to stop the reading.
const WAIT_MS: u32 = 250;
/// Events to ask for at once. The first time it is one, as often nobody wants a second.
const MOST_AT_ONCE: usize = 500;
/// After so many events that Windows cannot read itself, the channel is given up.
const MOST_BROKEN: usize = 10;

pub fn open() -> io::Result<WindowsLog> {
    if let Err(error) = enable_security_privilege() {
        tracing::warn!("the channel Security may be missing, as its privilege is refused: {error}");
    }
    // it fails where the service cannot be used at all
    Handle::new(|| {
        // SAFETY: it has no parameters besides numbers
        unsafe { EvtOpenChannelEnum(0, 0) }
    })?;
    Ok(WindowsLog)
}

pub struct WindowsLog;

/// Anything that `EvtClose` closes.
pub struct Handle(EVT_HANDLE);

impl Handle {
    fn new(open: impl FnOnce() -> EVT_HANDLE) -> io::Result<Self> {
        match open() {
            0 => Err(io::Error::last_os_error()),
            handle => Ok(Self(handle)),
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open, and nobody else has it
        unsafe { EvtClose(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn done(result: BOOL) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn is(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code.cast_signed())
}

/// Calls with a buffer, and once more with a larger one when it was too small. `call` gets the buffer, its length, and
/// where to write how much is needed or used. That counts pieces of `unit` bytes, and is what comes back.
fn fill<T: Copy + Default>(
    buffer: &mut Vec<T>,
    unit: usize,
    call: impl Fn(*mut T, u32, *mut u32) -> BOOL,
) -> io::Result<usize> {
    let mut used = 0;
    for _ in 0..3 {
        let length = buffer.len() * size_of::<T>() / unit;
        let result = done(call(
            buffer.as_mut_ptr(),
            u32::try_from(length).unwrap_or(u32::MAX),
            &raw mut used,
        ));
        match result {
            // also where another error says that a part of a text is missing
            Err(error) if is(&error, ERROR_INSUFFICIENT_BUFFER) || used as usize > length => {
                let needed = (used as usize * unit).div_ceil(size_of::<T>());
                buffer.resize(needed.max(buffer.len() + 1), T::default());
            }
            result => return result.map(|()| used as usize),
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

/// A value in a buffer that a call filled.
#[derive(Clone, Copy)]
struct Value<'a>(&'a EVT_VARIANT);

impl Value<'_> {
    fn is(self, kind: EVT_VARIANT_TYPE) -> bool {
        self.0.Type == kind.cast_unsigned()
    }

    /// Any number that has no sign; zero when it is none.
    fn number(self) -> u64 {
        let value = &self.0.Anonymous;
        // SAFETY: the type says which member is set
        unsafe {
            match self.0.Type.cast_signed() {
                EvtVarTypeByte => value.ByteVal.into(),
                EvtVarTypeUInt16 => value.UInt16Val.into(),
                EvtVarTypeUInt32 | EvtVarTypeHexInt32 => value.UInt32Val.into(),
                EvtVarTypeUInt64 | EvtVarTypeHexInt64 | EvtVarTypeFileTime => value.UInt64Val,
                _ => 0,
            }
        }
    }

    fn is_true(self) -> bool {
        // SAFETY: the type says which member is set
        self.is(EvtVarTypeBoolean) && unsafe { self.0.Anonymous.BooleanVal } != 0
    }

    /// Writes a text over another; nothing when it is none.
    fn text_into(self, out: &mut String) {
        out.clear();
        if self.is(EvtVarTypeString) {
            // SAFETY: the type says which member is set
            let text = unsafe { self.0.Anonymous.StringVal };
            // SAFETY: it is null or a text in the buffer, which ends in zero
            let units = unsafe { until_zero(text) };
            let characters = char::decode_utf16(units.iter().copied());
            out.extend(characters.map(|one| one.unwrap_or(char::REPLACEMENT_CHARACTER)));
        }
    }

    fn text(self) -> String {
        let mut out = String::new();
        self.text_into(&mut out);
        out
    }

    /// `None` also for one that is all zeros.
    fn guid(self) -> Option<Guid> {
        if !self.is(EvtVarTypeGuid) {
            return None;
        }
        // SAFETY: the type says which member is set, and it is null or points into the buffer
        let guid = unsafe { self.0.Anonymous.GuidVal.as_ref() }?;
        let guid = Guid(guid.data1, guid.data2, guid.data3, guid.data4);
        (guid != Guid(0, 0, 0, [0; 8])).then_some(guid)
    }

    fn sid(self) -> Option<Sid> {
        if !self.is(EvtVarTypeSid) {
            return None;
        }
        // SAFETY: the type says which member is set, and it is null or an id in the buffer
        unsafe { Sid::from_pointer(self.0.Anonymous.SidVal) }
    }

    /// The handle of a list, which the caller has to close.
    fn handle(self) -> Option<Handle> {
        if !self.is(EvtVarTypeEvtHandle) {
            return None;
        }
        // SAFETY: the type says which member is set
        let handle = unsafe { self.0.Anonymous.EvtHandleVal };
        Handle::new(|| handle).ok()
    }
}

/// # Safety
///
/// `text` is null or a text that ends in zero and stays for `'a`.
unsafe fn until_zero<'a>(text: *const u16) -> &'a [u16] {
    if text.is_null() {
        return &[];
    }
    let mut length = 0;
    // SAFETY: the caller vouches for a zero, and nothing behind it is read
    unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
        slice::from_raw_parts(text, length)
    }
}

/// Asks for one value. `call` is a function of Windows that fills a buffer of values.
fn property(
    buffer: &mut Vec<EVT_VARIANT>,
    call: impl Fn(*mut EVT_VARIANT, u32, *mut u32) -> BOOL,
) -> Option<Value<'_>> {
    // EvtGetLogInfo refuses a size of zero instead of telling the right one
    buffer.resize(buffer.len().max(8), EVT_VARIANT::default());
    let used = fill(buffer, 1, call).ok()?;
    // what was there before the call may point to memory that is gone
    let is_written = used >= size_of::<EVT_VARIANT>();
    buffer.first().filter(|_| is_written).map(Value)
}

/// A text that `EvtFormatMessage` makes.
fn format(
    publisher: Option<&Handle>,
    event: Option<&Handle>,
    message: u32,
    flags: EVT_FORMAT_MESSAGE_FLAGS,
) -> io::Result<String> {
    let handle = |handle: Option<&Handle>| handle.map_or(0, |handle| handle.0);
    let (publisher, event) = (handle(publisher), handle(event));
    let mut buffer = vec![0u16; 1024];
    let result = fill(&mut buffer, 2, |buffer, size, used| {
        // SAFETY: the handles are open or 0 for none, and the buffer has the size that is given
        unsafe {
            EvtFormatMessage(
                publisher,
                event,
                message,
                0,
                ptr::null(),
                flags,
                size,
                buffer,
                used,
            )
        }
    });
    // the text is there, only some of its places could not be filled
    let is_usable = |error: &io::Error| {
        [
            ERROR_EVT_UNRESOLVED_VALUE_INSERT,
            ERROR_EVT_UNRESOLVED_PARAMETER_INSERT,
            ERROR_EVT_MAX_INSERTS_REACHED,
        ]
        .iter()
        .any(|code| is(error, *code))
    };
    let text = buffer_text(&buffer);
    match result {
        // the XML of an event is complete also where Windows has no name for its level or task, but it says an error
        Err(error) if !is_usable(&error) && !text.ends_with("</Event>") => Err(error),
        _ => Ok(text),
    }
}

fn buffer_text(buffer: &[u16]) -> String {
    let text = buffer.split(|unit| *unit == 0).next().unwrap_or_default();
    String::from_utf16_lossy(text)
}

/// The properties that make one of the lists of a publisher.
struct ListIds {
    list: EVT_PUBLISHER_METADATA_PROPERTY_ID,
    value: EVT_PUBLISHER_METADATA_PROPERTY_ID,
    name: EVT_PUBLISHER_METADATA_PROPERTY_ID,
    message: EVT_PUBLISHER_METADATA_PROPERTY_ID,
}

const LEVELS: ListIds = ListIds {
    list: EvtPublisherMetadataLevels,
    value: EvtPublisherMetadataLevelValue,
    name: EvtPublisherMetadataLevelName,
    message: EvtPublisherMetadataLevelMessageID,
};
const TASKS: ListIds = ListIds {
    list: EvtPublisherMetadataTasks,
    value: EvtPublisherMetadataTaskValue,
    name: EvtPublisherMetadataTaskName,
    message: EvtPublisherMetadataTaskMessageID,
};
const OPCODES: ListIds = ListIds {
    list: EvtPublisherMetadataOpcodes,
    value: EvtPublisherMetadataOpcodeValue,
    name: EvtPublisherMetadataOpcodeName,
    message: EvtPublisherMetadataOpcodeMessageID,
};
const KEYWORDS: ListIds = ListIds {
    list: EvtPublisherMetadataKeywords,
    value: EvtPublisherMetadataKeywordValue,
    name: EvtPublisherMetadataKeywordName,
    message: EvtPublisherMetadataKeywordMessageID,
};

fn publisher_property<'b>(
    publisher: &Handle,
    id: EVT_PUBLISHER_METADATA_PROPERTY_ID,
    buffer: &'b mut Vec<EVT_VARIANT>,
) -> Option<Value<'b>> {
    property(buffer, |buffer, size, used| {
        // SAFETY: the handle is open, and the buffer has the size that is given
        unsafe { EvtGetPublisherMetadataProperty(publisher.0, id, 0, size, buffer, used) }
    })
}

fn names_of(publisher: &Handle, ids: &ListIds) -> Vec<(u64, String)> {
    let mut buffer = Vec::new();
    let list = publisher_property(publisher, ids.list, &mut buffer).and_then(Value::handle);
    let Some(list) = list else {
        return Vec::new();
    };
    let mut count = 0;
    // SAFETY: the handle is open, and there is room for the number
    if unsafe { EvtGetObjectArraySize(list.0, &raw mut count) } == 0 {
        return Vec::new();
    }
    let mut item = |index: u32, id: EVT_PUBLISHER_METADATA_PROPERTY_ID| {
        let id = id.cast_unsigned();
        property(&mut buffer, |buffer, size, used| {
            // SAFETY: the handle is open, and the buffer has the size that is given
            unsafe { EvtGetObjectArrayProperty(list.0, id, index, 0, size, buffer, used) }
        })
        .map(|value| (value.number(), value.text()))
    };
    let mut names = Vec::new();
    for index in 0..count {
        let Some((number, _)) = item(index, ids.value) else {
            continue;
        };
        // the message is in the language of the machine, and the name is for programs
        let message = item(index, ids.message).and_then(|(message, _)| {
            let message = u32::try_from(message).ok().filter(|one| *one != u32::MAX)?;
            format(Some(publisher), None, message, EvtFormatMessageId).ok()
        });
        let message = message.map(|text| text.trim_end().to_owned());
        let name = message
            .filter(|text| !text.is_empty())
            .or_else(|| item(index, ids.name).map(|(_, name)| name));
        names.push((number, name.unwrap_or_default()));
    }
    names
}

impl EventLog for WindowsLog {
    type Handle = Handle;
    type Publisher = Handle;
    type Reader = WindowsReader;

    fn channels(&self) -> io::Result<Vec<String>> {
        // SAFETY: it has no parameters besides numbers
        let all = Handle::new(|| unsafe { EvtOpenChannelEnum(0, 0) })?;
        let mut names = Vec::new();
        let mut buffer = vec![0u16; 512];
        loop {
            let next = fill(&mut buffer, 2, |buffer, size, used| {
                // SAFETY: the handle is open, and the buffer has the size that is given
                unsafe { EvtNextChannelPath(all.0, size, buffer, used) }
            });
            match next {
                Ok(_) => names.push(buffer_text(&buffer)),
                Err(error) if is(&error, ERROR_NO_MORE_ITEMS) => return Ok(names),
                Err(error) => return Err(error),
            }
        }
    }

    fn config(&self, channel: &str) -> io::Result<ChannelConfig> {
        let channel = wide(channel);
        // SAFETY: the name ends in zero
        let config = Handle::new(|| unsafe { EvtOpenChannelConfig(0, channel.as_ptr(), 0) })?;
        let mut buffer = Vec::new();
        let mut get = |id: EVT_CHANNEL_CONFIG_PROPERTY_ID| {
            property(&mut buffer, |buffer, size, used| {
                // SAFETY: the handle is open, and the buffer has the size that is given
                unsafe { EvtGetChannelConfigProperty(config.0, id, 0, size, buffer, used) }
            })
            .map(|value| (value.number(), value.is_true(), value.text()))
        };
        // zero is a type, so it makes a difference whether there is none
        let channel_type =
            get(EvtChannelConfigType).and_then(|(number, ..)| number.try_into().ok());
        let owner = get(EvtChannelConfigOwningPublisher).map(|(.., text)| text);
        let mut is_set = |id| get(id).is_some_and(|(_, is_set, _)| is_set);
        Ok(ChannelConfig {
            channel_type: match channel_type {
                Some(EvtChannelTypeAdmin) => ChannelType::Admin,
                Some(EvtChannelTypeOperational) => ChannelType::Operational,
                Some(EvtChannelTypeAnalytic) => ChannelType::Analytic,
                Some(EvtChannelTypeDebug) => ChannelType::Debug,
                _ => ChannelType::Unknown,
            },
            is_classic: is_set(EvtChannelConfigClassicEventlog),
            is_enabled: is_set(EvtChannelConfigEnabled),
            keeps_old: is_set(EvtChannelLoggingConfigRetention),
            is_archived: is_set(EvtChannelLoggingConfigAutoBackup),
            owner: owner.unwrap_or_default(),
        })
    }

    fn size(&self, channel: &str) -> io::Result<Size> {
        let channel = wide(channel);
        let flags = EvtOpenChannelPath;
        // SAFETY: the name ends in zero
        let log = Handle::new(|| unsafe { EvtOpenLog(0, channel.as_ptr(), flags) })?;
        let mut buffer = Vec::new();
        let mut get = |id: EVT_LOG_PROPERTY_ID| {
            property(&mut buffer, |buffer, size, used| {
                // SAFETY: the handle is open, and the buffer has the size that is given
                unsafe { EvtGetLogInfo(log.0, id, size, buffer, used) }
            })
            .map(Value::number)
            .ok_or_else(io::Error::last_os_error)
        };
        Ok(Size {
            bytes: get(EvtLogFileSize)?,
            events: get(EvtLogNumberOfLogRecords)?,
        })
    }

    fn read(&self, channel: &str, xpath: &str, direction: Direction) -> io::Result<WindowsReader> {
        let (channel, xpath) = (wide(channel), wide(xpath));
        let direction = match direction {
            Direction::Backward => EvtQueryReverseDirection,
            Direction::Forward => EvtQueryForwardDirection,
        };
        let flags = EvtQueryChannelPath | direction;
        // SAFETY: both texts end in zero
        let query =
            Handle::new(|| unsafe { EvtQuery(0, channel.as_ptr(), xpath.as_ptr(), flags) })?;
        let kind = EvtRenderContextSystem;
        // SAFETY: there are no paths, and their count says so
        let context = Handle::new(|| unsafe { EvtCreateRenderContext(0, ptr::null(), kind) })?;
        Ok(WindowsReader {
            query,
            context,
            batch: Vec::new().into_iter(),
            at_once: 1,
            most_at_once: MOST_AT_ONCE,
            broken: 0,
            values: Vec::new(),
        })
    }

    fn publisher(&self, name: &str) -> io::Result<Handle> {
        let name = wide(name);
        // SAFETY: the name ends in zero, and null stands for the files of the publisher itself
        Handle::new(|| unsafe { EvtOpenPublisherMetadata(0, name.as_ptr(), ptr::null(), 0, 0) })
    }

    fn names(&self, publisher: &Handle) -> Names {
        let mut buffer = Vec::new();
        let mut has_file = |id| {
            let path = publisher_property(publisher, id, &mut buffer);
            path.is_some_and(|path| !path.text().is_empty())
        };
        Names {
            has_files: has_file(EvtPublisherMetadataMessageFilePath)
                || has_file(EvtPublisherMetadataResourceFilePath)
                || has_file(EvtPublisherMetadataParameterFilePath),
            levels: names_of(publisher, &LEVELS),
            tasks: names_of(publisher, &TASKS),
            opcodes: names_of(publisher, &OPCODES),
            keywords: names_of(publisher, &KEYWORDS),
        }
    }

    fn name(&self, publisher: Option<&Handle>, event: &Handle, kind: NameKind) -> Option<String> {
        let flags = match kind {
            NameKind::Level => EvtFormatMessageLevel,
            NameKind::Task => EvtFormatMessageTask,
            NameKind::Opcode => EvtFormatMessageOpcode,
            NameKind::Keywords => EvtFormatMessageKeyword,
        };
        let name = format(publisher, Some(event), 0, flags).ok()?;
        Some(name.trim_end().to_owned())
    }

    fn xml(&self, publisher: Option<&Handle>, event: &Handle) -> io::Result<String> {
        if publisher.is_some() {
            return format(publisher, Some(event), 0, EvtFormatMessageXml);
        }
        let mut buffer = vec![0u16; 2048];
        let flags = EvtRenderEventXml;
        fill(&mut buffer, 1, |buffer, size, used| {
            let mut count = 0;
            // SAFETY: the event is open, XML needs no context, and the buffer has the size that is given
            unsafe { EvtRender(0, event.0, flags, size, buffer.cast(), used, &raw mut count) }
        })?;
        Ok(buffer_text(&buffer))
    }

    fn message(&self, publisher: Option<&Handle>, event: &Handle) -> io::Result<String> {
        let message = format(publisher, Some(event), 0, EvtFormatMessageEvent)?;
        Ok(message.trim_end().replace("\r\n", "\n"))
    }

    fn sid_text(&self, sid: &[u8]) -> Option<String> {
        Sid::from_bytes(sid).map(|sid| sid.to_string())
    }

    fn account(&self, sid: &[u8]) -> Option<Account> {
        let account = account_of(&Sid::from_bytes(sid)?).ok()?;
        Some(Account {
            domain: account.domain,
            name: account.name,
        })
    }
}

pub struct WindowsReader {
    query: Handle,
    /// Says that the values of the system are wanted.
    context: Handle,
    batch: vec::IntoIter<Handle>,
    at_once: usize,
    most_at_once: usize,
    broken: usize,
    /// The values of the current event.
    values: Vec<EVT_VARIANT>,
}

impl Reader for WindowsReader {
    type Handle = Handle;

    fn go_to(&mut self, position: u64) -> io::Result<bool> {
        self.batch = Vec::new().into_iter();
        self.at_once = 1;
        let position = i64::try_from(position).unwrap_or(i64::MAX);
        let flags = EvtSeekRelativeToFirst | EvtSeekStrict;
        // SAFETY: the query is open, and 0 says that there is no bookmark
        match done(unsafe { EvtSeek(self.query.0, position, 0, 0, flags) }) {
            Ok(()) => Ok(true),
            Err(error) if is(&error, ERROR_NOT_FOUND) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn next(&mut self, event: &mut Event) -> io::Result<Option<Handle>> {
        loop {
            let Some(handle) = self.batch.next() else {
                match self.next_batch()? {
                    true => continue,
                    false => return Ok(None),
                }
            };
            match self.values_of(&handle, event) {
                Ok(()) => return Ok(Some(handle)),
                Err(error) => {
                    self.broken += 1;
                    if self.broken >= MOST_BROKEN {
                        return Err(error);
                    }
                    tracing::debug!("an event cannot be read: {error}");
                }
            }
        }
    }
}

impl WindowsReader {
    /// False at the end.
    fn next_batch(&mut self) -> io::Result<bool> {
        loop {
            let mut handles = [0; MOST_AT_ONCE];
            let wanted = self.at_once.min(MOST_AT_ONCE);
            let mut count = 0;
            // SAFETY: the query is open, and there is room for as many handles as are wanted
            let result = done(unsafe {
                EvtNext(
                    self.query.0,
                    wanted as u32,
                    handles.as_mut_ptr(),
                    WAIT_MS,
                    0,
                    &raw mut count,
                )
            });
            // all that came are closed by their owners from now on, whatever the result is
            let came = handles.into_iter().take(count as usize);
            let batch: Vec<Handle> = came.filter(|one| *one != 0).map(Handle).collect();
            if !batch.is_empty() {
                self.batch = batch.into_iter();
                self.at_once = (wanted * 8).min(self.most_at_once);
                return Ok(true);
            }
            match result {
                Ok(()) => return Ok(false),
                Err(error) if is(&error, ERROR_NO_MORE_ITEMS) => return Ok(false),
                Err(error) if is(&error, ERROR_TIMEOUT) || is(&error, WAIT_TIMEOUT) => {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                // many large events at once are too much for the call
                Err(_) if wanted > 1 => {
                    self.at_once = wanted / 2;
                    self.most_at_once = self.at_once;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn values_of(&mut self, handle: &Handle, event: &mut Event) -> io::Result<()> {
        let context = self.context.0;
        let flags = EvtRenderEventValues;
        let count = std::cell::Cell::new(0);
        let used = fill(&mut self.values, 1, |buffer, size, used| {
            // SAFETY: the context and the event are open, and the buffer has the size that is given
            unsafe {
                EvtRender(
                    context,
                    handle.0,
                    flags,
                    size,
                    buffer.cast(),
                    used,
                    count.as_ptr(),
                )
            }
        })?;
        let count = count.get() as usize;
        let values = self.values.get(..count).unwrap_or_default();
        if count < EvtSystemPropertyIdEND as usize || used < size_of_val(values) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let none = EVT_VARIANT::default();
        let value = |id: EVT_SYSTEM_PROPERTY_ID| Value(values.get(id as usize).unwrap_or(&none));
        let number = |id| value(id).number();

        value(EvtSystemChannel).text_into(&mut event.channel);
        value(EvtSystemComputer).text_into(&mut event.computer);
        value(EvtSystemProviderName).text_into(&mut event.provider);
        event.provider_id = value(EvtSystemProviderGuid).guid();
        event.activity = value(EvtSystemActivityID).guid();
        event.related_activity = value(EvtSystemRelatedActivityID).guid();
        event.user.clear();
        if let Some(sid) = value(EvtSystemUserID).sid() {
            event.user.extend_from_slice(sid.as_bytes());
        }
        event.time_usec = unix_usec(number(EvtSystemTimeCreated));
        event.record = number(EvtSystemEventRecordId);
        event.keywords = number(EvtSystemKeywords);
        // each has the width of its field already
        event.id = number(EvtSystemEventID) as u16;
        event.qualifiers = number(EvtSystemQualifiers) as u16;
        event.task = number(EvtSystemTask) as u16;
        event.version = number(EvtSystemVersion) as u8;
        event.level = number(EvtSystemLevel) as u8;
        event.opcode = number(EvtSystemOpcode) as u8;
        event.process = number(EvtSystemProcessID) as u32;
        event.thread = number(EvtSystemThreadID) as u32;
        Ok(())
    }
}

/// From the time of Windows, which counts 100 nanoseconds since 1601.
fn unix_usec(filetime: u64) -> u64 {
    const FROM_1601_TO_1970: u64 = 11_644_473_600_000_000;
    (filetime / 10).saturating_sub(FROM_1601_TO_1970)
}

#[cfg(test)]
mod tests;
