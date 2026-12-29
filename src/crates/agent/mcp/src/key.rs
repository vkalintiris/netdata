// SPDX-License-Identifier: GPL-3.0-or-later
//! The developer preview key: a UUID in a file that only its owner reads. Who knows it may do everything over MCP,
//! when the agent is claimed. C: `api/mcp_auth.c`.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use uuid::Uuid;

/// The file of the key, in the library directory of the daemon.
const FILE: &str = "mcp_dev_preview_api_key";
/// The length of a UUID with hyphens.
const LENGTH: usize = 36;

pub struct PreviewKey {
    key: String,
    path: PathBuf,
    claimed: Box<dyn Fn() -> bool + Send + Sync>,
}

/// Opens a regular file; a pipe or a device in its place would block or lose the key.
fn open(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    let not_a_file = || io::Error::other("the key file is not a regular file");
    if fs::metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(not_a_file());
    }
    let file = options.custom_flags(libc::O_NONBLOCK).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_a_file());
    }
    Ok(file)
}

fn load(path: &Path) -> io::Result<Option<String>> {
    let file = match open(path, OpenOptions::new().read(true)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(LENGTH as u64 + 2).read_to_end(&mut bytes)?;
    let text = String::from_utf8(bytes).unwrap_or_default();
    let key = text.strip_suffix('\n').unwrap_or(&text);
    let valid = key.len() == LENGTH && Uuid::try_parse(key).is_ok();
    Ok(valid.then(|| key.to_string()))
}

fn generate(path: &Path) -> io::Result<String> {
    let key = Uuid::new_v4().to_string();
    let mut file = open(
        path,
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600),
    )?;
    // the mode of a file that was there is corrected before the key is in it
    file.set_permissions(Permissions::from_mode(0o600))?;
    file.set_len(0)?;
    writeln!(file, "{key}")?;
    Ok(key)
}

impl PreviewKey {
    /// The key of the directory; a new one when there is none or the file holds something else.
    pub fn open(
        directory: &Path,
        claimed: impl Fn() -> bool + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let path = directory.join(FILE);
        let key = match load(&path)? {
            Some(key) => key,
            None => generate(&path)?,
        };
        Ok(Self {
            key,
            path,
            claimed: Box::new(claimed),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether this is the key, and the agent may be opened by it. The time taken does not say how close a wrong
    /// key is.
    pub fn verify(&self, given: &[u8]) -> bool {
        if !(self.claimed)() || given.len() != self.key.len() {
            return false;
        }
        given
            .iter()
            .zip(self.key.bytes())
            .fold(0, |differences, (a, b)| differences | (a ^ b))
            == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_made_once_and_only_its_owner_reads_it() {
        let directory = tempfile::tempdir().unwrap();
        let first = PreviewKey::open(directory.path(), || true).unwrap();
        let text = fs::read_to_string(first.path()).unwrap();
        assert_eq!(text, format!("{}\n", first.key));
        let mode = fs::metadata(first.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let again = PreviewKey::open(directory.path(), || true).unwrap();
        assert!(again.verify(first.key.as_bytes()));
        assert!(!again.verify(b""));
        assert!(!again.verify(Uuid::new_v4().to_string().as_bytes()));
    }

    #[test]
    fn a_key_opens_nothing_while_the_agent_is_not_claimed() {
        let directory = tempfile::tempdir().unwrap();
        let key = PreviewKey::open(directory.path(), || false).unwrap();
        assert!(!key.verify(key.key.as_bytes()));
    }

    #[test]
    fn a_file_with_something_else_is_written_again() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join(FILE),
            "not a key, and longer than a key is\n",
        )
        .unwrap();
        let key = PreviewKey::open(directory.path(), || true).unwrap();
        assert!(Uuid::try_parse(&key.key).is_ok());
    }

    #[test]
    fn a_directory_in_its_place_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join(FILE)).unwrap();
        assert!(PreviewKey::open(directory.path(), || true).is_err());
    }
}
