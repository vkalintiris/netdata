//! The protocol engine. The removal and decompression cases are those of the C unit tests in
//! `websocket-thread.c` and `websocket-compression.c`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nd_test::wait_until_async;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

use zlib_rs::{Deflate, DeflateFlush};

use super::compression::{Decompressor, InflateFailure, Options};
use super::engine::{Engine, Limits, State};
use super::{Accepted, Callbacks, Clients, Message, Sender, Session, Timers, serve};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

struct Recorder(Log);

impl Session for Recorder {
    fn on_message(&mut self, ws: &Sender, message: Message) {
        self.0.0.lock().unwrap().push(match &message {
            Message::Text(t) => format!("text {t}"),
            Message::Binary(b) => format!("binary {}", b.len()),
        });
        ws.send(message);
    }

    fn on_close(&mut self, _ws: &Sender, reason: &str) {
        self.0.0.lock().unwrap().push(format!("close {reason}"));
    }

    fn on_disconnect(&mut self) {
        self.0.0.lock().unwrap().push("disconnect".into());
    }
}

const OPTIONS: Options = Options {
    client_no_context_takeover: false,
    client_window_bits: 15,
    server_window_bits: 15,
};

fn engine(compressed: bool) -> (Engine, Log) {
    let log = Log::default();
    let limits = Limits {
        max_outbound_frame: 1024,
        max_inbound_message: 4096,
    };
    let compression = compressed.then_some(OPTIONS);
    let session = Box::new(Recorder(log.clone()));
    let (engine, _) = Engine::new(compression, limits, Some(session));
    (engine, log)
}

/// A masked client frame.
fn frame(first: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    if payload.len() < 126 {
        out.push(0x80 | payload.len() as u8);
    } else {
        out.push(0x80 | 126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    let key = [1u8, 2, 3, 4];
    out.extend_from_slice(&key);
    out.extend(payload.iter().zip(key.iter().cycle()).map(|(b, k)| b ^ k));
    out
}

fn close_frame(code: u16, reason: &str) -> Vec<u8> {
    let mut out = vec![0x88, 2 + reason.len() as u8];
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(reason.as_bytes());
    out
}

impl Engine {
    fn receive(&mut self, bytes: &[u8]) {
        self.push(bytes);
        self.process();
    }
}

fn entries(log: &Log) -> Vec<String> {
    log.0.lock().unwrap().clone()
}

#[test]
fn a_message_in_fragments_with_a_ping_between() {
    let (mut engine, log) = engine(false);
    let mut bytes = frame(0x01, b"hel");
    bytes.extend(frame(0x89, b"p"));
    bytes.extend(frame(0x80, b"lo"));
    // one byte at a time
    for b in bytes {
        engine.receive(&[b]);
    }
    assert_eq!(entries(&log), ["text hello"]);
    assert_eq!(engine.out, b"\x8a\x01p\x81\x05hello");
}

#[test]
fn large_answers_are_fragmented() {
    let (mut engine, _) = engine(false);
    engine.receive(&frame(0x82, &[7; 3000]));
    assert_eq!(engine.out[..4], [0x02, 126, 4, 0]);
    assert_eq!(engine.out[1028], 0x00);
    assert_eq!(engine.out[2056..2058], [0x80, 126]);
    assert_eq!(engine.out.len(), 3000 + 3 * 4);
}

#[test]
fn only_the_first_close_frame_counts() {
    let (mut engine, log) = engine(false);
    engine.receive(&b"\x88\x01A".repeat(64));
    assert!(engine.remove);
    assert_eq!(engine.out, close_frame(1002, "Invalid payload length"));
    engine.disconnect();
    assert_eq!(
        entries(&log),
        ["close Invalid payload length", "disconnect"]
    );
    assert_eq!(engine.out, close_frame(1002, "Invalid payload length"));
}

#[test]
fn a_client_close_is_echoed() {
    let (mut engine, _) = engine(false);
    let mut payload = 1000u16.to_be_bytes().to_vec();
    payload.extend_from_slice(b"bye");
    engine.receive(&frame(0x88, &payload));
    assert_eq!(engine.out, close_frame(1000, "bye"));
    assert_eq!(engine.state, State::ClosingClient);
    assert!(engine.remove);
}

#[test]
fn protocol_errors() {
    let cases: [(Vec<u8>, u16, &str); 8] = [
        (frame(0xa1, b"x"), 1002, "RSV2 bit set"),
        (frame(0xc1, b"x"), 1002, "RSV1 bit set without compression"),
        (
            frame(0x80, b"x"),
            1002,
            "Continuation frame without initial frame",
        ),
        (frame(0x09, b""), 1002, "Fragmented control frame"),
        (
            frame(0x89, &[0; 126]),
            1002,
            "Control frame payload too large",
        ),
        (frame(0x83, b""), 1002, "Unknown opcode"),
        (
            frame(0x88, &999u16.to_be_bytes()),
            1002,
            "Invalid close code",
        ),
        (frame(0x82, &[0; 4097]), 1009, "Message too large"),
    ];
    for (bytes, code, reason) in cases {
        let (mut engine, _) = engine(false);
        engine.receive(&bytes);
        assert_eq!(engine.out, close_frame(code, reason), "{reason}");
        assert!(engine.remove, "{reason}");
    }
}

#[test]
fn a_huge_frame_is_refused_from_its_header() {
    let (mut engine, _) = engine(false);
    let mut header = vec![0x82, 127];
    header.extend_from_slice(&(20u64 * 1024 * 1024).to_be_bytes());
    engine.receive(&header);
    assert_eq!(engine.out, close_frame(1009, "Frame too large"));
}

#[test]
fn invalid_text_closes() {
    let (mut engine, _) = engine(false);
    engine.receive(&frame(0x81, b"\xff"));
    assert_eq!(
        engine.out,
        close_frame(1007, "Invalid UTF-8 data in text message")
    );
    assert!(engine.remove);
}

/// Deflates like a client: one sync flushed message without its tail, or a final block.
fn deflate(compressor: &mut Deflate, data: &[u8], flush: DeflateFlush) -> Vec<u8> {
    let mut out = vec![0; data.len() + data.len() / 8 + 1024];
    let before = compressor.total_out();
    compressor.compress(data, &mut out, flush).unwrap();
    out.truncate((compressor.total_out() - before) as usize);
    if flush == DeflateFlush::SyncFlush {
        out.truncate(out.len() - 4);
    }
    out
}

fn random(len: usize) -> Vec<u8> {
    let mut x = 0x2545_f491_4f6c_dd1du64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

#[test]
fn decompression_limits() {
    const MIB: usize = 1024 * 1024;
    let mut client = Deflate::new(6, false, 15);
    let mut server = Decompressor::new(OPTIONS);
    let mut send = |data: &[u8], limit, server: &mut Decompressor| {
        server.decompress(&deflate(&mut client, data, DeflateFlush::SyncFlush), limit)
    };

    let small = random(4096);
    assert_eq!(send(&small, usize::MAX, &mut server).unwrap(), small);
    // 4 MiB of zeros inflate more than a hundredfold
    let bomb = vec![0; 4 * MIB];
    assert_eq!(
        send(&bomb, usize::MAX, &mut server),
        Err(InflateFailure::TooLarge)
    );

    // a large message first does not raise the bound for the next one
    let mut client = Deflate::new(6, false, 15);
    let mut server = Decompressor::new(OPTIONS);
    let big = random(4 * MIB);
    let data = deflate(&mut client, &big, DeflateFlush::SyncFlush);
    assert_eq!(server.decompress(&data, usize::MAX).unwrap(), big);
    let data = deflate(&mut client, &bomb, DeflateFlush::SyncFlush);
    assert_eq!(
        server.decompress(&data, usize::MAX),
        Err(InflateFailure::TooLarge)
    );

    // up to 1 MiB any ratio passes
    let mut client = Deflate::new(6, false, 15);
    let data = deflate(&mut client, &bomb[..MIB], DeflateFlush::SyncFlush);
    assert_eq!(
        Decompressor::new(OPTIONS)
            .decompress(&data, usize::MAX)
            .unwrap()
            .len(),
        MIB
    );

    for flush in [DeflateFlush::SyncFlush, DeflateFlush::Finish] {
        for (len, fits) in [(64 * 1024, true), (64 * 1024 + 1, false)] {
            let mut client = Deflate::new(6, false, 15);
            let data = deflate(&mut client, &random(len), flush);
            let got = Decompressor::new(OPTIONS).decompress(&data, 64 * 1024);
            assert_eq!(got.is_ok(), fits, "{flush:?} {len}");
        }
    }
    assert_eq!(
        Decompressor::new(OPTIONS).decompress(&[], 10),
        Ok(Vec::new())
    );
}

#[test]
fn compressed_round_trip() {
    let (mut engine, log) = engine(true);
    let text = "netdata ".repeat(100);
    let mut client = Deflate::new(6, false, 15);
    // twice: the client keeps its context, the server resets its own
    for _ in 0..2 {
        let data = deflate(&mut client, text.as_bytes(), DeflateFlush::SyncFlush);
        engine.receive(&frame(0xc1, &data));
        assert_eq!(engine.out[0], 0xc1);
        let answer = engine.out.split_off(2);
        engine.out.clear();
        assert_eq!(
            Decompressor::new(OPTIONS)
                .decompress(&answer, usize::MAX)
                .unwrap(),
            text.as_bytes()
        );
    }
    assert_eq!(entries(&log).len(), 2);
    // below 64 bytes nothing is compressed
    engine.receive(&frame(0x81, b"hi"));
    assert_eq!(engine.out, b"\x81\x02hi");
}

#[test]
fn corrupt_compressed_data_keeps_the_connection_until_the_answer() {
    let (mut engine, _) = engine(true);
    engine.receive(&frame(0xc1, &[0xff; 8]));
    assert_eq!(engine.out, close_frame(1011, "Decompression failed"));
    assert_eq!(engine.state, State::ClosingServer);
    assert!(!engine.remove);
}

/// Answers any message with four of 8 MiB, noting what `send()` said.
struct Flood(Arc<Mutex<Vec<bool>>>);

impl Session for Flood {
    fn on_message(&mut self, ws: &Sender, _: Message) {
        for _ in 0..4 {
            let sent = ws.send(Message::Text("x".repeat(8 << 20)));
            self.0.lock().unwrap().push(sent);
        }
    }
}

#[test]
fn the_backlog_counts_the_bytes_on_the_wire() {
    for (compression, results, dropped) in [
        (Some(OPTIONS), [true; 4], false),
        // as the C buffer of 20 MiB: two fit, the third drops the client
        (None, [true, true, false, false], true),
    ] {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let limits = Limits {
            max_outbound_frame: 4 << 20,
            max_inbound_message: 4096,
        };
        let session = Box::new(Flood(sent.clone()));
        let (mut engine, _) = Engine::new(compression, limits, Some(session));
        engine.receive(&frame(0x81, b"go"));
        assert_eq!(*sent.lock().unwrap(), results);
        assert_eq!(engine.remove, dropped);
        assert!(engine.out.len() < super::engine::MAX_BACKLOG);
    }
}

/// Serves a `Recorder` over a pipe that holds 1 KiB in each direction.
fn served(timers: Timers) -> (tokio::io::DuplexStream, Log, watch::Sender<bool>) {
    let (client, server) = tokio::io::duplex(1024);
    let log = Log::default();
    let limits = Limits {
        max_outbound_frame: 1 << 20,
        max_inbound_message: 1 << 20,
    };
    let session = Box::new(Recorder(log.clone()));
    let (engine, sender) = Engine::new(None, limits, Some(session));
    let accepted = Accepted {
        response: Vec::new(),
        engine,
        sender,
    };
    let (stop, stopped) = watch::channel(false);
    let clients = Clients::default();
    let served = serve(
        server,
        accepted,
        clients,
        stopped,
        timers,
        Callbacks::Runtime,
        crate::memory::Memory::new(1 << 30).share(&"a".into()),
    );
    tokio::spawn(served);
    (client, log, stop)
}

#[tokio::test(start_paused = true)]
async fn a_slow_reader_is_neither_dropped_nor_deaf() {
    let (mut client, log, _stop) = served(Timers::default());
    let big = vec![7; 60_000];
    client.write_all(&frame(0x82, &big)).await.unwrap();
    // the echo cannot be written yet, and this is read all the same
    client.write_all(&frame(0x81, b"more")).await.unwrap();
    wait_until_async("both messages", || entries(&log).len() == 2).await;
    // far longer than any write could be allowed to take
    tokio::time::sleep(Duration::from_secs(600)).await;
    let mut got = vec![0; 4 + big.len()];
    client.read_exact(&mut got).await.unwrap();
    assert_eq!(got[4..], big);
}

#[tokio::test]
async fn a_client_that_closes_gets_the_pending_answers() {
    let (mut client, _log, _stop) = served(Timers::default());
    let big = vec![7; 60_000];
    client.write_all(&frame(0x82, &big)).await.unwrap();
    let close = frame(0x88, &1000u16.to_be_bytes());
    client.write_all(&close).await.unwrap();
    let mut got = Vec::new();
    client.read_to_end(&mut got).await.unwrap();
    assert_eq!(got.len(), 4 + big.len() + 4);
    assert_eq!(got[got.len() - 4..], close_frame(1000, ""));
}

/// Activity is measured with the clock of tokio, which these tests move by hand.
#[tokio::test(start_paused = true)]
async fn idle_clients_are_pinged_and_closed() {
    let (mut client, log, _stop) = served(Timers::default());
    let start = tokio::time::Instant::now();
    let mut ping = [0; 2];
    client.read_exact(&mut ping).await.unwrap();
    // checked every 30 s, pinged after more than 60 s of silence
    assert_eq!((ping, start.elapsed().as_secs()), ([0x89, 0], 90));
    let mut rest = Vec::new();
    client.read_to_end(&mut rest).await.unwrap();
    let close = close_frame(1001, "Timeout - no activity");
    assert!(rest.ends_with(&close));
    // closed after more than 30 min, and dropped at the next check for not answering
    assert_eq!(start.elapsed().as_secs(), 1860);
    assert_eq!(entries(&log), ["close Timeout - no activity", "disconnect"]);
}

/// Takes one message at a time.
struct Narrow {
    full: Arc<std::sync::atomic::AtomicBool>,
    log: Log,
}

impl Session for Narrow {
    fn on_message(&mut self, _: &Sender, message: Message) {
        self.full.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Message::Text(text) = message {
            self.log.0.lock().unwrap().push(text);
        }
    }

    fn full(&self) -> bool {
        self.full.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[tokio::test]
async fn a_full_session_gets_nothing_until_it_wakes() {
    let (mut client, server) = tokio::io::duplex(1024);
    let (full, log) = (Arc::default(), Log::default());
    let limits = Limits {
        max_outbound_frame: 1024,
        max_inbound_message: 4096,
    };
    let session = Narrow {
        full: Arc::clone(&full),
        log: log.clone(),
    };
    let (engine, sender) = Engine::new(None, limits, Some(Box::new(session)));
    let accepted = Accepted {
        response: Vec::new(),
        engine,
        sender: sender.clone(),
    };
    let (_stop, stopped) = watch::channel(false);
    let share = crate::memory::Memory::new(1 << 30).share(&"a".into());
    let served = serve(
        server,
        accepted,
        Clients::default(),
        stopped,
        Timers::default(),
        Callbacks::Runtime,
        share,
    );
    tokio::spawn(served);
    let mut bytes = frame(0x81, b"a");
    bytes.extend(frame(0x81, b"b"));
    client.write_all(&bytes).await.unwrap();
    // more than the pipe holds, so somebody has to read
    let writing = tokio::spawn(async move {
        client.write_all(&frame(0x81, &[b'c'; 3000])).await.unwrap();
        client
    });
    for n in 1..=3 {
        wait_until_async("the next message", || entries(&log).len() >= n).await;
        // a further one may not be seen in this time, but without a fault there is none
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(entries(&log).len(), n);
        // what is sent goes out all the same
        assert!(sender.send(Message::Text("x".into())));
        full.store(false, std::sync::atomic::Ordering::SeqCst);
        sender.wake();
    }
    let mut client = writing.await.unwrap();
    let mut got = [0; 9];
    client.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"\x81\x01x\x81\x01x\x81\x01x");
}

#[test]
fn only_what_calls_the_session_needs_a_thread() {
    let (mut engine, _) = engine(false);
    let message = frame(0x81, b"hello");
    let mut bytes = frame(0x89, b"p");
    bytes.extend(&message[..message.len() - 1]);
    engine.push(&bytes);
    assert!(!engine.needs_thread());
    engine.process();
    assert_eq!(engine.held(), message.len() - 1 + 3);
    engine.push(&message[message.len() - 1..]);
    assert!(engine.needs_thread());
    engine.process();
    engine.push(&close_frame(1000, ""));
    assert!(engine.needs_thread());
}

#[tokio::test]
async fn a_client_that_does_not_read_gives_way() {
    const WINDOW: Duration = Duration::from_millis(100);
    let (client, server) = tokio::io::duplex(1024);
    let limits = Limits {
        max_outbound_frame: 1 << 20,
        max_inbound_message: 4096,
    };
    let session = Box::new(Recorder(Log::default()));
    let (engine, sender) = Engine::new(None, limits, Some(session));
    let accepted = Accepted {
        response: Vec::new(),
        engine,
        sender: sender.clone(),
    };
    let (_stop, stopped) = watch::channel(false);
    let memory = crate::memory::Memory::with(200_000, WINDOW);
    let share = memory.share(&"a".into());
    let served = tokio::spawn(serve(
        server,
        accepted,
        Clients::default(),
        stopped,
        Timers::default(),
        Callbacks::Runtime,
        share,
    ));
    assert!(sender.send(Message::Binary(vec![7; 150_000])));
    wait_until_async("the message to take memory", || memory.used() > 140_000).await;
    tokio::time::sleep(2 * WINDOW).await;
    // as long as nobody needs the memory it stays
    assert!(memory.used() > 140_000 && !served.is_finished());
    assert!(memory.share(&"b".into()).grow(100_000));
    let served = tokio::time::timeout(nd_test::LIMIT, served).await;
    served.expect("the client has to give way").unwrap();
    assert_eq!(memory.used(), 0);
    drop(client);
}

/// Answers each message with much more than it took to ask.
struct Large(Arc<AtomicUsize>);

impl Session for Large {
    fn on_message(&mut self, ws: &Sender, _: Message) {
        self.0.fetch_add(1, Ordering::Relaxed);
        ws.send(Message::Binary(vec![0; 256 * 1024]));
    }
}

#[test]
fn a_client_that_does_not_take_its_answers_gets_no_more_worked_on() {
    let worked = Arc::new(AtomicUsize::new(0));
    let limits = Limits {
        max_outbound_frame: 1024 * 1024,
        max_inbound_message: 4096,
    };
    let (mut engine, _) = Engine::new(None, limits, Some(Box::new(Large(worked.clone()))));
    for _ in 0..10 {
        engine.push(&frame(0x81, b"more"));
    }
    engine.process();
    engine.process();
    assert_eq!(worked.load(Ordering::Relaxed), 1);
    // what waits is one answer and the requests, which are still read
    assert!(engine.held() < 300 * 1024, "{}", engine.held());
    assert!(!engine.needs_thread() && engine.reads());

    // the client takes it: the next one is worked on, and the empty buffer is not kept
    engine.advance(engine.out.len());
    assert!(engine.out.capacity() <= 64 * 1024);
    assert!(engine.needs_thread());
    engine.process();
    assert_eq!(worked.load(Ordering::Relaxed), 2);

    // of one that is dropped nothing waits for the thread that ends the session
    engine.discard();
    assert_eq!((engine.held(), engine.out.capacity()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_client_that_ends_its_sending_while_behind_gets_all_its_answers() {
    let worked = Arc::new(AtomicUsize::new(0));
    let (mut client, server) = tokio::io::duplex(1024);
    let limits = Limits {
        max_outbound_frame: 1 << 20,
        max_inbound_message: 1 << 20,
    };
    let (engine, sender) = Engine::new(None, limits, Some(Box::new(Large(worked.clone()))));
    let accepted = Accepted {
        response: Vec::new(),
        engine,
        sender,
    };
    let (_stop, stopped) = watch::channel(false);
    tokio::spawn(serve(
        server,
        accepted,
        Clients::default(),
        stopped,
        Timers::default(),
        Callbacks::Runtime,
        crate::memory::Memory::new(1 << 30).share(&"a".into()),
    ));
    for _ in 0..10 {
        client.write_all(&frame(0x81, b"more")).await.unwrap();
    }
    client.shutdown().await.unwrap();

    let mut got = Vec::new();
    client.read_to_end(&mut got).await.unwrap();
    // ten binary frames of 256 KiB, each with a header of 10 bytes, and the close frame
    assert!(got.len() > 10 * (256 * 1024 + 10), "{}", got.len());
    assert_eq!(worked.load(Ordering::Relaxed), 10);
}
