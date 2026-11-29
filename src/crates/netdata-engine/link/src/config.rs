//! The budget of a link: every layer is set from here, none is left at its
//! library default, because all three layers (HTTP/2, yamux, tonic) default to
//! unbounded or much larger values.

use std::time::Duration;

const KIB: u32 = 1024;
const MIB: usize = 1024 * 1024;
const CALL_WINDOW: u32 = 256 * KIB;
const CONCURRENT_CALLS: u32 = 8;

/// Limits and timeouts of one link.
///
/// Two settings are fixed and so have no field: hyper's adaptive window is off
/// on both ends, because one stalled call then blocks the whole lane, and
/// keepalive pings are sent while idle too, because on an idle link they are
/// what makes the far engine send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkConfig {
    /// Concurrent calls per direction: the server's `max_concurrent_streams`
    /// and the client's concurrency limit, so a further call waits.
    pub max_concurrent_calls: u32,
    /// Allowance per call: the HTTP/2 stream window, on both ends.
    pub call_window: u32,
    /// Total allowance per direction: the HTTP/2 connection window. Above
    /// `max_concurrent_calls * call_window`, so stalled calls cannot block
    /// another.
    pub connection_window: u32,
    /// The largest HTTP/2 frame.
    pub max_frame_size: u32,
    /// The bytes the messages this link receives may hold at one time: its
    /// part of the engine's account (`ManagerConfig::message_account`), never
    /// larger than that account. A received message of up to a quarter of
    /// `call_window` is not counted: its window covers it. A link made
    /// without a manager has an account of its own of this size. A message
    /// whose prefix states a larger length, sent or received, can never be
    /// admitted and ends its call with `RESOURCE_EXHAUSTED`; the link stays.
    pub message_part: usize,
    /// The most yamux streams on a link.
    pub lane_max_streams: usize,
    /// yamux splits writes into frames of this size.
    pub lane_split_send_size: usize,
    /// A lane's receive window; at least `connection_window`, so yamux is
    /// never the limiting layer. yamux starts every lane at 256 KiB and grows
    /// it with use, within one limit for the whole connection; that limit is
    /// sized so both lanes can reach this value.
    pub lane_receive_window: usize,
    /// The buffered writer between yamux and the stream below it. Small, as
    /// `lane_write_buffer` says why.
    pub write_buffer: usize,
    /// The buffered writer on each lane. Every link allocates its three write
    /// buffers whole when it comes up and pays for them as long as it is up,
    /// idle or not; after it closes the allocator keeps what was allocated,
    /// so large buffers make an engine's memory grow with every link that
    /// came and went. Only a bulk stream gains from a large buffer: 100 MiB
    /// in messages of 64 KiB, release build, measured 1121 and 1092 MiB/s
    /// under TLS with 1 MiB here and 256 KiB below yamux, and 1106 and
    /// 1093 MiB/s with 8 KiB and 16 KiB; without TLS, about 1800 against
    /// 1400 MiB/s.
    pub lane_write_buffer: usize,
    /// Each HTTP/2 session, client and server, pings after this long without
    /// reading anything. The answer is bytes from the far engine, so an idle
    /// link keeps receiving.
    pub keepalive_interval: Duration,
    /// Added to `keepalive_interval`, how long nothing may arrive from the far
    /// engine before the link is lost. Any bytes count, not only the answer to
    /// a ping: an answer waits behind the data sent before it, so on a slow
    /// link that is busy it can take far longer than this.
    pub keepalive_timeout: Duration,
    /// The HTTP/2 sessions' own ping timeout. A backstop for a session whose
    /// far side stopped answering pings while the link still receives bytes;
    /// a network does not cause that.
    pub session_ping_timeout: Duration,
    /// Calls the far engine cancelled before this engine's server took them
    /// up, beyond which h2 ends the server session (its guard against floods
    /// of resets). h2's default of 20 ends a link when a few seconds of
    /// network silence end with the requests and cancellations of the calls
    /// abandoned meanwhile arriving together. 1024 is what h2 allows for the
    /// resets it makes itself: a link lives through 20 s of silence at most
    /// with eight calls at a time, so more would need deadlines under 160 ms.
    pub max_abandoned_calls: usize,
    /// From the first byte of the opening to the answer of the setup exchange.
    pub setup_timeout: Duration,
}

impl Default for LinkConfig {
    fn default() -> LinkConfig {
        LinkConfig {
            max_concurrent_calls: CONCURRENT_CALLS,
            call_window: CALL_WINDOW,
            connection_window: (CONCURRENT_CALLS + 1) * CALL_WINDOW,
            max_frame_size: 256 * KIB,
            message_part: 64 * MIB,
            lane_max_streams: 4,
            lane_split_send_size: (256 * KIB) as usize,
            lane_receive_window: ((CONCURRENT_CALLS + 1) * CALL_WINDOW) as usize,
            write_buffer: (16 * KIB) as usize,
            lane_write_buffer: (8 * KIB) as usize,
            keepalive_interval: Duration::from_secs(10),
            keepalive_timeout: Duration::from_secs(10),
            session_ping_timeout: Duration::from_secs(600),
            max_abandoned_calls: 1024,
            setup_timeout: Duration::from_secs(10),
        }
    }
}
