// SPDX-License-Identifier: GPL-3.0-or-later
//! What concerns streaming: when a parent makes children wait, and the path of a node.

use std::sync::atomic::Ordering;

use nd_api::endpoints::write_streaming_path;
use nd_text::{JsonOptions, JsonWriter};
use serde_json::{Value, json};

use crate::site::{CHILD, Fixture};
use crate::support::AGENT;

#[test]
fn a_busy_parent_makes_children_wait() {
    let site = Fixture::new();
    let url = format!("/api/v3/stream_info?machine_guid={CHILD}");
    assert_eq!(site.json(&url).1["ingest_status"], "archived");
    site.world.accepting.store(false, Ordering::Relaxed);
    let (code, json) = site.json(&url);
    assert_eq!(
        (code, &json["ingest_status"], &json["nodes"]),
        (200, &json!("initializing"), &json!(2))
    );
    assert_eq!(site.json("/api/v3/stream_info").0, 404);
}

#[test]
fn the_streaming_path_is_a_member_of_the_node() {
    let own = nd_stream_proto::path::PathEntry {
        hostname: "fx[host]".into(),
        host_id: AGENT,
        ..Default::default()
    };
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    json.member_add_uint64("before", 1);
    write_streaming_path(&mut json, &Default::default(), &own);
    json.member_add_uint64("after", 2);
    let body: Value = serde_json::from_slice(&json.finalize()).unwrap();
    assert_eq!(body["streaming_path"][0]["hostname"], "fx[host]");
    assert_eq!(body["streaming_path"][0]["node_id"], Value::Null);
    assert_eq!(body["after"], 2);
}
