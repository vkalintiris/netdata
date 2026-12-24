// SPDX-License-Identifier: GPL-3.0-or-later

//! Where the files of the manager are, and how it reads and writes them.
//!
//! All are in directories that only root can change, and everybody may read them but the locks.

use crate::start::trusted_path;
use crate::sys::check;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::ffi::CString;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// More than any of these files needs.
const MAX_SIZE: u64 = 1 << 20;

/// Of every JSON file here. A later version that writes something else raises it.
const FORMAT: u64 = 1;

#[derive(Clone, Debug)]
pub struct Places {
    /// The administrator's.
    pub config: PathBuf,
    /// What must survive a restart of the system. Programs run from here.
    pub state: PathBuf,
    /// What must not.
    pub run: PathBuf,
}

impl Places {
    pub fn of_this_system() -> Self {
        Places {
            config: "/etc/netdata-manager".into(),
            state: "/var/lib/netdata-manager".into(),
            run: "/run/netdata-manager".into(),
        }
    }

    pub fn configuration(&self) -> PathBuf {
        self.config.join("config.yaml")
    }

    pub fn store(&self) -> PathBuf {
        self.state.join("store")
    }

    /// An OCI layout without any archive, for changes that need none.
    pub fn empty_layout(&self) -> PathBuf {
        self.state.join("empty-layout")
    }

    /// Written by whoever has the store open.
    pub fn changes(&self) -> PathBuf {
        self.state.join("changes.json")
    }

    /// What the downloader fills, as an OCI layout. Only root can enter it.
    pub fn downloads(&self) -> PathBuf {
        self.state.join("downloads")
    }

    /// Written by whoever uses the downloader.
    pub fn checks(&self) -> PathBuf {
        self.state.join("checks.json")
    }

    /// Written by the service.
    pub fn schedule(&self) -> PathBuf {
        self.state.join("schedule.json")
    }

    /// Written by the service.
    pub fn history(&self) -> PathBuf {
        self.state.join("history.json")
    }

    /// Room for the records of a return, on a disk that is full.
    pub fn reserve(&self) -> PathBuf {
        self.state.join("reserve")
    }

    /// What the system had before nd-manager. The package writes it, and it exists until the migration is complete.
    pub fn before(&self) -> PathBuf {
        self.state.join("before")
    }

    /// The unit of a static installation, or nothing. It exists while no Agent has used the state that was copied from there,
    /// so that the way back is open.
    pub fn unused_copy(&self) -> PathBuf {
        self.state.join("unused-copy")
    }

    /// How the migration goes. Written by whoever has its lock.
    pub fn migration(&self) -> PathBuf {
        self.run.join("migration.json")
    }

    pub fn migration_lock(&self) -> PathBuf {
        self.run.join("migration.lock")
    }

    pub fn lock(&self) -> PathBuf {
        self.run.join("lock")
    }

    pub fn status(&self) -> PathBuf {
        self.run.join("status.json")
    }

    /// Creates the directories that are missing. Afterwards nobody but root can change what is in them.
    pub fn prepare(&self) -> Result<Self, String> {
        Ok(Places {
            config: self.config.clone(),
            state: own_directory(&self.state)?,
            run: own_directory(&self.run)?,
        })
    }
}

pub fn own_directory(path: &Path) -> Result<PathBuf, String> {
    let error = |e: io::Error| format!("{}: {e}", path.display());
    match DirBuilder::new().mode(0o755).create(path) {
        // The umask may have taken something away.
        Ok(()) => fs::set_permissions(path, Permissions::from_mode(0o755)).map_err(error)?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(error(e)),
    }
    let real = trusted(path)?;
    // Sticky directories are fine on the way, but not here.
    if fs::metadata(&real).map_err(error)?.mode() & 0o022 != 0 {
        return Err(not_private(path));
    }
    Ok(real)
}

/// The real path of something that only root can change.
pub fn trusted(path: &Path) -> Result<PathBuf, String> {
    trusted_path(path)
        .map_err(|e| format!("{e}. Make root its owner, and let nobody else write to it"))
}

fn not_private(path: &Path) -> String {
    let path = path.display();
    format!("{path} can be changed by users other than root: chown root:root and chmod go-w it")
}

/// None if there is no such file.
pub fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let error = |e: io::Error| format!("{}: {e}", path.display());
    // Opening a FIFO would wait.
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let file = match OpenOptions::new().read(true).custom_flags(flags).open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other.map_err(error)?,
    };
    if !file.metadata().map_err(error)?.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    let mut data = Vec::new();
    file.take(MAX_SIZE + 1)
        .read_to_end(&mut data)
        .map_err(error)?;
    if data.len() as u64 > MAX_SIZE {
        return Err(format!("{} is too large", path.display()));
    }
    Ok(Some(data))
}

/// Replaces a file at once and for good: after a crash or a loss of power it is the old one or the new one.
pub fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut new = path.as_os_str().to_owned();
    new.push(".new");
    let new = PathBuf::from(new);
    write_and_rename(&new, path, data).inspect_err(|_| {
        // On a full disk, others need the room.
        let _ = fs::remove_file(&new);
    })
}

fn write_and_rename(new: &Path, path: &Path, data: &[u8]) -> io::Result<()> {
    match fs::remove_file(new) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = OpenOptions::new().write(true).create_new(true).open(new)?;
    // Whatever the umask is.
    file.set_permissions(Permissions::from_mode(0o644))?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::rename(new, path)?;
    File::open(path.parent().expect("a file is in a directory"))?.sync_all()
}

/// Reads what [`save`] wrote. The default if there is no such file.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> Result<T, String> {
    let Some(data) = read(path)? else {
        return Ok(T::default());
    };
    let error = |e: String| {
        format!(
            "{} is damaged ({e}): run 'nd-manager repair'",
            path.display()
        )
    };
    let mut value: Value = serde_json::from_slice(&data).map_err(|e| error(e.to_string()))?;
    let format = value.as_object_mut().and_then(|o| o.remove("format"));
    match format.as_ref().and_then(Value::as_u64) {
        Some(FORMAT) => serde_json::from_value(value).map_err(|e| error(e.to_string())),
        Some(later) if later > FORMAT => Err(format!(
            "{} was written by a later version of the 'netdata' package: update the package with the system's package manager",
            path.display()
        )),
        _ => Err(error("it has no format".into())),
    }
}

pub fn save(path: &Path, content: &impl Serialize) -> Result<(), String> {
    let mut value = serde_json::to_value(content).map_err(|e| e.to_string())?;
    let object = value.as_object_mut().expect("only structures are saved");
    object.insert("format".into(), FORMAT.into());
    let mut text = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
    text.push(b'\n');
    write(path, &text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// What a file system has left for everybody.
pub struct Room {
    pub bytes: u64,
    /// None if it does not count them.
    pub files: Option<u64>,
}

pub fn room(path: &Path) -> Result<Room, String> {
    let found = statvfs(path)?;
    // Not all systems have the same types here.
    #[allow(clippy::unnecessary_cast)]
    Ok(Room {
        bytes: (found.f_bavail as u64).saturating_mul(found.f_frsize as u64),
        files: (found.f_files != 0).then_some(found.f_favail as u64),
    })
}

fn statvfs(path: &Path) -> Result<libc::statvfs, String> {
    let name = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: the path is a valid string, and statvfs is plain data the call fills in.
    let found = unsafe {
        let mut found: libc::statvfs = std::mem::zeroed();
        check(libc::statvfs(name.as_ptr(), &mut found)).map(|_| found)
    };
    found.map_err(|e| format!("{}: {e}", path.display()))
}

/// Programs run from here, which a mount option can forbid.
pub fn check_executable(path: &Path) -> Result<(), String> {
    if statvfs(path)?.f_flag & libc::ST_NOEXEC == 0 {
        return Ok(());
    }
    Err(format!(
        "programs cannot run from {}, because its file system is mounted with 'noexec': mount it without, or put this directory on another one",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    type Content = BTreeMap<String, u64>;

    #[test]
    fn files_are_replaced_and_checked() {
        let dir = std::env::temp_dir().join(format!("nd-files-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.json");
        assert_eq!(load::<Content>(&path), Ok(Content::new()));

        // What a crash left behind is no obstacle, whatever it is.
        std::os::unix::fs::symlink("/etc/passwd", dir.join("x.json.new")).unwrap();
        let content = Content::from([("a".into(), 1)]);
        save(&path, &content).unwrap();
        assert_eq!(load(&path), Ok(content));
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o644);

        for (text, problem) in [
            ("", "damaged"),
            ("[1]", "no format"),
            (r#"{"a":1}"#, "no format"),
            (r#"{"format":1,"a":"b"}"#, "damaged"),
            (r#"{"format":2}"#, "later version"),
        ] {
            fs::write(&path, text).unwrap();
            let error = load::<Content>(&path).unwrap_err();
            assert!(error.contains(problem), "{text}: {error}");
        }
        fs::write(&path, vec![b' '; MAX_SIZE as usize + 1]).unwrap();
        assert!(load::<Content>(&path).unwrap_err().contains("too large"));

        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", &path).unwrap();
        assert!(read(&path).is_err());
        assert!(read(&dir).unwrap_err().contains("not a file"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
