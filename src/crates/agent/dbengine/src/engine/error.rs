// SPDX-License-Identifier: GPL-3.0-or-later
//! Why stored samples could not be read.

use std::fmt;
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadCause {
    /// The caller asked to stop.
    Cancelled,
    /// It is not in memory, and the caller wanted no file to be read. It reads the file later, so no query ends with this.
    NotCached,
    /// The system could not read the file.
    Io,
    /// An extent has an impossible size, header or content.
    Extent,
    /// A checksum does not match.
    Checksum,
    /// An extent does not uncompress.
    Decompression,
    /// A page is not what the index says about it.
    Descriptor,
    /// The samples of a page cannot be decoded or added up.
    Payload,
    /// Rotation, or the deletion of the metric, has removed the data.
    Expired,
}

/// A failed read, with the place as far as it is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadError {
    pub cause: ReadCause,
    /// The error number of the system, for [`ReadCause::Io`].
    pub os_error: Option<i32>,
    pub(crate) tier: usize,
    /// The number of the datafile.
    pub file: Option<u32>,
    /// Where the extent starts in the datafile.
    pub offset: Option<u64>,
    /// The sample in the page.
    pub slot: Option<u32>,
}

impl ReadError {
    pub(crate) fn new(cause: ReadCause, tier: usize) -> Self {
        Self {
            cause,
            os_error: None,
            tier,
            file: None,
            offset: None,
            slot: None,
        }
    }

    pub(crate) fn io(error: &io::Error, tier: usize) -> Self {
        Self {
            os_error: error.raw_os_error(),
            ..Self::new(ReadCause::Io, tier)
        }
    }

    /// Whether the system may be able to read it later. A file that is too short or gone will not come back.
    pub(crate) fn may_pass(&self) -> bool {
        let is_gone = |code| io::Error::from_raw_os_error(code).kind() == io::ErrorKind::NotFound;
        self.cause == ReadCause::Io && self.os_error.is_some_and(|code| !is_gone(code))
    }

    pub(crate) fn at(self, file: u32, offset: Option<u64>) -> Self {
        Self {
            file: Some(file),
            offset,
            ..self
        }
    }

    pub(crate) fn slot(self, slot: u32) -> Self {
        Self {
            slot: Some(slot),
            ..self
        }
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.cause {
            ReadCause::Cancelled => "the read was cancelled",
            ReadCause::NotCached => "not in memory",
            ReadCause::Io => "the file cannot be read",
            ReadCause::Extent => "invalid extent",
            ReadCause::Checksum => "wrong checksum",
            ReadCause::Decompression => "the extent does not uncompress",
            ReadCause::Descriptor => "a page does not match its description",
            ReadCause::Payload => "the samples of a page cannot be decoded",
            ReadCause::Expired => "the data was deleted while it was read",
        })?;
        write!(f, ", tier {}", self.tier)?;
        if let Some(file) = self.file {
            write!(f, ", datafile {file}")?;
        }
        if let Some(offset) = self.offset {
            write!(f, ", extent at {offset}")?;
        }
        if let Some(slot) = self.slot {
            write!(f, ", sample {slot}")?;
        }
        if let Some(code) = self.os_error {
            write!(f, ": {}", io::Error::from_raw_os_error(code))?;
        }
        Ok(())
    }
}

impl std::error::Error for ReadError {}
