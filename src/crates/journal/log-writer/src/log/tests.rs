// SPDX-License-Identifier: GPL-3.0-or-later
//! The log from inside: what no caller can bring about or see.

use super::*;
use journal_registry::Origin;
use tempfile::TempDir;

mod archive_sync;
mod disk_full;
mod full_file;
mod poison;
#[cfg(feature = "serde-api")]
mod serde_api;

/// A new file for each entry.
fn test_config() -> Config {
    unrotated_config().with_rotation_policy(RotationPolicy::default().with_number_of_entries(1))
}

fn unrotated_config() -> Config {
    Config::new(
        Origin {
            machine_id: Some(test_uuid(1)),
            namespace: None,
            source: journal_registry::Source::System,
        },
        RotationPolicy::default(),
        RetentionPolicy::default(),
    )
    .with_boot_id(test_uuid(2))
}

fn test_uuid(seed: u8) -> uuid::Uuid {
    uuid::Uuid::from_bytes([seed; 16])
}

fn write_test_entry(log: &mut Log, message: &[u8], realtime: u64) {
    log.write_entry_with_timestamps(
        &[message],
        EntryTimestamps::default()
            .with_entry_realtime_usec(realtime)
            .with_entry_monotonic_usec(realtime),
    )
    .expect("write entry");
}

fn journal_paths(dir: &TempDir) -> Vec<PathBuf> {
    let journal_dir = dir.path().join(test_uuid(1).as_simple().to_string());
    let mut paths: Vec<_> = std::fs::read_dir(journal_dir)
        .expect("read journal dir")
        .map(|entry| entry.expect("read entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "journal"))
        .collect();
    paths.sort();
    paths
}
