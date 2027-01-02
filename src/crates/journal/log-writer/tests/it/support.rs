// SPDX-License-Identifier: GPL-3.0-or-later
//! What the modules of the tests share.

pub(crate) use journal_common::Microseconds;
pub(crate) use journal_core::{
    error::JournalError,
    file::{
        FieldNamePolicy, HeaderIncompatibleFlags, JournalFile, JournalFileOptions, JournalState,
        JournalWriter, Mmap, MmapMut, StructuredField,
    },
};
pub(crate) use journal_log_writer::{
    Config, EntryTimestamps, Log, LogArtifactSizer, LogIdentityMode, LogLifecycleEvent,
    LogLifecycleObserver, LogLifecycleReason, LogOpenMode, RetentionPolicy, RotationPolicy,
    WriterError,
};
pub(crate) use journal_registry::{Origin, Source, repository::File};
pub(crate) use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
pub(crate) use tempfile::TempDir;
pub(crate) use uuid::Uuid;

use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEST_MONOTONIC: AtomicU64 = AtomicU64::new(1);

pub(crate) fn test_machine_id() -> Uuid {
    Uuid::from_u128(0x00112233445566778899aabbccddeeff)
}

pub(crate) fn test_boot_id() -> Uuid {
    Uuid::from_u128(0xffeeddccbbaa99887766554433221100)
}

pub(crate) fn origin(machine_id: Uuid, source: Source) -> Origin {
    Origin {
        machine_id: Some(machine_id),
        namespace: None,
        source,
    }
}

pub(crate) fn test_config() -> Config {
    Config::new(
        origin(test_machine_id(), Source::System),
        RotationPolicy::default(),
        RetentionPolicy::default(),
    )
    .with_boot_id(test_boot_id())
}

/// The source whose files the tests of root retention write.
pub(crate) fn history() -> Source {
    Source::Unknown("history".into())
}

/// A writer that owns the retention of the whole directory.
pub(crate) fn root_config() -> Config {
    Config::new(
        origin(Uuid::from_bytes([1; 16]), history()),
        RotationPolicy::default(),
        RetentionPolicy::default(),
    )
    .with_boot_id(Uuid::from_bytes([2; 16]))
    .with_strict_systemd_naming(true)
    .with_root_retention(true)
}

pub(crate) fn next_test_timestamps() -> EntryTimestamps {
    EntryTimestamps::default()
        .with_entry_monotonic_usec(NEXT_TEST_MONOTONIC.fetch_add(1, Ordering::Relaxed))
}

pub(crate) fn write_test_entry(log: &mut Log, items: &[&[u8]]) -> Result<(), WriterError> {
    log.write_entry_with_timestamps(items, next_test_timestamps())
}

// The files of the log.

fn machine_directory(dir: &TempDir) -> PathBuf {
    dir.path().join(test_machine_id().as_simple().to_string())
}

fn files_ending(directory: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(suffix))
        .collect();
    paths.sort();
    paths
}

/// The `.journal` files in a directory, sorted by name.
pub(crate) fn journals_in(directory: &Path) -> Vec<PathBuf> {
    files_ending(directory, ".journal")
}

/// The journal files of [`test_machine_id`] below the directory of the log.
pub(crate) fn journal_file_paths(dir: &TempDir) -> Vec<PathBuf> {
    journals_in(&machine_directory(dir))
}

pub(crate) fn journal_file_path(dir: &TempDir) -> PathBuf {
    let paths = journal_file_paths(dir);
    assert_eq!(paths.len(), 1, "expected one journal file: {paths:?}");
    paths[0].clone()
}

pub(crate) fn count_journal_files(dir: &TempDir) -> usize {
    journal_file_paths(dir).len()
}

/// The files that a writer set aside.
pub(crate) fn disposed_journal_paths(journal_dir: &Path) -> Vec<PathBuf> {
    files_ending(journal_dir, ".journal~")
}

// What is in a file.

#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) seqnum: u64,
    pub(crate) realtime: u64,
    pub(crate) monotonic: u64,
    pub(crate) boot_id: Uuid,
    /// `NAME=value`, as stored.
    pub(crate) fields: Vec<Vec<u8>>,
}

impl Entry {
    pub(crate) fn field(&self, name: &str) -> Option<&str> {
        let prefix = format!("{name}=");
        let value = self
            .fields
            .iter()
            .find_map(|field| field.strip_prefix(prefix.as_bytes()))?;
        Some(std::str::from_utf8(value).unwrap())
    }

    pub(crate) fn has(&self, field: &[u8]) -> bool {
        self.fields.iter().any(|stored| stored == field)
    }
}

/// The entries of one file, as this crate's reader sees them.
pub(crate) fn entries(path: &Path) -> Vec<Entry> {
    let file = File::from_path(path).expect("journal path should parse");
    let journal = JournalFile::<Mmap>::open(&file, 4096).expect("open journal");
    let mut offsets = Vec::new();
    journal.entry_offsets(&mut offsets).unwrap();
    offsets
        .into_iter()
        .map(|offset| {
            let header = journal.entry_ref(offset).unwrap().header;
            let mut data = Vec::new();
            journal
                .entry_data_object_offsets(offset, &mut data)
                .unwrap();
            let mut buffer = Vec::new();
            let mut fields = Vec::new();
            for offset in data {
                journal
                    .visit_data_payload_at(offset, &mut buffer, |payload| {
                        fields.push(payload.to_vec());
                        Ok(())
                    })
                    .unwrap();
            }
            Entry {
                seqnum: header.seqnum,
                realtime: header.realtime,
                monotonic: header.monotonic,
                boot_id: Uuid::from_bytes(header.boot_id),
                fields,
            }
        })
        .collect()
}

/// The entries of all files of the log, in the order of their realtime.
pub(crate) fn all_entries(dir: &TempDir) -> Vec<Entry> {
    let mut all: Vec<_> = journal_file_paths(dir)
        .iter()
        .flat_map(|path| entries(path))
        .collect();
    all.sort_by_key(|entry| entry.realtime);
    all
}

// systemd reads what we write. This is a second opinion: the tests check the content themselves.

/// Runs `journalctl` with `arguments` on `path`. None where there is no systemd.
#[track_caller]
fn journalctl(arguments: &[&str], path: &Path) -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let works = std::process::Command::new("journalctl")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !nd_test::has("journalctl", works) {
        return None;
    }
    let output = std::process::Command::new("journalctl")
        .args(arguments)
        .arg(path)
        .output()
        .expect("run journalctl");
    assert!(
        output.status.success(),
        "journalctl {arguments:?} {}:\n{}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[track_caller]
pub(crate) fn verify_journalctl_file(path: &Path) {
    journalctl(&["--verify", "--file"], path);
}

/// How many entries `journalctl` finds with `field` in a directory. None where there is no systemd.
#[track_caller]
pub(crate) fn journalctl_count(directory: &Path, field: &str) -> Option<usize> {
    let rows = journalctl(
        &["--output=json", "--no-pager", field, "--directory"],
        directory,
    )?;
    Some(rows.lines().filter(|line| !line.is_empty()).count())
}

// What a log calls.

#[derive(Default)]
pub(crate) struct Events(Mutex<Vec<LogLifecycleEvent>>);

impl LogLifecycleObserver for Events {
    fn on_event(&self, event: &LogLifecycleEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

impl Events {
    /// The events since the last call.
    pub(crate) fn take(&self) -> Vec<LogLifecycleEvent> {
        std::mem::take(&mut self.0.lock().unwrap())
    }

    /// The events so far, which stay.
    pub(crate) fn seen(&self) -> Vec<LogLifecycleEvent> {
        self.0.lock().unwrap().clone()
    }
}

#[derive(Default)]
pub(crate) struct FixedArtifactSizer {
    pub(crate) calls: Mutex<Vec<PathBuf>>,
}

impl LogArtifactSizer for FixedArtifactSizer {
    fn journal_artifact_size(&self, journal_path: &Path) -> journal_log_writer::Result<u64> {
        self.calls.lock().unwrap().push(journal_path.to_path_buf());
        Ok(4096)
    }
}
