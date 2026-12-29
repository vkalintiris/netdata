// SPDX-License-Identifier: GPL-3.0-or-later
//! The machine GUID: the identity of this agent, kept in `<varlib>/registry/netdata.public.unique.id`.

use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nd_text::uuid::{self, Uuid};

/// Identifiers that packages and build machines shipped by mistake. A host that has one gets a new one.
const BLACKLIST: [&str; 27] = [
    // third party packaging
    "8a795b0c-2311-11e6-8563-000c295076a6",
    "4aed1458-1c3e-11e6-a53f-000c290fc8f5",
    // GitHub runners
    "a177c1dc-09d9-11f0-a920-0242ac110002",
    "983624e2-09d9-11f0-b90c-0242ac110002",
    "477f97ae-09d9-11f0-903d-0242ac110002",
    "ded81380-09e1-11f0-ae4c-0242ac110002",
    "9abc69ec-09d9-11f0-a8a4-0242ac110002",
    "68a2d17a-0aa2-11f0-97f3-0242ac110002",
    "6499dbbe-0aa2-11f0-9ccd-0242ac110002",
    "a9708cba-0aa2-11f0-98b6-0242ac110002",
    "26903986-0aab-11f0-818e-0242ac110002",
    "ab576242-0aa2-11f0-89c3-0242ac110002",
    "eab387c6-0b6b-11f0-b715-0242ac110002",
    "eaee7dfe-0b6b-11f0-870f-0242ac110002",
    "c7d4e6b4-0b6b-11f0-878c-0242ac110002",
    "40ac6d48-0b74-11f0-9cf4-0242ac110002",
    "e366fc5a-0b6b-11f0-bd77-0242ac110002",
    "c5955806-0c34-11f0-a302-0242ac110002",
    "1d4d05d0-0c35-11f0-a01d-0242ac110002",
    "edfc72b0-0c35-11f0-8e50-0242ac110002",
    "536a030e-0c3d-11f0-837b-0242ac110002",
    "10846e2e-0c35-11f0-8422-0242ac110002",
    "4339f742-0dc7-11f0-838c-0242ac110002",
    "3f28d7e0-0dc7-11f0-b75f-0242ac110002",
    "41815788-0dc7-11f0-88e0-0242ac110002",
    "104b408a-0dd0-11f0-8ca5-0242ac110002",
    "8e45bc30-0dc7-11f0-8e50-0242ac110002",
];

const FILE_NAME: &str = "netdata.public.unique.id";
const TEXT_LENGTH: usize = 36;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineGuid {
    pub uuid: Uuid,
    /// 36 characters, lower case.
    pub text: String,
    /// When the file was written.
    pub last_modified_ut: u64,
    /// Ready in advance for the crash report, which cannot format it.
    pub last_modified_rfc3339: String,
}

impl MachineGuid {
    fn new(uuid: Uuid, last_modified_ut: u64) -> Self {
        Self {
            uuid,
            text: uuid::unparse_lower(&uuid),
            last_modified_ut,
            last_modified_rfc3339: nd_text::datetime::rfc3339(last_modified_ut, 2, true),
        }
    }
}

fn is_blacklisted(uuid: &Uuid) -> bool {
    let text = uuid::unparse_lower(uuid);
    let found = BLACKLIST.contains(&text.as_str());
    if found {
        tracing::info!(
            "MACHINE_GUID: blacklisted machine GUID '{text}' found, generating new one."
        );
    }
    found
}

fn read_file(filename: &Path) -> Result<MachineGuid, &'static str> {
    // without blocking, so that a fifo in its place cannot hang the daemon
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open(filename)
        .map_err(|_| "cannot open")?;
    let metadata = file.metadata().map_err(|_| "cannot stat")?;
    if !metadata.is_file() {
        return Err("not a regular file");
    }

    let mut text = [0; TEXT_LENGTH];
    let read = loop {
        match file.read(&mut text) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            other => break other,
        }
    };
    if read.ok() != Some(TEXT_LENGTH) {
        return Err("cannot read");
    }
    let uuid = uuid::parse(text).ok_or("cannot parse")?;
    if uuid::is_null(&uuid) {
        return Err("zero GUID in");
    }
    if is_blacklisted(&uuid) {
        return Err("blacklisted GUID in");
    }

    let modified = (metadata.mtime() as u64)
        .wrapping_mul(1_000_000)
        .wrapping_add(metadata.mtime_nsec() as u64 / 1000);
    tracing::info!("MACHINE_GUID: GUID read from file '{}'", filename.display());
    Ok(MachineGuid::new(uuid, modified))
}

/// Writes through a temporary file of its own and a rename, so that a reader sees the old or the new one.
fn write_file(directory: &Path, filename: &Path, guid: &MachineGuid) -> io::Result<()> {
    let random = ::uuid::Uuid::new_v4().simple();
    let mut temporary = filename.as_os_str().to_owned();
    temporary.push(format!(".tmp.{random}"));
    let temporary = PathBuf::from(temporary);

    // read-only for everyone, less the umask
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o444)
        .open(&temporary)?;

    let published = (|| {
        file.write_all(guid.text.as_bytes())?;
        let at: SystemTime = UNIX_EPOCH + Duration::from_micros(guid.last_modified_ut);
        if let Err(e) = file.set_times(FileTimes::new().set_accessed(at).set_modified(at)) {
            tracing::error!(
                "MACHINE_GUID: cannot update the timestamps of '{}': {e}",
                temporary.display()
            );
        }
        file.sync_all()?;
        fs::rename(&temporary, filename)?;
        File::open(directory)?.sync_all()
    })();

    if published.is_err()
        && let Err(e) = fs::remove_file(&temporary)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::error!(
            "MACHINE_GUID: cannot remove the temporary GUID file '{}': {e}",
            temporary.display()
        );
    }
    published
}

/// Saves a new GUID, or returns the one another process saved first.
fn publish(directory: &Path, filename: &Path, guid: MachineGuid) -> MachineGuid {
    if let Err(e) = fs::DirBuilder::new().mode(0o775).create(directory)
        && !(e.kind() == io::ErrorKind::AlreadyExists && directory.is_dir())
    {
        tracing::error!(
            "MACHINE_GUID: cannot create directory '{}': {e}",
            directory.display()
        );
        return guid;
    }

    // the lock file stays, so that every contender locks the same inode
    let mut lock_filename = filename.as_os_str().to_owned();
    lock_filename.push(".lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_filename)
        .and_then(|lock| lock.lock().map(|()| lock));
    let _lock = match lock {
        Ok(lock) => lock,
        Err(e) => {
            tracing::error!(
                "MACHINE_GUID: cannot acquire publication lock '{}': {e}",
                Path::new(&lock_filename).display()
            );
            return guid;
        }
    };

    if let Ok(published) = read_file(filename) {
        return published;
    }
    match write_file(directory, filename, &guid) {
        Ok(()) => tracing::info!("MACHINE_GUID: GUID saved to file '{}'", filename.display()),
        Err(e) => tracing::error!(
            "MACHINE_GUID: cannot save GUID to file '{}': {e}",
            filename.display()
        ),
    }
    guid
}

/// `machine_guid_get()`: reads the GUID of this agent, or makes one and saves it. `fallback` is the GUID the status
/// file remembers. It always returns one, saved or not. The daemon calls it once and exports the text as
/// `NETDATA_REGISTRY_UNIQUE_ID`. It blocks while another process holds the lock.
pub fn machine_guid(varlib_dir: &Path, fallback: Option<Uuid>) -> MachineGuid {
    let directory = varlib_dir.join("registry");
    let filename = directory.join(FILE_NAME);

    match read_file(&filename) {
        Ok(guid) => return guid,
        Err(why) => tracing::error!(
            "MACHINE_GUID: failed to read GUID from file '{}': {why}",
            filename.display()
        ),
    }

    let uuid = match fallback.filter(|u| !uuid::is_null(u) && !is_blacklisted(u)) {
        Some(uuid) => {
            tracing::info!("MACHINE_GUID: got previous GUID from daemon status file");
            uuid
        }
        None => {
            tracing::info!("MACHINE_GUID: generating a new GUID");
            ::uuid::Uuid::new_v4().into_bytes()
        }
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64);

    publish(&directory, &filename, MachineGuid::new(uuid, now))
}

#[cfg(test)]
mod tests;
