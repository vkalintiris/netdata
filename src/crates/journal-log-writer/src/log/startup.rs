use super::helpers::*;
use super::*;

pub(super) struct RotationState {
    pub(super) size: Option<(u64, u64)>,      // (max, current)
    pub(super) count: Option<(usize, usize)>, // (max, current)
}

impl RotationState {
    pub(super) fn new(rotation_policy: &RotationPolicy) -> Self {
        Self {
            size: rotation_policy.size_of_journal_file.map(|max| (max, 0)),
            count: rotation_policy.number_of_entries.map(|max| (max, 0)),
        }
    }

    pub(super) fn should_rotate(&self) -> bool {
        self.size.is_some_and(|(max, current)| current >= max)
            || self.count.is_some_and(|(max, current)| current >= max)
    }

    pub(super) fn update(&mut self, journal_writer: &JournalWriter) {
        if let Some((_, ref mut current)) = self.size {
            *current = journal_writer.current_file_size();
        }
        if let Some((_, ref mut current)) = self.count {
            *current += 1;
        }
    }

    pub(super) fn observe_existing(&mut self, journal_writer: &JournalWriter, entries: u64) {
        if let Some((_, ref mut current)) = self.size {
            *current = journal_writer.current_file_size();
        }
        if let Some((_, ref mut current)) = self.count {
            *current = entries as usize;
        }
    }

    pub(super) fn reset(&mut self) {
        if let Some((_, ref mut current)) = self.size {
            *current = 0;
        }
        if let Some((_, ref mut current)) = self.count {
            *current = 0;
        }
    }
}

/// Groups a journal file and its writer together
pub(super) struct ActiveFile {
    pub(super) repository_file: repository::File,
    pub(super) journal_file: JournalFile<MmapMut>,
    pub(super) writer: JournalWriter,
    pub(super) identity: ([u8; 16], [u8; 16], [u8; 16]),
}

impl ActiveFile {
    /// Opens an existing online journal file for append.
    pub(super) fn open(repository_file: repository::File, boot_id: uuid::Uuid) -> Result<Self> {
        let journal_file =
            JournalFile::<MmapMut>::open_for_append(&repository_file, 8 * 1024 * 1024)?;
        Self::activate_opened(repository_file, journal_file, boot_id)
    }

    /// Begins mutation of an already opened journal. Callers that distinguish
    /// safe open failures from uncertain mutation must establish ownership first.
    pub(super) fn activate_opened(
        repository_file: repository::File,
        mut journal_file: JournalFile<MmapMut>,
        boot_id: uuid::Uuid,
    ) -> Result<Self> {
        use journal_core::file::JournalState;
        journal_file.journal_header_mut().state = JournalState::Online as u8;
        let header = journal_file.journal_header_ref();
        let next_seqnum = header.tail_entry_seqnum.saturating_add(1);
        let writer = JournalWriter::new(&mut journal_file, next_seqnum, boot_id)?;

        let header = journal_file.journal_header_ref();
        let identity = (header.file_id, header.machine_id, header.seqnum_id);
        Ok(Self {
            repository_file,
            journal_file,
            writer,
            identity,
        })
    }

    /// Creates a new journal file with the given parameters
    pub(super) fn create(
        chain: &mut OwnedChain,
        seqnum_id: uuid::Uuid,
        boot_id: uuid::Uuid,
        next_seqnum: u64,
        head_realtime: u64,
        config: &Config,
    ) -> Result<Self> {
        let head_seqnum = next_seqnum;

        let repository_file = if config.strict_systemd_naming {
            chain.create_active_file()?
        } else {
            chain.create_chain_file(seqnum_id, head_seqnum, head_realtime)?
        };

        let options = configured_file_options(config, chain.machine_id, boot_id, seqnum_id);

        let mut journal_file = JournalFile::create(&repository_file, options)?;
        let mut writer = JournalWriter::new_with_compression(
            &mut journal_file,
            head_seqnum,
            boot_id,
            config.compression,
            config.compression_threshold,
        )?;
        writer.set_live_publish_every_entries(config.live_publish_every_entries);

        let header = journal_file.journal_header_ref();
        let identity = (header.file_id, header.machine_id, header.seqnum_id);
        Ok(Self {
            repository_file,
            journal_file,
            writer,
            identity,
        })
    }

    /// Creates a successor file, inheriting settings from this file
    pub(super) fn rotate(
        self,
        chain: &mut OwnedChain,
        max_file_size: Option<u64>,
        _head_realtime: u64,
        compression: Compression,
        compression_threshold: usize,
        strict_systemd_naming: bool,
        live_publish_every_entries: u64,
        file_mode: u32,
    ) -> Result<Self> {
        let next_seqnum = self.writer.next_seqnum();
        let boot_id = self.writer.boot_id();

        let head_seqnum = next_seqnum;

        let seqnum_id = uuid::Uuid::from_bytes(self.journal_file.journal_header_ref().seqnum_id);
        let repository_file = if strict_systemd_naming {
            chain.create_active_file()?
        } else {
            chain.create_chain_file(seqnum_id, head_seqnum, _head_realtime)?
        };

        let old_journal_file = self.journal_file;
        let mut journal_file = old_journal_file.create_successor_with_file_mode(
            &repository_file,
            max_file_size,
            file_mode,
        )?;
        let mut writer = JournalWriter::new_with_compression(
            &mut journal_file,
            head_seqnum,
            boot_id,
            compression,
            compression_threshold,
        )?;
        writer.set_live_publish_every_entries(live_publish_every_entries);

        let header = journal_file.journal_header_ref();
        let identity = (header.file_id, header.machine_id, header.seqnum_id);
        Ok(Self {
            repository_file,
            journal_file,
            writer,
            identity,
        })
    }

    pub(super) fn write_entry_fields<'a>(
        &mut self,
        fields: impl IntoIterator<Item = EntryField<'a>>,
        realtime: u64,
        monotonic: u64,
        options: EntryWriteOptions,
    ) -> Result<()> {
        self.writer.add_entry_fields_with_options(
            &mut self.journal_file,
            fields,
            realtime,
            monotonic,
            options,
        )?;
        Ok(())
    }

    /// Gets the current file size
    pub(super) fn current_file_size(&self) -> u64 {
        self.writer.current_file_size()
    }
}

pub(super) fn configured_file_options(
    config: &Config,
    machine_id: uuid::Uuid,
    boot_id: uuid::Uuid,
    seqnum_id: uuid::Uuid,
) -> JournalFileOptions {
    JournalFileOptions::new(machine_id, boot_id, seqnum_id)
        .with_window_size(8 * 1024 * 1024)
        .with_compact(config.compact)
        .with_optimized_buckets(None, config.rotation_policy.size_of_journal_file)
        .with_keyed_hash(true)
        .with_compression(config.compression)
        .with_file_mode(config.file_mode)
        .with_compress_threshold(config.compression_threshold)
}

pub(super) fn replaceable_active_open_error(err: &WriterError) -> bool {
    // journald also sets aside the headers every open refuses, because
    // journal_file_open_reliably treats their -EBADMSG as a corrupted file.
    matches!(
        err,
        WriterError::Journal(
            JournalError::UnsupportedJournalFile | JournalError::InvalidJournalFileState
        )
    )
}

/// What to do with an existing active file the writer cannot extend.
#[derive(Clone, Copy)]
pub(super) enum UnsupportedActive {
    /// Move it to a `*.journal~` name, as journald does.
    Dispose,
    /// Archive it under its archive name (root retention).
    Archive { sync_on_archive: bool },
}

pub(super) fn open_existing_active_file(
    chain: &mut OwnedChain,
    repository_file: repository::File,
    boot_id: uuid::Uuid,
    unsupported: UnsupportedActive,
) -> Result<Option<ActiveFile>> {
    match ActiveFile::open(repository_file.clone(), boot_id) {
        Ok(opened) => {
            if opened.journal_file.journal_header_ref().n_entries == 0 {
                match std::fs::remove_file(repository_file.path()) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
                chain.remove_tracked_file(&repository_file);
                Ok(None)
            } else {
                Ok(Some(opened))
            }
        }
        Err(err) if replaceable_active_open_error(&err) => {
            match unsupported {
                UnsupportedActive::Dispose => {
                    chain.dispose_replaceable_active_file(&repository_file)?
                }
                UnsupportedActive::Archive { sync_on_archive } => {
                    chain.archive_unsupported_active_file(&repository_file, sync_on_archive)?
                }
            }
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

pub(super) fn initial_sequence_identity(
    chain: &OwnedChain,
    config: &Config,
) -> Result<(uuid::Uuid, uuid::Uuid, u64)> {
    let boot_id = resolve_boot_id(config)?;
    let (seqnum_id, current_seqnum) = chain
        .tail_identity(config.strict_systemd_naming)?
        .unwrap_or_else(|| (uuid::Uuid::new_v4(), 0));
    Ok((boot_id, seqnum_id, current_seqnum))
}

pub(super) fn replace_strict_online_chain_file(
    chain: &mut OwnedChain,
    strict_systemd_naming: bool,
    boot_id: uuid::Uuid,
    sync_on_archive: bool,
) -> Result<()> {
    if !strict_systemd_naming {
        return Ok(());
    }
    let Some(repository_file) = chain.online_chain_file()? else {
        return Ok(());
    };
    let Some(mut opened) = open_existing_active_file(
        chain,
        repository_file.clone(),
        boot_id,
        UnsupportedActive::Dispose,
    )?
    else {
        return Ok(());
    };

    use journal_core::file::JournalState;

    chain.update_file_size(&repository_file, opened.current_file_size());
    opened.journal_file.journal_header_mut().state = JournalState::Archived as u8;
    super::sync_archive_journal_file(sync_on_archive, &mut opened.journal_file)?;
    Ok(())
}

pub(super) fn existing_active_file_for_config(
    chain: &mut OwnedChain,
    strict_systemd_naming: bool,
) -> Result<Option<repository::File>> {
    if strict_systemd_naming {
        Ok(chain.existing_active_file())
    } else {
        chain.online_chain_file()
    }
}

pub(super) fn open_existing_active_for_config(
    chain: &mut OwnedChain,
    config: &Config,
    boot_id: uuid::Uuid,
) -> Result<Option<ActiveFile>> {
    let Some(repository_file) =
        existing_active_file_for_config(chain, config.strict_systemd_naming)?
    else {
        return Ok(None);
    };
    // Root inventory refuses disposed files, so root mode archives an
    // unsupported recovered active. Empty valid actives still follow the
    // existing lazy startup lifecycle.
    let unsupported = if config.root_retention {
        UnsupportedActive::Archive {
            sync_on_archive: config.sync_on_archive,
        }
    } else {
        UnsupportedActive::Dispose
    };
    open_existing_active_file(chain, repository_file, boot_id, unsupported)
}

pub(super) fn rotation_state_for_active(
    rotation_policy: &RotationPolicy,
    active_file: Option<&ActiveFile>,
) -> RotationState {
    let mut rotation_state = RotationState::new(rotation_policy);
    if let Some(active_file) = active_file {
        rotation_state.observe_existing(
            &active_file.writer,
            active_file.journal_file.journal_header_ref().n_entries,
        );
    }
    rotation_state
}

pub(super) fn initial_log_clock(chain: &OwnedChain, config: &Config) -> Result<RealtimeClock> {
    if let Some(tail_realtime) = chain.tail_realtime(config.strict_systemd_naming)? {
        Ok(RealtimeClock::with_initial(tail_realtime))
    } else if let Some(seed) = config.fresh_realtime_seed_usec {
        Ok(RealtimeClock::with_initial(Microseconds::new(seed)))
    } else {
        Ok(RealtimeClock::new())
    }
}

pub(super) struct StartupActiveFile {
    pub(super) active_file: Option<ActiveFile>,
    pub(super) boot_id: uuid::Uuid,
    pub(super) seqnum_id: uuid::Uuid,
    pub(super) current_seqnum: u64,
}

pub(super) struct StartupState {
    pub(super) chain: OwnedChain,
    pub(super) config: Config,
    pub(super) active_file: Option<ActiveFile>,
    pub(super) rotation_state: RotationState,
    pub(super) boot_id: uuid::Uuid,
    pub(super) seqnum_id: uuid::Uuid,
    pub(super) current_seqnum: u64,
    pub(super) clock: RealtimeClock,
    pub(super) last_boot_clock: Option<(uuid::Uuid, u64)>,
}

pub(super) fn normalize_config(mut config: Config) -> Result<Config> {
    validate_config(&config)?;
    config.rotation_policy = derive_rotation_policy(&config);
    Ok(config)
}

pub(super) fn create_startup_chain(path: &Path, config: &Config) -> Result<OwnedChain> {
    let machine_id = resolve_machine_id(config)?;
    create_chain(path, config.origin.source.clone(), machine_id)
}

pub(super) fn open_startup_active_file(
    chain: &mut OwnedChain,
    config: &Config,
) -> Result<StartupActiveFile> {
    let (boot_id, mut seqnum_id, mut current_seqnum) = initial_sequence_identity(chain, config)?;
    replace_strict_online_chain_file(
        chain,
        config.strict_systemd_naming,
        boot_id,
        config.sync_on_archive,
    )?;
    let active_file = open_existing_active_for_config(chain, config, boot_id)?;
    if let Some(active_file) = &active_file {
        let header = active_file.journal_file.journal_header_ref();
        seqnum_id = uuid::Uuid::from_bytes(header.seqnum_id);
        current_seqnum = header.tail_entry_seqnum;
    }

    Ok(StartupActiveFile {
        active_file,
        boot_id,
        seqnum_id,
        current_seqnum,
    })
}

pub(super) fn build_startup_state(path: &Path, config: Config) -> Result<StartupState> {
    let config = normalize_config(config)?;
    if config.root_retention {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                super::inspect_root_retention(path, &config.origin.source)?;
            }
        }
    }
    let mut chain = create_startup_chain(path, &config)?;
    let startup_active = open_startup_active_file(&mut chain, &config)?;
    let rotation_state =
        rotation_state_for_active(&config.rotation_policy, startup_active.active_file.as_ref());
    let last_boot_clock = chain.tail_boot_clock(config.strict_systemd_naming)?;
    let clock = initial_log_clock(&chain, &config)?;

    Ok(StartupState {
        chain,
        config,
        active_file: startup_active.active_file,
        rotation_state,
        boot_id: startup_active.boot_id,
        seqnum_id: startup_active.seqnum_id,
        current_seqnum: startup_active.current_seqnum,
        clock,
        last_boot_clock,
    })
}
