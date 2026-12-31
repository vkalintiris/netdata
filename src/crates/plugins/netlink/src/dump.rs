// SPDX-License-Identifier: GPL-3.0-or-later
//! Puts the answer to one dump request together from the datagrams that carry it.

use nix::errno::Errno;

use crate::{Error, Record, wire};

#[derive(Debug, PartialEq, Eq)]
pub enum Progress {
    More,
    Done,
}

/// [`crate::Client`] uses this; on its own it serves tests, which have no kernel.
pub struct Dump {
    seq: u32,
    interrupted: bool,
}

impl Dump {
    pub fn new(seq: u32) -> Self {
        Dump {
            seq,
            interrupted: false,
        }
    }

    /// Takes one datagram of the kernel and calls `record` for each record in it.
    pub fn feed(&mut self, datagram: &[u8], record: &mut Record) -> Result<Progress, Error> {
        for message in wire::messages(datagram) {
            let message = message?;
            if message.seq != self.seq {
                continue;
            }
            self.interrupted |= message.flags & wire::NLM_F_DUMP_INTR != 0;

            match message.kind {
                wire::NLMSG_NOOP => {}
                wire::NLMSG_OVERRUN => return Err(Error::Truncated),
                // error zero is an acknowledgement, which a dump was not asked to send
                wire::NLMSG_ERROR => status(&message)?,
                wire::NLMSG_DONE => {
                    status(&message)?;
                    return if self.interrupted {
                        Err(Error::Interrupted)
                    } else {
                        Ok(Progress::Done)
                    };
                }
                // The sequence number says whose answer this is. The type does not: the kernel
                // labels conntrack expectation statistics with the subsystem of connections.
                wire::NLMSG_MIN_TYPE.. => {
                    record(message.kind, message.payload)?;
                    // a single answer has no end message
                    if message.flags & wire::NLM_F_MULTI == 0 {
                        return Ok(Progress::Done);
                    }
                }
                _ => return Err(Error::Malformed),
            }
        }
        Ok(Progress::More)
    }
}

/// `NLMSG_ERROR` and `NLMSG_DONE` begin with zero or a negated errno.
fn status(message: &wire::Message) -> Result<(), Error> {
    let code = wire::bytes_at(message.payload, 0).map(i32::from_ne_bytes);
    match code {
        Some(0) => Ok(()),
        Some(code) if code < 0 => Err(Error::Refused(Errno::from_raw(code.saturating_neg()))),
        // the end of a dump may carry no status at all
        None if message.kind == wire::NLMSG_DONE && message.payload.is_empty() => Ok(()),
        _ => Err(Error::Malformed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{attribute, done, error, message, record};

    const DATA: u16 = 7 << 8;

    fn feed(dump: &mut Dump, datagram: &[u8]) -> (Result<Progress, Error>, Vec<Vec<u8>>) {
        let mut records = Vec::new();
        let result = dump.feed(datagram, &mut |_, payload| {
            records.push(payload.to_vec());
            Ok(())
        });
        (result, records)
    }

    #[test]
    fn records_across_datagrams_until_done() {
        let mut dump = Dump::new(5);

        let (result, records) = feed(&mut dump, &record(DATA, 5, b"one."));
        assert_eq!(
            (result, records),
            (Ok(Progress::More), vec![b"one.".to_vec()])
        );

        let datagram = [record(DATA, 5, b"two."), done(5, 0)].concat();
        let (result, records) = feed(&mut dump, &datagram);
        assert_eq!(
            (result, records),
            (Ok(Progress::Done), vec![b"two.".to_vec()])
        );
    }

    #[test]
    fn answers_to_older_requests_are_skipped() {
        let datagram = [record(DATA, 4, &[]), done(4, 0)].concat();
        let (result, records) = feed(&mut Dump::new(5), &datagram);
        assert_eq!((result, records.len()), (Ok(Progress::More), 0));
    }

    #[test]
    fn a_refusal_carries_the_errno_of_the_kernel() {
        let (result, _) = feed(&mut Dump::new(5), &error(5, -1));
        assert_eq!(result, Err(Error::Refused(Errno::EPERM)));

        let (result, _) = feed(&mut Dump::new(5), &done(5, -22));
        assert_eq!(result, Err(Error::Refused(Errno::EINVAL)));
    }

    #[test]
    fn a_changed_list_is_reported_at_the_end() {
        let datagram = message(DATA, wire::NLM_F_MULTI | wire::NLM_F_DUMP_INTR, 5, &[0; 4]);
        let mut dump = Dump::new(5);
        assert_eq!(feed(&mut dump, &datagram).0, Ok(Progress::More));
        assert_eq!(feed(&mut dump, &done(5, 0)).0, Err(Error::Interrupted));
    }

    #[test]
    fn a_program_can_give_the_dump_up() {
        let result = Dump::new(5).feed(&record(DATA, 5, &[]), &mut |_, _| Err(Error::Malformed));
        assert_eq!(result, Err(Error::Malformed));
    }

    #[test]
    fn an_unknown_control_type_or_a_short_status_is_malformed() {
        for datagram in [
            message(5, 0, 5, &[]),
            message(wire::NLMSG_ERROR, 0, 5, &[0; 2]),
        ] {
            assert_eq!(feed(&mut Dump::new(5), &datagram).0, Err(Error::Malformed));
        }
    }

    #[test]
    fn no_length_is_believed() {
        let whole = record(DATA, 5, &attribute(1, b"name\0"));
        // every truncation, and every value of the low length byte
        for end in 1..whole.len() {
            assert_eq!(
                feed(&mut Dump::new(5), &whole[..end]).0,
                Err(Error::Malformed)
            );
        }
        for length in 0..=255 {
            let mut datagram = whole.clone();
            datagram[0] = length;
            let _ = feed(&mut Dump::new(5), &datagram);
        }
        // a length of zero must not make it go round for ever
        assert!(feed(&mut Dump::new(5), &[0; 64]).0.is_err());
    }
}
