use super::*;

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

        if mode == LogOpenMode::Lazy {
            seed_interrupted_active(dir.path());
        }
        let config = test_config()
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

fn seed_interrupted_active(root: &Path) {
    let mut log = Log::new(root, test_config()).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=interrupted writer"]).unwrap();
    let active = log.active_file().unwrap().clone();
    log.close().unwrap();

    // Recreate the state a committed active file has before a writer shuts down.
    // Closing archived it, and archived files refuse append opens, so rewrite
    // the header through the archive-only open.
    let mut file = JournalFile::<MmapMut>::open_for_archive(&active, 8 * 1024 * 1024).unwrap();
    file.journal_header_mut().state = JournalState::Online as u8;
    file.sync().unwrap();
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
