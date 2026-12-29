// SPDX-License-Identifier: GPL-3.0-or-later
//! A plugin made of a queue, and hosts registered like the probe plugin that the C daemon ran.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use nd_functions::{
    Access, Definition, Functions, HostFunctions, HostHooks, Link, Origin, Provider, Remote, Reply,
    Request, ResultFormat, Uuid,
};

/// Keeps what would be written to the plugin.
#[derive(Clone, Default)]
pub struct Wire(pub Arc<Mutex<Vec<String>>>);

impl Wire {
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

impl Link for Wire {
    fn send(&self, message: Vec<u8>) -> bool {
        self.0
            .lock()
            .unwrap()
            .push(String::from_utf8(message).unwrap());
        true
    }
}

#[derive(Clone, Default)]
pub struct Hooks {
    pub changes: Arc<Mutex<Vec<bool>>>,
    pub streaming: bool,
}

impl HostHooks for Hooks {
    fn changed(&self, manifest: bool) {
        self.changes.lock().unwrap().push(manifest);
    }
    fn wants_removals(&self) -> bool {
        self.streaming
    }
}

pub fn plugin() -> (Arc<Remote<Wire>>, Wire) {
    let wire = Wire::default();
    (Arc::new(Remote::new(wire.clone())), wire)
}

pub fn definition<'a>(name: &'a str, timeout_s: i32) -> Definition<'a> {
    Definition {
        name: name.as_bytes(),
        help: b"help",
        timeout_s,
        access: Access::ANY,
        ..Definition::default()
    }
}

pub struct Setup {
    pub functions: Arc<Functions>,
    pub host: Arc<HostFunctions>,
    pub remote: Arc<Remote<Wire>>,
    pub wire: Wire,
}

/// A host with the function `slow`, of 2 seconds, offered by one plugin.
pub fn setup() -> Setup {
    let functions = Arc::new(Functions::default());
    let host = functions.host(());
    let (remote, wire) = plugin();
    let provider: Arc<dyn Provider> = remote.clone();
    assert!(host.register(Origin::Plugin, definition("slow", 2), provider));
    Setup {
        functions,
        host,
        remote,
        wire,
    }
}

pub fn request(command: &str, transaction: u128) -> Request<'_> {
    Request {
        command: command.as_bytes(),
        source: b"test",
        access: Access::ALL,
        transaction: Some(Uuid::from_u128(transaction)),
        ..Request::default()
    }
}

pub fn text(body: &str) -> Reply {
    Reply::new(200, ResultFormat::Plain, body)
}

/// The parsed form of an error answer.
pub fn error(reply: &Reply) -> serde_json::Value {
    assert_eq!(reply.format, ResultFormat::Json);
    let value: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(value["status"], reply.status);
    value
}
