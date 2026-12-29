// SPDX-License-Identifier: GPL-3.0-or-later
//! The member `streaming_path` of `/api/v3/stream_path`. The endpoint is [`super::Describe`]; the daemon writes this
//! member from [`super::StreamFacts::write_path`]. C: `rrdhost_stream_path_to_json()`.

use nd_stream_proto::path::{PathEntry, StreamPath};
use nd_text::JsonWriter;

/// The daemons the data of a node passes through. `own` is this daemon's entry, which the stored path may not have.
pub fn write_streaming_path(json: &mut JsonWriter, path: &StreamPath, own: &PathEntry) {
    // `nd-stream-proto` writes the message of the streaming protocol; its one member is what the API shows
    let message = path.to_json(own);
    let array = message
        .find('[')
        .zip(message.rfind(']'))
        .and_then(|(from, to)| message.get(from..=to));
    if let Some(array) = array {
        json.member_add_key_only("streaming_path");
        json.raw(array);
    }
}
