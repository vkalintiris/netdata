// SPDX-License-Identifier: GPL-3.0-or-later
//! The behaviours pinned by `mqtt_ng_unittest()` and `mqtt_wss_client_timeout_unittest()`.

use super::*;
use crate::mqtt::packet::Publish;

const LIMITS: Limits = Limits {
    buffer_initial: 1024 * 1024,
    buffer_max: 25 * 1024 * 1024,
    ack_timeout: Duration::from_secs(60),
    ping_timeout: Duration::from_secs(60),
};

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// Writes everything that may be written, `step` bytes at a time.
fn drain(session: &mut Session, step: usize, now: Instant) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(piece) = session.next_piece() {
        let n = piece.len().min(step);
        out.extend_from_slice(&piece[..n]);
        session.advance(n, now);
    }
    out
}

fn connack(reason: u8, maximum_packet_size: Option<u32>) -> Incoming {
    Incoming::ConnAck {
        reason,
        maximum_packet_size,
        receive_maximum: None,
    }
}

/// A connection that the server accepts, also in place of an earlier one.
fn connect(session: &mut Session, maximum_packet_size: Option<u32>, now: Instant) {
    session.connect(vec![0x10, 0], secs(60), now);
    drain(session, 100, now);
    session
        .receive(connack(0, maximum_packet_size), now)
        .unwrap();
}

fn connected_with(limits: Limits, maximum_packet_size: Option<u32>) -> (Session, Instant) {
    let now = Instant::now();
    let mut session = Session::new(limits, now);
    connect(&mut session, maximum_packet_size, now);
    (session, now)
}

fn connected() -> (Session, Instant) {
    connected_with(LIMITS, None)
}

fn incoming(topic: Option<&str>, alias: Option<u16>, qos: u8) -> Incoming {
    Incoming::Publish(Publish {
        topic: topic.map(str::to_string),
        qos,
        packet_id: if qos > 0 { 1 } else { 0 },
        alias,
        payload: Bytes::from_static(b"x"),
    })
}

fn topic_of(received: Result<Received, ReceiveError>) -> String {
    match received {
        Ok(Received::Message { topic, .. }) => topic,
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_the_connect_goes_out_before_connack() {
    let now = Instant::now();
    let mut session = Session::new(LIMITS, now);
    session.connect(vec![0x10, 0], secs(60), now);
    assert_eq!(
        session.publish("t", Bytes::new(), now),
        Err(PublishError::Offline)
    );
    assert_eq!(session.subscribe("t", now), Err(PublishError::Offline));
    assert_eq!(drain(&mut session, 1, now), [0x10, 0]);
    assert_eq!(
        session.receive(incoming(Some("t"), None, 1), now),
        Err(ReceiveError::Protocol(
            "PUBLISH while the session is not established"
        ))
    );
    assert_eq!(drain(&mut session, 100, now), []);

    session.connect(vec![0x10, 0], secs(60), now);
    assert_eq!(
        session.receive(connack(0x86, None), now),
        Err(ReceiveError::Refused(0x86))
    );
    assert!(!session.is_connected());

    let (mut session, now) = connected();
    assert_eq!(
        session.receive(connack(0, None), now),
        Err(ReceiveError::Protocol("unexpected CONNACK"))
    );
}

#[test]
fn aliases_from_the_server_are_kept_and_wrong_ones_refused() {
    let (mut session, now) = connected();
    assert_eq!(
        topic_of(session.receive(incoming(Some("alias300"), Some(300), 1), now)),
        "alias300"
    );
    assert_eq!(
        topic_of(session.receive(incoming(None, Some(300), 0), now)),
        "alias300"
    );
    assert_eq!(drain(&mut session, 100, now), [0x40, 2, 0, 1]);

    for (topic, alias, qos) in [
        (None, None, 1),
        (None, None, 0),
        (Some("t"), Some(0), 1),
        (Some("b"), Some(300), 1),
        (None, Some(5), 1),
        (Some("t"), None, 2),
    ] {
        let result = session.receive(incoming(topic, alias, qos), now);
        assert!(
            matches!(result, Err(ReceiveError::Protocol(_))),
            "{alias:?}"
        );
        // and nothing is acknowledged
        assert_eq!(drain(&mut session, 100, now), []);
    }
}

#[test]
fn aliases_to_the_server_announce_the_topic_once() {
    let (mut session, now) = connected();
    assert_eq!(session.set_topic_alias("t/a"), Some(1));
    assert_eq!(session.set_topic_alias("t/b"), Some(2));
    assert_eq!(session.set_topic_alias("t/a"), Some(1));

    session
        .publish("t/a", Bytes::from_static(b"1"), now)
        .unwrap();
    assert_eq!(
        drain(&mut session, 100, now),
        [0x32, 12, 0, 3, b't', b'/', b'a', 0, 1, 3, 0x23, 0, 1, b'1']
    );
    session
        .publish("t/a", Bytes::from_static(b"2"), now)
        .unwrap();
    assert_eq!(
        drain(&mut session, 100, now),
        [0x32, 9, 0, 0, 0, 2, 3, 0x23, 0, 1, b'2']
    );

    // aliases last one connection
    connect(&mut session, None, now);
    session.publish("t/a", Bytes::new(), now).unwrap();
    assert_eq!(
        drain(&mut session, 100, now),
        [0x32, 8, 0, 3, b't', b'/', b'a', 0, 3, 0]
    );
}

#[test]
fn a_refused_publish_does_not_announce_the_alias() {
    let (mut session, now) = connected_with(LIMITS, Some(100));
    session.set_topic_alias("t");
    assert_eq!(
        session.publish("t", Bytes::from(vec![0; 100]), now),
        Err(PublishError::TooBig)
    );
    session.publish("t", Bytes::new(), now).unwrap();
    assert_eq!(drain(&mut session, 100, now)[2..5], [0, 1, b't']);
}

#[test]
fn the_server_limit_counts_a_margin_and_resets_on_connect() {
    let (mut session, now) = connected_with(LIMITS, Some(100));
    // 64 + 2 + 1 + 2 + 1 + payload
    assert!(session.publish("t", Bytes::from(vec![0; 30]), now).is_ok());
    assert_eq!(
        session.publish("t", Bytes::from(vec![0; 31]), now),
        Err(PublishError::TooBig)
    );
    connect(&mut session, None, now);
    assert!(session.publish("t", Bytes::from(vec![0; 31]), now).is_ok());
}

#[test]
fn the_send_buffer_grows_to_its_maximum_and_no_further() {
    let limits = Limits {
        buffer_initial: 200,
        buffer_max: 1000,
        ..LIMITS
    };
    let (mut session, now) = connected_with(limits, None);
    let mut ids = Vec::new();
    while let Ok(id) = session.publish("topic", Bytes::from(vec![0; 4096]), now) {
        ids.push(id);
    }
    assert_eq!(
        session.publish("topic", Bytes::new(), now),
        Err(PublishError::BufferFull)
    );
    let stats = session.stats(now);
    assert_eq!(stats.tx_buffer_size, 1000);
    assert!(stats.tx_buffer_used <= 1000 && stats.tx_buffer_used + 200 > 1000);
    assert_eq!(stats.packets_waiting_puback, ids.len() as u64);

    drain(&mut session, 1000, now);
    // sent packets stay until their PUBACK
    assert_eq!(session.stats(now).tx_buffer_used, stats.tx_buffer_used);
    for id in ids {
        session.receive(Incoming::PubAck(id), now).unwrap();
    }
    assert_eq!(session.stats(now).tx_buffer_used, 0);
}

#[test]
fn an_acknowledgement_is_for_a_written_packet_and_counts_once() {
    let (mut session, now) = connected();
    let id = session
        .publish("t", Bytes::from_static(b"abc"), now)
        .unwrap();
    assert!(session.receive(Incoming::PubAck(id), now).is_err());
    session.next_piece();
    session.advance(3, now);
    assert!(session.receive(Incoming::PubAck(id), now).is_err());
    drain(&mut session, 100, now);
    assert_eq!(
        session.receive(Incoming::PubAck(id), now + secs(2)),
        Ok(Received::PubAck {
            packet_id: id,
            latency: secs(2)
        })
    );
    assert_eq!(session.stats(now).publish_latency_us, 2_000_000);
    assert_eq!(session.stats(now).packets_waiting_puback, 0);
    assert!(session.receive(Incoming::PubAck(id), now).is_err());

    session.subscribe("s", now).unwrap();
    let id = session.last_packet_id;
    drain(&mut session, 100, now);
    assert_eq!(
        session.receive(Incoming::SubAck(id), now + secs(3)),
        Ok(Received::SubAck { latency: secs(3) })
    );
}

#[test]
fn packet_ids_skip_zero_and_pending_ids() {
    let (mut session, now) = connected();
    session.last_packet_id = u16::MAX - 2;
    let ids: Vec<_> = (0..4)
        .map(|_| session.publish("t", Bytes::new(), now).unwrap())
        .collect();
    assert_eq!(ids, [u16::MAX - 1, u16::MAX, 1, 2]);
    session.last_packet_id = u16::MAX;
    assert_eq!(session.publish("t", Bytes::new(), now), Ok(3));
}

#[test]
fn an_overdue_puback_is_a_timeout_not_an_ack() {
    let (mut session, now) = connected();
    let id = session.publish("t", Bytes::new(), now).unwrap();
    drain(&mut session, 100, now);
    session.sweep(now + secs(61));
    let stats = session.stats(now);
    assert_eq!(stats.packets_timed_out, 1);
    assert_eq!(stats.packets_waiting_puback, 0);
    assert_eq!(stats.publish_latency_us, 0);
    assert_eq!(stats.tx_buffer_used, 0);
    // the late PUBACK is for an unknown id
    assert!(session.receive(Incoming::PubAck(id), now).is_err());
}

#[test]
fn the_puback_wait_starts_when_the_packet_is_written() {
    let (mut session, now) = connected();
    session.sweep(now);
    session.publish("t", Bytes::new(), now).unwrap();

    // never written: deferred, however old
    session.sweep(now + secs(600));
    assert_eq!(session.stats(now).packets_timed_out, 0);

    // written shortly before a sweep: gets the rest of its window
    drain(&mut session, 100, now + secs(655));
    session.sweep(now + secs(660));
    assert_eq!(session.stats(now).packets_timed_out, 0);
    session.sweep(now + secs(719));
    assert_eq!(session.stats(now).packets_timed_out, 0);
    session.sweep(now + secs(720));
    assert_eq!(session.stats(now).packets_timed_out, 1);
}

#[test]
fn a_ping_is_due_before_the_keepalive_ends_and_expires_without_an_answer() {
    let (mut session, now) = connected();
    let due = now + secs(45);
    assert_eq!(
        session.ping_action(due - Duration::from_micros(1), None),
        (PingAction::None, Some(due))
    );
    assert_eq!(session.ping_action(due, None).0, PingAction::Send);

    session.ping(due);
    assert_eq!(drain(&mut session, 100, due + secs(5)), packet::PINGREQ);
    // the deadline counts from the write, whatever is written meanwhile
    let expiry = due + secs(65);
    assert_eq!(
        session.ping_action(expiry - Duration::from_micros(1), Some(expiry)),
        (PingAction::None, Some(expiry))
    );
    assert_eq!(
        session.ping_action(expiry, Some(expiry)).0,
        PingAction::Expired
    );

    assert_eq!(
        session.receive(Incoming::PingResp, due + secs(6)),
        Ok(Received::PingResp { latency: secs(1) })
    );
    assert_eq!(
        session.receive(Incoming::PingResp, due + secs(6)),
        Ok(Received::Nothing)
    );
}

#[test]
fn a_ping_queued_behind_a_progressing_write_does_not_expire() {
    let (mut session, now) = connected();
    session
        .publish("t", Bytes::from(vec![7; 100]), now)
        .unwrap();
    session.next_piece();
    session.advance(1, now);
    session.ping(now);
    let write = now + secs(600);
    assert_eq!(
        session.ping_action(write + secs(59), Some(write)).0,
        PingAction::None
    );
    assert_eq!(
        session.ping_action(write + secs(60), Some(write)).0,
        PingAction::Expired
    );
    assert_eq!(
        session.ping_action(now + secs(60), None).0,
        PingAction::Expired
    );
    // the PINGREQ follows the packet being written
    let written = drain(&mut session, 7, now);
    assert!(written.ends_with(&[7, 0xc0, 0x00]));
}

#[test]
fn a_ping_jumps_the_queue_at_a_packet_boundary() {
    let (mut session, now) = connected();
    session.publish("t", Bytes::new(), now).unwrap();
    session.ping(now);
    assert_eq!(drain(&mut session, 100, now)[..3], [0xc0, 0x00, 0x32]);
    assert_eq!(session.stats(now).tx_messages_queued, 0);
    assert_eq!(session.stats(now).tx_messages_sent, 3);
}

#[test]
fn after_a_server_disconnect_nothing_moves() {
    let (mut session, now) = connected();
    assert_eq!(
        session.receive(Incoming::Disconnect(0x8e), now),
        Ok(Received::ServerDisconnect { reason: 0x8e })
    );
    assert_eq!(
        session.publish("t", Bytes::new(), now),
        Err(PublishError::Offline)
    );
    assert_eq!(
        session.receive(incoming(Some("t"), None, 1), now),
        Ok(Received::Nothing)
    );
    assert_eq!(drain(&mut session, 100, now), []);
}

#[test]
fn the_statistics_tell_what_waits_and_how_long() {
    let (mut session, now) = connected();
    session.publish("t", Bytes::from(vec![0; 50]), now).unwrap();
    session.next_piece();
    session.advance(2, now);
    session.publish("t", Bytes::new(), now + secs(1)).unwrap();
    let stats = session.stats(now + secs(3));
    assert_eq!(stats.tx_bytes_queued, 58 - 2 + 8);
    assert_eq!(stats.tx_messages_queued, 2);
    assert_eq!(stats.max_partial_wait_us, 3_000_000);
    assert_eq!(stats.max_unsent_wait_us, 2_000_000);
    assert_eq!(stats.max_send_queue_wait_us, 3_000_000);
    assert_eq!(stats.max_puback_wait_us, 0);
}

// Made with a C program that includes mqtt_ng.c, links it with libnetdata and prints what its
// send callback receives for the same calls.
#[test]
fn the_bytes_are_those_of_c() {
    let now = Instant::now();
    let mut session = Session::new(LIMITS, now);
    let connect = packet::connect(&packet::Connect {
        client_id: "cid",
        username: Some("user"),
        password: Some("pw"),
        will: Some(("w/t", b"bye")),
        keepalive: 60,
    })
    .unwrap();
    session.connect(connect, secs(60), now);
    assert_eq!(
        drain(&mut session, 100, now),
        b"\x10\x28\x00\x04MQTT\x05\xd6\x00\x3c\x03\x22\xff\xff\x00\x03cid\x00\
          \x00\x03w/t\x00\x03bye\x00\x04user\x00\x02pw"
    );
    session.receive(connack(0, None), now).unwrap();

    session.subscribe("in/box", now).unwrap();
    assert_eq!(
        drain(&mut session, 100, now),
        b"\x82\x0c\x00\x01\x00\x00\x06in/box\x09"
    );
    session.set_topic_alias("a/b");
    let mut publish = |topic: &str, payload: &'static str| {
        session
            .publish(topic, Bytes::from_static(payload.as_bytes()), now)
            .unwrap();
        drain(&mut session, 100, now)
    };
    assert_eq!(
        publish("a/b", "one"),
        b"\x32\x0e\x00\x03a/b\x00\x02\x03\x23\x00\x01one"
    );
    assert_eq!(
        publish("a/b", "two"),
        b"\x32\x0b\x00\x00\x00\x03\x03\x23\x00\x01two"
    );
    assert_eq!(publish("x", "three"), b"\x32\x0b\x00\x01x\x00\x04\x00three");

    let mut input = bytes::BytesMut::from(&b"\x32\x08\x00\x01t\x00\x07\x00hi"[..]);
    let inbound = packet::decode(&mut input).unwrap().unwrap();
    session.receive(inbound, now).unwrap();
    assert_eq!(drain(&mut session, 100, now), b"\x40\x02\x00\x07");

    session.ping(now);
    assert_eq!(drain(&mut session, 100, now), b"\xc0\x00");
    session.disconnect(now);
    assert_eq!(drain(&mut session, 100, now), b"\xe0\x00");
}

/// `mqtt_wss_client_ping_action()` keeps its `mqtt_connected` after the server's DISCONNECT.
#[test]
fn the_keepalive_outlives_a_server_disconnect() {
    let (mut session, now) = connected();
    session.receive(Incoming::Disconnect(0), now).unwrap();
    let due = now + secs(45);
    assert_eq!(session.ping_action(due, None).0, PingAction::Send);
    session.ping(due);
    assert_eq!(session.next_piece(), None);
    assert_eq!(
        session.ping_action(due + secs(60), None).0,
        PingAction::Expired
    );
}

/// C times every PINGRESP from the last PINGREQ written, also one that arrives too late.
#[test]
fn a_late_pingresp_is_still_timed() {
    let (mut session, now) = connected();
    session.ping(now);
    drain(&mut session, 100, now);
    session.ping_reset();
    assert_eq!(
        session.receive(Incoming::PingResp, now + secs(70)),
        Ok(Received::PingResp { latency: secs(70) })
    );
}
