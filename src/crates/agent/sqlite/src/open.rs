// SPDX-License-Identifier: GPL-3.0-or-later
//! Opens the three databases, in the order of `sql_init_meta_database()`, `sql_init_context_database()` and
//! `ml_init()`.

use crate::{
    conn::Conn,
    database::Database,
    failure::{InitFailure, Recovery, codes},
    functions, marker,
    marker::Marker,
    migrate, recover, schema,
    settings::Settings,
    stats::Counters,
};
use rusqlite::{Connection, OpenFlags, ffi};
use std::{
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// `DB_METADATA_VERSION`
pub(crate) const META_VERSION: u32 = 20;
/// `DB_CONTEXT_METADATA_VERSION`
pub(crate) const CONTEXT_VERSION: u32 = 1;
/// `ML_METADATA_VERSION`
pub(crate) const ML_VERSION: u32 = 2;

/// `SQLITE_BUSY_DELAY_MS`, set on the metadata database only.
const META_BUSY_TIMEOUT: Duration = Duration::from_millis(30);

const META_FILE: &str = "netdata-meta.db";
const CONTEXT_FILE: &str = "context-meta.db";
const ML_FILE: &str = "ml.db";

/// Where the databases are.
#[derive(Clone, Debug)]
pub enum Location {
    /// The cache directory of the daemon.
    Directory(PathBuf),
    /// Databases that are gone with their connection, for tests. C migrates none of these, and neither does
    /// this.
    Memory,
}

impl Location {
    pub(crate) fn dir(&self) -> Option<&Path> {
        match self {
            Self::Directory(dir) => Some(dir),
            Self::Memory => None,
        }
    }
}

/// What every open needs.
#[derive(Clone, Debug)]
pub struct Config {
    pub location: Location,
    pub settings: Settings,
    pub counters: Arc<Counters>,
}

impl Config {
    pub fn new(location: Location, settings: Settings) -> Self {
        Self {
            location,
            settings,
            counters: Arc::default(),
        }
    }

    pub(crate) fn path(&self, file: &str) -> Option<PathBuf> {
        self.location.dir().map(|dir| dir.join(file))
    }

    fn connect(
        &self,
        file: &str,
        stage: &'static str,
        marker: Option<Arc<Marker>>,
    ) -> Result<Conn, InitFailure> {
        let path = self.path(file).unwrap_or_else(|| PathBuf::from(":memory:"));
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            // Database::cache_stat() reads the handle while another thread uses it
            | OpenFlags::SQLITE_OPEN_FULL_MUTEX;
        let open = || {
            let db = Connection::open_with_flags(&path, flags)?;
            let conn = Conn::new(db, Arc::clone(&self.counters), marker)?;
            // libsqlite3-sys turns them on, the SQLite of C does not
            conn.raw().pragma_update(None, "foreign_keys", false)?;
            Ok(conn)
        };
        open().map_err(|error: rusqlite::Error| {
            tracing::error!(
                "Failed to initialize database at {}: {error}",
                path.display()
            );
            let (code, extended_code) = codes(&error);
            InitFailure {
                stage,
                statement: String::new(),
                code,
                extended_code,
                os_errno: if code == ffi::SQLITE_CANTOPEN {
                    open_errno(&path)
                } else {
                    0
                },
                recovery: Recovery::None,
            }
        })
    }

    /// Those of `configure_sqlite_database()`, in its order.
    pub(crate) fn pragmas(&self, version: u32, synchronous: &str) -> [String; 8] {
        let s = &self.settings;
        [
            // before the first table, or it has no effect
            format!("auto_vacuum={}", s.auto_vacuum),
            format!("synchronous={synchronous}"),
            format!("journal_mode={}", s.journal_mode),
            format!("temp_store={}", s.temp_store),
            format!("journal_size_limit={}", s.journal_size_limit),
            format!("cache_size={}", s.cache_size),
            format!("user_version={version}"),
            "optimize=0x10002".to_string(),
        ]
    }

    /// `configure_sqlite_database()`: the same pragmas, in the same order, on all three files.
    fn configure(&self, conn: &Conn, version: u32, stage: &'static str) -> Result<(), InitFailure> {
        for pragma in self.pragmas(version, &self.settings.synchronous) {
            conn.init_batch(&[format!("PRAGMA {pragma}")], stage)?;
        }
        Ok(())
    }
}

/// SQLite could not open the file and the handle that knew why is gone: try the same open again.
fn open_errno(path: &Path) -> i32 {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .err()
        .and_then(|error| error.raw_os_error())
        .unwrap_or(0)
}

fn database(
    name: &'static str,
    config: &Config,
    file: &str,
    conn: Conn,
    marker: Option<Arc<Marker>>,
) -> Database {
    Database::new(
        name,
        config.path(file),
        conn,
        Arc::clone(&config.counters),
        marker,
    )
}

/// Acts on the markers that an earlier run left behind.
fn take_markers(dir: &Path, force_recover: bool) {
    let file = dir.join(META_FILE);
    let recover = marker::consume(&dir.join(marker::META_RECOVER));
    if recover || force_recover {
        recover::recover_database(&file, &dir.join("netdata-meta-recover.db"));
    }
    if force_recover {
        return;
    }
    if marker::consume(&dir.join(marker::META_DELETE)) {
        let bad = dir.join("netdata-meta.bad");
        match fs::rename(&file, &bad) {
            // the user learns why charts and alerts of before are gone, and where they are
            Ok(()) => tracing::error!(
                "The metadata database was damaged: a new one is started, without what the old one had. The old one is \
                 {}",
                bad.display()
            ),
            Err(error) => tracing::error!(
                "Failed to rename {} to {}: {error}",
                file.display(),
                bad.display()
            ),
        }
    }
}

/// Opens `netdata-meta.db`: recovers or replaces a file marked as damaged, migrates it, and creates what it
/// lacks. After an error nothing is left open.
pub fn open_meta(config: &Config) -> Result<Database, InitFailure> {
    if let Some(dir) = config.location.dir() {
        take_markers(dir, false);
    }
    let marker = Arc::new(Marker::meta(config.location.dir().map(Path::to_path_buf)));
    let conn = config.connect(META_FILE, "meta_open", Some(Arc::clone(&marker)))?;

    tracing::info!("SQLite metadata database initialization");
    if let Err(error) = functions::register(conn.raw()) {
        tracing::error!("Failed to register the internal SQL functions: {error}");
    }

    let version = match config.location {
        Location::Directory(_) => migrate::meta(&conn, META_VERSION),
        Location::Memory => META_VERSION,
    };
    config.configure(&conn, version, "meta_config")?;
    conn.init_batch(schema::META, "meta_init")?;
    conn.init_batch(schema::META_CLEANUP, "meta_cleanup")?;
    tracing::info!("SQLite database initialization completed");

    if let Err(error) = conn.raw().busy_timeout(META_BUSY_TIMEOUT) {
        tracing::warn!("SQLITE: Failed to set the busy timeout: {error}");
    }
    Ok(database("METADATA", config, META_FILE, conn, Some(marker)))
}

/// Why [`open_context`] failed, and the database when it could still be opened: C goes on with it.
pub struct ContextInitError {
    pub(crate) failure: InitFailure,
    pub database: Option<Box<Database>>,
}

impl std::fmt::Debug for ContextInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.failure.fmt(f)
    }
}

impl std::fmt::Display for ContextInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.failure, f)
    }
}

impl std::error::Error for ContextInitError {}

/// Opens `context-meta.db` with the metadata database attached as `meta`, and runs `VACUUM` on it. Call it after
/// [`open_meta`], which is the one to migrate that file.
pub fn open_context(config: &Config) -> Result<Database, ContextInitError> {
    let conn = config
        .connect(CONTEXT_FILE, "context_open", None)
        .map_err(|failure| ContextInitError {
            failure,
            database: None,
        })?;
    tracing::info!("SQLite context database initialization");

    let prepare = || {
        let version = match config.location {
            Location::Directory(_) => migrate::context(&conn, CONTEXT_VERSION),
            Location::Memory => CONTEXT_VERSION,
        };
        config.configure(&conn, version, "context_config")?;

        let meta = config
            .path(META_FILE)
            .unwrap_or_else(|| PathBuf::from(":memory:"));
        // a blob keeps the bytes of a path that is not UTF-8, which C pastes into the statement as they are
        let meta = meta.as_os_str().as_bytes();
        conn.execute_uncached("ATTACH DATABASE ?1 as meta", [meta])
            .map_err(|error| {
                tracing::error!("Failed to attach the metadata database: {error}");
                conn.init_failure(&error, "context", "#0".into())
            })?;

        conn.init_batch(schema::CONTEXT, "context_init")?;
        conn.init_batch(schema::CONTEXT_CLEANUP, "context_cleanup")
    };
    let prepared = prepare();

    let database = database("CONTEXT", config, CONTEXT_FILE, conn, None);
    match prepared {
        Ok(()) => Ok(database),
        Err(failure) => Err(ContextInitError {
            failure,
            database: Some(Box::new(database)),
        }),
    }
}

/// Why there is no `ml.db`.
#[derive(Debug)]
pub enum MlInitError {
    /// The marker of a damaged file cannot be removed: opening would only repeat the damage.
    MarkerStuck(io::Error),
    Failed(InitFailure),
}

impl std::fmt::Display for MlInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MarkerStuck(error) => {
                write!(f, "cannot remove the marker of the damaged ml.db: {error}")
            }
            Self::Failed(failure) => failure.fmt(f),
        }
    }
}

impl std::error::Error for MlInitError {}

/// Replaces a `ml.db` that was marked as damaged: the old file is kept aside under a new name.
fn quarantine_ml(dir: &Path) -> Result<(), MlInitError> {
    let sentinel = dir.join(marker::ML_DELETE);
    match fs::remove_file(&sentinel) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            tracing::error!(
                "ML: {} exists but cannot be removed ({error}). ML runs without persistence until it is removed.",
                sentinel.display()
            );
            return Err(MlInitError::MarkerStuck(error));
        }
    }
    let path = dir.join(ML_FILE);
    let bad = dir.join(format!("{ML_FILE}.bad.{}", functions::now_usec()));
    match fs::rename(&path, &bad) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            // try again at the next start
            match nd_sys::private_file(&sentinel) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => tracing::error!(
                    "ML: failed to quarantine ml.db ({error}) and to mark it again ({e}); no retry will happen"
                ),
                _ => tracing::error!(
                    "ML: failed to quarantine ml.db ({error}), will retry at the next start"
                ),
            }
        }
        renamed => {
            let _ = fs::remove_file(dir.join("ml.db-wal"));
            let _ = fs::remove_file(dir.join("ml.db-shm"));
            if renamed.is_ok() {
                tracing::warn!(
                    "ML: quarantined the corrupt ml.db as {}; a fresh one will be created",
                    bad.display()
                );
            }
        }
    }
    Ok(())
}

/// Opens `ml.db`. A corruption error, here or later on the returned database, marks the file to be replaced at
/// the next start and makes [`Database::lock`] refuse it.
pub fn open_ml(config: &Config) -> Result<Database, MlInitError> {
    if let Some(dir) = config.location.dir() {
        quarantine_ml(dir)?;
    }
    let marker = Arc::new(Marker::ml(config.location.dir().map(Path::to_path_buf)));
    let mark = |code: i32| {
        if let Marker::Ml(ml) = &*marker {
            ml.mark_if_corrupt(code);
        }
    };
    let failed = |failure: InitFailure| {
        mark(failure.code);
        MlInitError::Failed(failure)
    };

    let conn = config
        .connect(ML_FILE, "ml_open", Some(Arc::clone(&marker)))
        .map_err(failed)?;
    let version = migrate::ml(&conn, ML_VERSION);
    config
        .configure(&conn, version, "ml_config")
        .map_err(failed)?;
    conn.init_batch(&[schema::ML_MODELS], "ml_models")
        .map_err(failed)?;
    Ok(database("ML", config, ML_FILE, conn, Some(marker)))
}

/// `-W sqlite-meta-recover`: recovers `netdata-meta.db` in `dir`, whether it is marked or not.
pub fn recover_meta(dir: &Path) {
    take_markers(dir, true);
}

fn maintain_meta(config: &Config, statement: &str) -> Result<(), InitFailure> {
    if let Some(dir) = config.location.dir() {
        take_markers(dir, false);
    }
    // no marker: C asks for no recovery from these two
    let conn = config.connect(META_FILE, "meta_open", None)?;
    conn.init_batch(&[statement], "meta_maintenance")
}

/// `-W sqlite-compact`: `VACUUM` on `netdata-meta.db`.
pub fn compact_meta(config: &Config) -> Result<(), InitFailure> {
    maintain_meta(config, "VACUUM")
}

/// `-W sqlite-analyze`: `ANALYZE` on `netdata-meta.db`.
pub fn analyze_meta(config: &Config) -> Result<(), InitFailure> {
    maintain_meta(config, "ANALYZE")
}
