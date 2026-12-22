// SPDX-License-Identifier: GPL-3.0-or-later

//! What the two processes tell each other.
//!
//! The parent sends one [`Job`] over a socket, together with the open files. Nothing can be sent the other way: a process
//! that gets descriptors has to close them, even those it never read, which can take as long as their sender likes. The
//! child answers over a pipe, which cannot carry any. Its answers are frames: one byte for the kind, four for the length (little
//! endian), and the contents.
//!
//! The child may have been taken over by a registry, so the parent believes nothing: each kind of frame has a limit,
//! and [`Report`] holds only numbers.

use crate::cause::Cause;
use crate::client::Step;
use crate::config::Inner;
use crate::names::Reference;
use nd_release::{Digest, MAX_SIGNATURE_SIZE, document};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

#[derive(Serialize, Deserialize)]
pub(crate) struct Job {
    pub settings: Inner,
    pub task: Task,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Task {
    Document {
        source: usize,
        reference: Reference,
    },
    /// Into the files that come with the job, in this order.
    Archives {
        archives: Vec<(Digest, u64)>,
        order: Vec<usize>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Report {
    /// The child has given up what it does not need, so it may have the job.
    Ready,
    Step(Step),
    Done,
    Failed(Cause),
    /// Reading or writing one of the files failed, with this error number.
    File(i32),
    NoAuthorities,
    /// The child has privileges, or no limits, and refuses to work like this.
    NotConfined,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    Report(Report),
    Document(Vec<u8>),
    Signature(Vec<u8>),
}

const REPORT: u8 = 0;
const DOCUMENT: u8 = 1;
const SIGNATURE: u8 = 2;
const HEADER: usize = 5;

fn limit(kind: u8) -> Option<u64> {
    match kind {
        REPORT => Some(512),
        DOCUMENT => Some(document::MAX_SIZE),
        SIGNATURE => Some(MAX_SIGNATURE_SIZE),
        _ => None,
    }
}

impl Frame {
    pub fn write(&self, mut to: impl Write) -> io::Result<()> {
        let report;
        let (kind, data) = match self {
            Frame::Report(message) => {
                report = serde_json::to_vec(message)?;
                (REPORT, &report)
            }
            Frame::Document(data) => (DOCUMENT, data),
            Frame::Signature(data) => (SIGNATURE, data),
        };
        let mut frame = vec![kind];
        frame.extend((data.len() as u32).to_le_bytes());
        frame.extend(data);
        to.write_all(&frame)
    }
}

/// The child broke the rules. What exactly is of no use to anybody.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Violation;

/// Puts frames together from what a pipe delivers.
#[derive(Default)]
pub(crate) struct Frames(Vec<u8>);

impl Frames {
    pub fn push(&mut self, data: &[u8]) {
        self.0.extend_from_slice(data);
    }

    /// The next frame, if all of it is there. Call it until there is none after each `push`, and memory stays bounded.
    pub fn next(&mut self) -> Result<Option<Frame>, Violation> {
        let Some((header, rest)) = self.0.split_first_chunk::<HEADER>() else {
            return Ok(None);
        };
        let [kind, length @ ..] = *header;
        let length = u32::from_le_bytes(length);
        if u64::from(length) > limit(kind).ok_or(Violation)? {
            return Err(Violation);
        }
        let length = length as usize;
        let Some(data) = rest.get(..length) else {
            return Ok(None);
        };
        let frame = match kind {
            REPORT => Frame::Report(serde_json::from_slice(data).map_err(|_| Violation)?),
            DOCUMENT => Frame::Document(data.to_vec()),
            _ => Frame::Signature(data.to_vec()),
        };
        self.0.drain(..HEADER + length);
        Ok(Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cause::Certificate;
    use proptest::prelude::*;

    fn all(frames: &mut Frames) -> Result<Vec<Frame>, Violation> {
        let mut found = Vec::new();
        while let Some(frame) = frames.next()? {
            found.push(frame);
        }
        Ok(found)
    }

    #[test]
    fn reports_fit_into_their_limit() {
        for report in [
            Report::Step(Step::Failed {
                source: usize::MAX,
                archive: Some(usize::MAX),
                cause: Cause::Busy {
                    status: u16::MAX,
                    seconds: u32::MAX,
                },
            }),
            Report::Failed(Cause::Certificate(Certificate::Authority)),
            Report::File(i32::MIN),
        ] {
            let mut data = Vec::new();
            Frame::Report(report).write(&mut data).unwrap();
            let mut frames = Frames::default();
            frames.push(&data);
            assert_eq!(all(&mut frames), Ok(vec![Frame::Report(report)]));
        }
    }

    #[test]
    fn what_is_too_long_is_refused_at_once() {
        for (kind, limit) in [(REPORT, 512), (DOCUMENT, 1 << 20), (SIGNATURE, 4096)] {
            let header = |length: u32| {
                let mut frames = Frames::default();
                frames.push(&[kind]);
                frames.push(&length.to_le_bytes());
                frames.next()
            };
            assert_eq!(header(limit), Ok(None));
            assert_eq!(header(limit + 1), Err(Violation));
        }
        let mut frames = Frames::default();
        frames.push(&[3, 0, 0, 0, 0]);
        assert_eq!(frames.next(), Err(Violation));
    }

    proptest! {
        #[test]
        fn frames_survive_any_split(
            documents in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..50), 0..5),
            size in 1..20usize,
        ) {
            let mut data = Vec::new();
            for document in &documents {
                Frame::Document(document.clone()).write(&mut data).unwrap();
            }
            let (mut frames, mut found) = (Frames::default(), Vec::new());
            for piece in data.chunks(size) {
                frames.push(piece);
                found.extend(all(&mut frames).unwrap());
            }
            let expected: Vec<_> = documents.into_iter().map(Frame::Document).collect();
            prop_assert_eq!(found, expected);
        }

        #[test]
        fn nothing_a_child_sends_can_break_the_parent(
            data in proptest::collection::vec(prop_oneof![0..3u8, any::<u8>()], 0..200),
        ) {
            let mut frames = Frames::default();
            frames.push(&data);
            let _ = all(&mut frames);
            prop_assert!(frames.0.len() <= data.len());
        }
    }
}
