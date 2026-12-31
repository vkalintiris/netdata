// SPDX-License-Identifier: GPL-3.0-or-later
//! The files `tcp`, `tcp6`, `udp` and `udp6` in `/proc/net`. After a line of titles they have a line for each socket:
//!
//! ```text
//!   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
//!    0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12345 1 ...
//! ```

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::{Entry, Protocol, Queues, State};

/// The sockets, and how many lines could not be understood.
pub fn parse(text: &[u8], protocol: Protocol, namespace: u64) -> (Vec<Entry>, usize) {
    let mut entries = Vec::new();
    let mut damaged = 0;
    for line in text.split(|byte| *byte == b'\n').skip(1) {
        if line.is_empty() {
            continue;
        }
        match str::from_utf8(line)
            .ok()
            .and_then(|line| parse_line(line, protocol, namespace))
        {
            Some(entry) if entry.inode != 0 => entries.push(entry),
            Some(_) => {}
            None => damaged += 1,
        }
    }
    (entries, damaged)
}

fn parse_line(line: &str, protocol: Protocol, namespace: u64) -> Option<Entry> {
    let mut fields = line.split_ascii_whitespace().skip(1);
    let local = parse_address(fields.next()?)?;
    let remote = parse_address(fields.next()?)?;
    let state = State::from_number(u8::from_str_radix(fields.next()?, 16).ok()?)?;
    let (send, receive) = fields.next()?.split_once(':')?;
    let send = u32::from_str_radix(send, 16).ok()?;
    let receive = u32::from_str_radix(receive, 16).ok()?;
    // the timer and the retransmissions
    let mut fields = fields.skip(2);
    let uid = fields.next()?.parse().ok()?;
    let _timeout = fields.next()?;
    let inode = fields.next()?.parse().ok()?;
    Some(Entry {
        protocol,
        state,
        local,
        remote,
        inode,
        namespace,
        uid: Some(uid),
        v6_only: None,
        queues: if state == State::Listen {
            Queues::Listener {
                waiting: receive,
                backlog: None,
            }
        } else {
            Queues::Data { receive, send }
        },
        tcp_info: None,
    })
}

/// `0100007F:1F90`. The address is printed as numbers of 32 bits in the byte order of the machine, the port as a number.
fn parse_address(text: &str) -> Option<SocketAddr> {
    let (address, port) = text.split_once(':')?;
    let word = |index: usize| {
        let digits = address.get(index * 8..index * 8 + 8)?;
        Some(u32::from_str_radix(digits, 16).ok()?.to_ne_bytes())
    };
    let ip = match address.len() {
        8 => IpAddr::from(Ipv4Addr::from(word(0)?)),
        32 => {
            let mut octets = [0; 16];
            for (index, octets) in octets.as_chunks_mut().0.iter_mut().enumerate() {
                *octets = word(index)?;
            }
            IpAddr::from(Ipv6Addr::from(octets))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, u16::from_str_radix(port, 16).ok()?))
}

// the numbers in the fixtures are from a machine with little endian
#[cfg(all(test, target_endian = "little"))]
mod tests {
    use super::*;

    #[test]
    fn reads_tcp() {
        let text = b"\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode                                                     \n\
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000003 00:00000000 00000000  1000        0 12345 1 0000000000000000 100 0 0 10 0                     \n\
   1: 0201A8C0:0016 0101A8C0:C350 01 00000024:00000010 01:00000014 00000000     0        0 23456 4 0000000000000000 20 4 31 10 -1                    \n\
   2: 0201A8C0:0050 0101A8C0:C351 06 00000000:00000000 03:00000F9F 00000000     0        0 0 3 0000000000000000                                      \n\
   3: 0201A8C0:0050 what\n";
        let (entries, damaged) = parse(text, Protocol::Tcp, 7);
        assert_eq!(damaged, 1);
        // the one in TIME_WAIT has no inode
        let [listener, connection] = entries.as_slice() else {
            panic!("{entries:?}");
        };
        assert_eq!(listener.local, "127.0.0.1:8080".parse().unwrap());
        assert_eq!(listener.state, State::Listen);
        assert_eq!(listener.uid, Some(1000));
        assert_eq!(listener.inode, 12345);
        assert_eq!(listener.namespace, 7);
        assert_eq!(
            listener.queues,
            Queues::Listener {
                waiting: 3,
                backlog: None
            }
        );
        assert_eq!(connection.local, "192.168.1.2:22".parse().unwrap());
        assert_eq!(connection.remote, "192.168.1.1:50000".parse().unwrap());
        assert_eq!(connection.state, State::Established);
        assert_eq!(
            connection.queues,
            Queues::Data {
                receive: 16,
                send: 36
            }
        );
    }

    #[test]
    fn reads_udp_of_ipv6_with_wide_columns() {
        let text = b"\
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n\
12345: 000080FE00000000FF9C54505DD0FEFF:0222 00000000000000000000000000000000:0000 07 00000000:00000000 00:00000000 00000000   100        0 777 2 0000000000000000 0\n\
12346: 0000000000000000FFFF00000100007F:0035 00000000000000000000000000000000:0000 07 00000000:00000000 00:00000000 00000000 4294967295        0 778 2 0000000000000000 0\n";
        let (entries, damaged) = parse(text, Protocol::Udp, 0);
        assert_eq!(damaged, 0);
        assert_eq!(
            entries[0].local,
            "[fe80::5054:9cff:fffe:d05d]:546".parse().unwrap()
        );
        assert_eq!(entries[0].state, State::Close);
        assert!(entries[0].is_listener());
        assert_eq!(entries[1].local, "[::ffff:127.0.0.1]:53".parse().unwrap());
    }

    #[test]
    fn an_empty_or_cut_file_is_no_trouble() {
        assert_eq!(parse(b"", Protocol::Tcp, 0), (vec![], 0));
        assert_eq!(parse(b"  sl  local_address", Protocol::Tcp, 0), (vec![], 0));
        assert_eq!(
            parse(b"title\n   0: 0100007F:1F90 0000", Protocol::Tcp, 0),
            (vec![], 1)
        );
    }
}
