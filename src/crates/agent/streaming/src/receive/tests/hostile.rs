// SPDX-License-Identifier: GPL-3.0-or-later
//! Requests and streams that no child sends. Whatever comes, the parent stays usable and gives everything back.

use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use super::{
    CHART, RAW,
    parent::{Options, Parent, RawChild, query},
};
use crate::send::tests::child::{eventually, wall};

/// The same numbers in every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit.max(1) as u64) as usize
    }
    /// Changes some bytes, words or lines.
    fn spoil(&mut self, text: &mut Vec<u8>) {
        for _ in 0..=self.below(4) {
            let at = self.below(text.len());
            match self.below(6) {
                0 if !text.is_empty() => text[at] = self.next() as u8,
                1 => text.truncate(at),
                2 => {
                    let end = (at + self.below(30)).min(text.len());
                    text.drain(at..end);
                }
                3 => {
                    let end = (at + self.below(200)).min(text.len());
                    let again = text[at..end].to_vec();
                    text.splice(at..at, again);
                }
                4 => {
                    let words: [&[u8]; 8] = [
                        b"-9223372036854775808",
                        b"18446744073709551616",
                        b"nan",
                        b"''",
                        b"\n",
                        b"\"",
                        b"0",
                        b" ",
                    ];
                    let word = words[self.below(words.len())];
                    text.splice(at..at, word.iter().copied());
                }
                _ => {
                    let many = vec![self.next() as u8; self.below(40_000)];
                    text.splice(at..at, many);
                }
            }
        }
    }
}

fn still_works(parent: &Parent) {
    eventually("all are gone", || parent.receivers.connected() == 0);
    let mut child = RawChild::accepted(parent, "99999999-9999-9999-9999-999999999999");
    let now = wall();
    child.send(&format!(
        "{CHART}CHART_DEFINITION_END {} {now} {now}\n",
        now - 50
    ));
    child.expect("REPLAY_CHART \"app.x\" ");
}

#[test]
fn spoiled_requests() {
    let parent = Parent::new(Options::default());
    let mut random = Random(0x1234_5678_9abc_def1);
    let good = format!(
        "STREAM {}&ml_capable=1&mc_version=2&tags=&NETDATA_SYSTEM_OS_NAME=x%20y&hops=1&utc_offset=0&timezone=UTC HTTP/1.1\r\nUser-Agent: a/b\r\n\r\n",
        query(RAW)
    );
    for _ in 0..1500 {
        let mut request = good.clone().into_bytes();
        random.spoil(&mut request);
        request.extend_from_slice(b"\r\n\r\n");
        let mut socket = TcpStream::connect(parent.address).unwrap();
        // macOS refuses it once the other side has closed
        socket
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let _ = socket.write_all(&request);
        let _ = socket.shutdown(std::net::Shutdown::Write);
        let _ = socket.read(&mut [0; 1000]);
    }
    still_works(&parent);
}

fn session() -> Vec<u8> {
    let now = wall();
    let (first, before) = (now - 100, now - 1);
    format!(
        "HOST_LABEL a = 1 'b'\nOVERWRITE labels\nFUNCTION GLOBAL \"f\" 10 \"h\" \"top\" \"0xFF\" 100 1\n\
         {CHART}CLABEL 'k' 'v' 1\nCLABEL_COMMIT\nCHART_DEFINITION_END {first} {now} {now}\n\
         RBEGIN 'app.x' {before} {now} {now}\nRSET 'd' 5 'A'\nREND 1 {first} {now} true {first} {now} {now}\n\
         BEGIN2 'app.x' 1 {now} #\nSET2 'd' 5 5 A\nEND2\nBEGIN 'app.x' 1000000\nSET 'd' = 7\nEND\n\
         VARIABLE HOST x = 5\nCLAIMED_ID {RAW} NULL\nJSON STREAM_PATH\n{{\"streaming_path\":[{{\"host_id\":\"{RAW}\"}}]}}\nJSON_PAYLOAD_END\n\
         JSON ML_MODEL\n{{}}\nJSON_PAYLOAD_END\nFUNCTION_RESULT_BEGIN x 200 text/plain 0\nbody\nFUNCTION_RESULT_END\n\
         FUNCTION_DEL GLOBAL \"f\"\n"
    )
    .into_bytes()
}

#[test]
fn spoiled_streams() {
    let parent = Parent::new(Options::default());
    let is_reading = AtomicBool::new(true);
    std::thread::scope(|scope| {
        // others look at the hosts meanwhile
        scope.spawn(|| {
            while is_reading.load(Ordering::Relaxed) {
                for host in parent.hosts.all() {
                    let _ = parent.receivers.status(&host);
                    parent.receivers.tell_child(&host, crate::News::Path);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let workers: Vec<_> = (0..8u64)
            .map(|number| {
                let parent = &parent;
                scope.spawn(move || {
                    let mut random = Random(0x9e37_79b9_7f4a_7c15 ^ (number + 1));
                    let guid = uuid::Uuid::from_u128(0x2000 + u128::from(number)).to_string();
                    for _ in 0..150 {
                        let mut child = RawChild::new(parent, &query(&guid));
                        if !child.is_accepted() {
                            // the last connection is about to end
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        let mut text = session();
                        random.spoil(&mut text);
                        let _ = child.socket.write_all(&text);
                        let _ = child.socket.shutdown(std::net::Shutdown::Write);
                        let _ = child.socket.read_to_end(&mut Vec::new());
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        is_reading.store(false, Ordering::Relaxed);
    });
    still_works(&parent);
}

/// The frames of all compressions, spoiled before they are decompressed.
#[test]
fn spoiled_frames() {
    use nd_stream_proto::{Capabilities, compression::StreamEncoder};
    let parent = Parent::new(Options::default());
    let mut random = Random(77);
    let kinds = [
        Capabilities::ZSTD,
        Capabilities::LZ4,
        Capabilities::GZIP,
        Capabilities::BROTLI,
    ];
    let plain = super::parent::raw_capabilities();
    for round in 0..300 {
        let kind = kinds[round % kinds.len()];
        let ask = query(RAW).replace(&plain.to_string(), &(plain | kind.bits()).to_string());
        let mut child = RawChild::new(&parent, &ask);
        if !child.is_accepted() {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let mut encoder = StreamEncoder::new(kind, &Default::default())
            .unwrap()
            .unwrap();
        let mut wire = Vec::new();
        for _ in 0..3 {
            encoder.encode(&session(), &mut wire).unwrap();
        }
        random.spoil(&mut wire);
        let _ = child.socket.write_all(&wire);
        let _ = child.socket.shutdown(std::net::Shutdown::Write);
        let _ = child.socket.read_to_end(&mut Vec::new());
    }
    still_works(&parent);
}
