// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading the message. The payload comes from a child and is not trusted.
//!
//! It is parsed as json-c parses it for C, see [`super::jsonc`], and checked as
//! `ml_dimension_deserialize_kmeans()` checks it, in the same order.

use std::collections::BTreeMap;
use std::fmt;

use super::jsonc::{self, Value};
use crate::features::DIMS;
use crate::model::{Model, model_time_from_i64};

/// A guid is at most this long (`GUID_LEN`).
const GUID_LEN: usize = 36;

/// A model received for a dimension of the connected host.
#[derive(Debug, Clone, PartialEq)]
pub struct ReceivedModel {
    /// The ids are the child's bytes and need not be UTF-8.
    pub chart: Vec<u8>,
    pub dimension: Vec<u8>,
    pub model: Model,
}

/// Why a payload was refused. C counts each as a deserialization failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Not JSON.
    Parse,
    /// Longer than a model can be.
    TooLong(usize),
    Missing(&'static str),
    WrongType(&'static str),
    /// The version is not "1".
    Version,
    /// The payload names another host than the connection's. This is a security check.
    /// `target` is safe to log.
    OtherHost {
        target: String,
    },
    TimeOutOfRange {
        field: &'static str,
        value: i64,
    },
    /// Not 2 cluster centers.
    CenterCount,
    /// A cluster center is not an array of 6.
    CenterShape,
    CenterValue {
        center: usize,
        index: usize,
    },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse => write!(f, "json parsing failed"),
            Self::TooLong(bytes) => {
                write!(f, "the message of {bytes} bytes is longer than any model")
            }
            Self::Missing(key) => write!(f, "missing key '{key}'"),
            Self::WrongType(key) => write!(f, "wrong type for '{key}'"),
            Self::Version => write!(f, "expected version 1"),
            Self::OtherHost { target } => write!(
                f,
                "it targets machine guid '{target}', which is not the host this connection is authenticated for"
            ),
            Self::TimeOutOfRange { field, value } => {
                write!(f, "out-of-range value for '{field}': {value}")
            }
            Self::CenterCount => write!(f, "expected cluster centers array of size 2"),
            Self::CenterShape => write!(f, "expected cluster center array of size 6"),
            Self::CenterValue { center, index } => write!(
                f,
                "failed to parse double {index} for cluster center {center}"
            ),
        }
    }
}

impl std::error::Error for DecodeError {}

/// `guid` when it can be written to a log, a placeholder when it could forge log lines.
pub fn loggable_guid(guid: &[u8]) -> &str {
    match std::str::from_utf8(guid) {
        Ok(guid)
            if guid.len() <= GUID_LEN
                && guid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') =>
        {
            guid
        }
        _ => "(not log-safe)",
    }
}

type Object = BTreeMap<Vec<u8>, Value>;

/// A string as C compares it: it ends at the first NUL.
fn string(value: &Value) -> Option<&[u8]> {
    let Value::String(s) = value else {
        return None;
    };
    s.split(|&b| b == 0).next()
}

/// A number, or one of the strings for values that are not finite.
fn double(value: &Value) -> Option<f64> {
    match *value {
        Value::Int(i) => Some(i as f64),
        Value::Double(d) => Some(d),
        _ => match string(value)? {
            b"nan" => Some(f64::NAN),
            b"+inf" => Some(f64::INFINITY),
            b"-inf" => Some(f64::NEG_INFINITY),
            _ => None,
        },
    }
}

fn get<'a>(object: &'a Object, key: &'static str) -> Result<&'a Value, DecodeError> {
    object.get(key.as_bytes()).ok_or(DecodeError::Missing(key))
}

fn get_string<'a>(object: &'a Object, key: &'static str) -> Result<&'a [u8], DecodeError> {
    string(get(object, key)?).ok_or(DecodeError::WrongType(key))
}

fn get_time(object: &Object, key: &'static str) -> Result<u32, DecodeError> {
    let Value::Int(value) = *get(object, key)? else {
        return Err(DecodeError::WrongType(key));
    };
    model_time_from_i64(value).ok_or(DecodeError::TimeOutOfRange { field: key, value })
}

fn get_double(object: &Object, key: &'static str) -> Result<f64, DecodeError> {
    double(get(object, key)?).ok_or(DecodeError::WrongType(key))
}

fn decode_model(value: &Value) -> Result<Model, DecodeError> {
    let Value::Object(fields) = value else {
        return Err(DecodeError::WrongType("model"));
    };
    let mut model = Model {
        after: get_time(fields, "after")?,
        before: get_time(fields, "before")?,
        min_dist: get_double(fields, "min_dist")?,
        max_dist: get_double(fields, "max_dist")?,
        ..Model::default()
    };

    let Value::Array(centers) = get(fields, "cluster_centers")? else {
        return Err(DecodeError::WrongType("cluster_centers"));
    };
    if centers.len() != model.centers.len() {
        return Err(DecodeError::CenterCount);
    }
    for (c, (center, raw)) in model.centers.iter_mut().zip(centers).enumerate() {
        let values = match raw {
            Value::Array(values) if values.len() == DIMS => values,
            _ => return Err(DecodeError::CenterShape),
        };
        for (i, (out, raw)) in center.iter_mut().zip(values).enumerate() {
            *out = double(raw).ok_or(DecodeError::CenterValue {
                center: c,
                index: i,
            })?;
        }
    }
    Ok(model)
}

/// The longest message read: a model is some numbers and two ids of at most 1200 bytes, each byte of which may be
/// escaped. A tree of the values takes many times the memory of its text.
const MAX_PAYLOAD: usize = 16 * 1024;

/// Decodes the payload between `JSON ML_MODEL` and `JSON_PAYLOAD_END`.
///
/// `host_guid` is the machine guid of the host of the connection, which the payload must
/// name byte for byte.
pub fn decode_payload(payload: &[u8], host_guid: &str) -> Result<ReceivedModel, DecodeError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(DecodeError::TooLong(payload.len()));
    }
    let root = match jsonc::parse(payload) {
        None | Some(Value::Null) => return Err(DecodeError::Parse),
        Some(Value::Object(root)) => root,
        // json-c finds no member in what is not an object.
        Some(_) => return Err(DecodeError::Missing("version")),
    };

    if get_string(&root, "version")? != b"1" {
        return Err(DecodeError::Version);
    }
    let guid = get_string(&root, "machine-guid")?;
    let chart = get_string(&root, "chart")?;
    let dimension = get_string(&root, "dimension")?;

    if guid != host_guid.as_bytes() {
        return Err(DecodeError::OtherHost {
            target: loggable_guid(guid).to_owned(),
        });
    }

    let model = decode_model(get(&root, "model")?)?;
    Ok(ReceivedModel {
        chart: chart.to_vec(),
        dimension: dimension.to_vec(),
        model,
    })
}
