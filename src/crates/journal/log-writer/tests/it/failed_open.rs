// SPDX-License-Identifier: GPL-3.0-or-later
//! A log that cannot be opened keeps nothing open.

use crate::support::*;

struct FailingStartupSizer {
    root: PathBuf,
}

impl LogArtifactSizer for FailingStartupSizer {
    fn journal_artifact_size(&self, _: &Path) -> journal_log_writer::Result<u64> {
        let (descriptors, mapped) = journal_process_resources(&self.root);
        assert!(
            descriptors > 0 && mapped,
            "retention must have a live writer"
        );
        Err(std::io::Error::other("synthetic startup retention failure").into())
    }
}

#[test]
fn failed_open_releases_writer() {
    for mode in [LogOpenMode::Eager, LogOpenMode::Lazy] {
        let dir = TempDir::new().unwrap();
        let mut seed = Log::new(dir.path(), test_config()).unwrap();
        write_test_entry(&mut seed, &[b"MESSAGE=seed archive"]).unwrap();
        let archive = seed.active_path().unwrap().to_path_buf();
        seed.close().unwrap();
        let original = fs::read(&archive).unwrap();

        let strict = mode == LogOpenMode::Lazy;
        if strict {
            seed_closed_active(&archive);
        }
        let config = test_config()
            .with_strict_systemd_naming(strict)
            .with_open_mode(mode)
            .with_retention_policy(RetentionPolicy::default().with_size_of_journal_files(1 << 30));
        let sizer = Arc::new(FailingStartupSizer {
            root: dir.path().to_path_buf(),
        });
        let result = Log::new_with_hooks(dir.path(), config.clone(), None, Some(sizer));
        assert!(
            matches!(result, Err(WriterError::Io(err)) if err.to_string() == "synthetic startup retention failure")
        );
        assert_eq!(journal_process_resources(dir.path()), (0, false));
        assert_eq!(fs::read(&archive).unwrap(), original);

        let mut retry = Log::new(dir.path(), config).unwrap();
        write_test_entry(&mut retry, &[b"MESSAGE=retry"]).unwrap();
        retry.close().unwrap();
        for path in journal_file_paths(&dir) {
            verify_journalctl_file(&path);
        }
    }
}

/// Leaves a closed active file, which a lazy writer opens at once.
fn seed_closed_active(archive: &Path) {
    let mut bytes = fs::read(archive).unwrap();
    bytes[16] = JournalState::Offline as u8;
    fs::write(archive.with_file_name("system.journal"), bytes).unwrap();
}

fn journal_process_resources(root: &Path) -> (usize, bool) {
    let descriptors = fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| fs::read_link(entry.unwrap().path()).ok())
        .filter(|target| target.starts_with(root))
        .count();
    let mapped = fs::read_to_string("/proc/self/maps")
        .unwrap()
        .lines()
        .filter_map(|line| line.find('/').map(|start| &line[start..]))
        .any(|path| Path::new(path).starts_with(root));
    (descriptors, mapped)
}
