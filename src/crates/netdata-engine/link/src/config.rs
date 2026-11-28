//! The budget of a link: every layer is set from here, none is left at its
//! library default, because all three layers (HTTP/2, yamux, tonic) default to
//! unbounded or much larger values.

use std::time::Duration;

const KIB: u32 = 1024;
const CALL_WINDOW: u32 = 256 * KIB;
const CONCURRENT_CALLS: u32 = 8;

/// Limits and timeouts of one link.
///
/// Two settings are fixed and so have no field: hyper's adaptive window is off
/// on both ends, because one stalled call then blocks the whole lane, and
/// keepalive pings are sent while idle too, because they are the only thing
/// that notices a silent peer.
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
    /// The most yamux streams on a link.
    pub lane_max_streams: usize,
    /// yamux splits writes into frames of this size.
    pub lane_split_send_size: usize,
    /// A lane's receive window; at least `connection_window`, so yamux is
    /// never the limiting layer.
    pub lane_receive_window: usize,
    /// The buffered writers between yamux and the stream below it, and on
    /// each lane.
    pub write_buffer: usize,
    /// HTTP/2 ping interval, from the client and the server session.
    pub keepalive_interval: Duration,
    /// How long a ping may stay unanswered before the link is dead.
    pub keepalive_timeout: Duration,
    /// From the first byte of the opening to the answer of the setup exchange.
    pub setup_timeout: Duration,
    /// The largest gRPC message; larger results travel as streams of chunks.
    pub max_message_size: usize,
}

impl Default for LinkConfig {
    fn default() -> LinkConfig {
        LinkConfig {
            max_concurrent_calls: CONCURRENT_CALLS,
            call_window: CALL_WINDOW,
            connection_window: (CONCURRENT_CALLS + 1) * CALL_WINDOW,
            max_frame_size: 256 * KIB,
            lane_max_streams: 4,
            lane_split_send_size: (256 * KIB) as usize,
            lane_receive_window: ((CONCURRENT_CALLS + 1) * CALL_WINDOW) as usize,
            write_buffer: (256 * KIB) as usize,
            keepalive_interval: Duration::from_secs(10),
            keepalive_timeout: Duration::from_secs(10),
            setup_timeout: Duration::from_secs(10),
            max_message_size: 4 * 1024 * 1024,
        }
    }
}
