// SPDX-License-Identifier: GPL-3.0-or-later
//! What `-W alertqueuetest` of the Agent runs: the messages to Netdata Cloud have the bytes that the C++ functions of the Agent
//! write, and the tables give no value that the two write differently.

use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr;

use netdata_health_engine::cloud::{Entry, Snapshot, samples};
use prost::Message;

use crate::interface::Bytes;
use crate::sql::{Statement, Value};

/// `struct alarm_log_entry` of `src/aclk/schema-wrappers/alarm_stream.h`.
#[repr(C)]
struct EntryOfC {
    node_id: *const c_char,
    claim_id: *const c_char,
    chart: *const c_char,
    name: *const c_char,
    family: *const c_char,
    when: u64,
    config_hash: *const c_char,
    utc_offset: i32,
    timezone: *const c_char,
    exec_path: *const c_char,
    conf_source: *const c_char,
    command: *const c_char,
    duration: u32,
    non_clear_duration: u32,
    status: c_int,
    old_status: c_int,
    delay: u64,
    delay_up_to_timestamp: u64,
    last_repeat: u64,
    silenced: c_int,
    value_string: *const c_char,
    old_value_string: *const c_char,
    value: f64,
    old_value: f64,
    updated: c_int,
    rendered_info: *const c_char,
    chart_context: *const c_char,
    chart_name: *const c_char,
    event_id: u64,
    version: u64,
    transition_id: *const c_char,
    summary: *const c_char,
    /// What the messages do not have.
    own: [i64; 4],
}

/// `struct alarm_snapshot`.
#[repr(C)]
struct SnapshotOfC {
    node_id: *const c_char,
    claim_id: *const c_char,
    snapshot_uuid: *const c_char,
    chunks: u32,
    chunk: u32,
}

unsafe extern "C" {
    fn generate_alarm_log_entry(size: *mut usize, entry: *const EntryOfC) -> *mut c_char;
    fn generate_alarm_snapshot_proto(snapshot: *const SnapshotOfC) -> *mut c_void;
    fn add_alarm_log_entry2snapshot(message: *mut c_void, entry: *const EntryOfC);
    fn generate_alarm_snapshot_bin(size: *mut usize, message: *mut c_void) -> *mut c_char;
}

/// Texts for C, until the end of a call.
#[derive(Default)]
struct Texts(Vec<CString>);

impl Texts {
    fn add(&mut self, text: &[u8]) -> *const c_char {
        let text = CString::new(text).expect("a sample without NUL");
        // the bytes stay where they are when the list grows
        let pointer = text.as_ptr();
        self.0.push(text);
        pointer
    }

    fn entry(&mut self, entry: &Entry) -> EntryOfC {
        EntryOfC {
            node_id: self.add(&entry.node_id),
            claim_id: self.add(&entry.claim_id),
            chart: self.add(&entry.chart),
            name: self.add(&entry.name),
            family: ptr::null(),
            when: entry.when,
            config_hash: self.add(&entry.config_hash),
            utc_offset: entry.utc_offset,
            timezone: self.add(&entry.timezone),
            exec_path: self.add(&entry.exec_path),
            conf_source: self.add(&entry.conf_source),
            command: self.add(&entry.command),
            duration: entry.duration,
            non_clear_duration: entry.non_clear_duration,
            status: entry.status,
            old_status: entry.old_status,
            delay: entry.delay,
            delay_up_to_timestamp: entry.delay_up_to_timestamp,
            last_repeat: entry.last_repeat,
            silenced: entry.silenced.into(),
            value_string: self.add(&entry.value_string),
            old_value_string: self.add(&entry.old_value_string),
            value: entry.value,
            old_value: entry.old_value,
            updated: entry.updated.into(),
            rendered_info: self.add(&entry.rendered_info),
            chart_context: self.add(&entry.chart_context),
            chart_name: self.add(&entry.chart_name),
            event_id: entry.event_id,
            version: entry.alert_version,
            transition_id: self.add(&entry.transition_id),
            summary: self.add(&entry.summary),
            own: [0; 4],
        }
    }
}

struct Test {
    report: unsafe extern "C" fn(name: Bytes, passed: bool),
    free: unsafe extern "C" fn(message: *mut c_void),
}

/// Runs the cases on a database without other users, and gives the name and the result of each to `report`. `free` frees what the
/// functions of C++ return.
///
/// # Safety
/// The database is open, and both functions return normally.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_cloud(
    report: unsafe extern "C" fn(name: Bytes, passed: bool),
    free: unsafe extern "C" fn(message: *mut c_void),
) {
    let test = Test { report, free };
    test.entries();
    test.snapshots();
    test.values_of_tables();
}

impl Test {
    fn check(&self, name: &str, passed: bool) {
        // SAFETY: the name is valid for the call.
        unsafe { (self.report)(Bytes::of(name.as_bytes()), passed) }
    }

    /// # Safety
    /// The message is from C++, with this size.
    unsafe fn take(&self, message: *mut c_char, size: usize) -> Vec<u8> {
        // SAFETY: the caller promises it.
        unsafe {
            let bytes = std::slice::from_raw_parts(message.cast(), size).to_vec();
            (self.free)(message.cast());
            bytes
        }
    }

    fn entry_of_cpp(&self, entry: &Entry) -> Vec<u8> {
        let (mut texts, mut size) = (Texts::default(), 0);
        let entry = texts.entry(entry);
        // SAFETY: the texts live until the end of the call.
        unsafe {
            let message = generate_alarm_log_entry(&mut size, &entry);
            self.take(message, size)
        }
    }

    fn snapshot_of_cpp(&self, snapshot: &Snapshot) -> Vec<u8> {
        let (mut texts, mut size) = (Texts::default(), 0);
        let head = SnapshotOfC {
            node_id: texts.add(&snapshot.node_id),
            claim_id: texts.add(&snapshot.claim_id),
            snapshot_uuid: texts.add(&snapshot.snapshot_uuid),
            chunks: snapshot.chunks,
            chunk: snapshot.chunk,
        };
        let alarms = snapshot.alarms.iter().map(|entry| texts.entry(entry));
        let alarms: Vec<_> = alarms.collect();
        // SAFETY: the texts live until the end of the calls.
        unsafe {
            let message = generate_alarm_snapshot_proto(&head);
            for entry in &alarms {
                add_alarm_log_entry2snapshot(message, entry);
            }
            let message = generate_alarm_snapshot_bin(&mut size, message);
            self.take(message, size)
        }
    }

    fn entries(&self) {
        let is_same = |entry: &Entry| entry.encode_to_vec() == self.entry_of_cpp(entry);
        self.check(
            "an event for Cloud has the bytes of C++",
            samples::entries().iter().all(is_same),
        );
    }

    fn snapshots(&self) {
        let is_same =
            |snapshot: &Snapshot| snapshot.encode_to_vec() == self.snapshot_of_cpp(snapshot);
        self.check(
            "a snapshot for Cloud has the bytes of C++",
            samples::snapshots().iter().all(is_same),
        );
    }

    /// C++ would write a -0.0, and Rust does not.
    fn values_of_tables(&self) {
        let insert = Statement::new(
            "INSERT INTO health_log_detail (health_log_id, unique_id, new_value, old_value, info) \
             VALUES (-1, 1, @new_value, -0.0, 'a' || char(0) || 'b')",
        );
        let read =
            "SELECT new_value, old_value, info FROM health_log_detail WHERE health_log_id = -1";
        let (mut has_sign, mut text) = (true, Vec::new());
        let ok = insert.run_only(&[Value::real(-0.0)])
            && Statement::new(read).run(&[], |row| {
                has_sign = row.real(0).is_sign_negative() || row.real(1).is_sign_negative();
                text = row.text(2).to_vec();
            })
            && Statement::new("DELETE FROM health_log_detail WHERE health_log_id = -1")
                .run_only(&[]);
        self.check("a zero of the tables has no sign", ok && !has_sign);
        self.check("a text of the tables ends at a NUL", ok && text == b"a");
    }
}
