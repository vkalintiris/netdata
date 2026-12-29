// SPDX-License-Identifier: GPL-3.0-or-later
//! The `JSON ML_MODEL` message by which a child streams its models to a parent.
//!
//! C: `ml_dimension_stream_kmeans()` and `ml_dimension_deserialize_kmeans()` in `ml/ml.cc`,
//! `ml_kmeans_serialize()` and `ml_kmeans_deserialize()` in `ml/ml_kmeans.cc`. C parses
//! with json-c.

mod decode;
mod encode;
mod jsonc;

pub use decode::{DecodeError, ReceivedModel, decode_payload, loggable_guid};
pub use encode::{MessageIds, encode_message, encode_payload};
