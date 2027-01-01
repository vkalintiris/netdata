// SPDX-License-Identifier: GPL-3.0-or-later
//! Files that take the place of others. Mostly they get their name only when they are complete: who opens the name finds the
//! old file or the new one, never a part of either.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::family::storage::{
    create_new, private_file, remove_file, rename_over, sync_directory_of, sync_to_medium,
};

/// Who may use a file that is made. It has these rights before anything is in it. On Windows [`Access::GroupReads`] is as
/// [`private_file`], and [`Access::EverybodyReads`] as [`Access::Usual`], which there is what the directory says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// What the umask leaves, as for any file.
    Usual,
    /// The user writes, the group reads, nobody else does either.
    GroupReads,
    /// Everybody reads, the user and the group write, whatever the umask is.
    EverybodyReads,
    /// The same as of the file that is replaced; [`Access::Usual`] when there is none.
    Kept,
}

/// A file under a temporary name, which [`NewFile::replace`] puts in the place of another. If that does not happen, nothing
/// is left of it.
#[derive(Debug)]
pub struct NewFile {
    file: File,
    temporary: PathBuf,
    target: PathBuf,
    replaced: bool,
}

impl NewFile {
    /// `temporary` is in the directory of `target`, and nobody else uses it: what an earlier run left there is removed. That
    /// can be a link, which is not followed.
    pub fn create(temporary: PathBuf, target: PathBuf, access: Access) -> io::Result<Self> {
        let create = || create_new(&temporary, access, &target);
        let file = match create() {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                remove_file(&temporary)?;
                create()
            }
            result => result,
        }?;
        Ok(Self {
            file,
            temporary,
            target,
            replaced: false,
        })
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    /// Gives it its name. The disk may learn of the name before it has the content: after a loss of power the file can be
    /// empty.
    pub fn replace(mut self) -> io::Result<()> {
        rename_over(&self.temporary, &self.target)?;
        self.replaced = true;
        Ok(())
    }

    /// Gives it its name when the content is on the disk, and returns when the name is there too: a loss of power leaves
    /// the old file or the new one, and after `Ok` the new one. After an error it can be either.
    pub fn replace_synced(self) -> io::Result<()> {
        sync_to_medium(&self.file)?;
        let target = self.target.clone();
        self.replace()?;
        sync_directory_of(&target)
    }
}

impl Write for NewFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        if !self.replaced {
            let _ = fs::remove_file(&self.temporary);
        }
    }
}

/// Replaces a file, or makes it, as [`NewFile::replace_synced`] does. A link of this name is replaced too. The temporary name
/// is that of the file with `.tmp`, so two threads must not replace the same file at once.
pub fn replace_file(path: &Path, content: &[u8], access: Access) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let mut new = NewFile::create(temporary.into(), path.to_owned(), access)?;
    new.write_all(content)?;
    new.replace_synced()
}

/// Makes a [`private_file`] with this content, in the place of what has the name, even a link. So nobody can have it open
/// from before. It is not there for a moment, and nothing is left of one that cannot be written.
pub fn write_private_file(path: &Path, content: &[u8]) -> io::Result<()> {
    match remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    private_file(path)?.write_all(content).inspect_err(|_| {
        // the error of the write is the one to report
        let _ = fs::remove_file(path);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn names(dir: &Path) -> Vec<String> {
        let entries = fs::read_dir(dir).unwrap();
        let mut names: Vec<_> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_file_is_replaced_as_a_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        replace_file(&path, b"a longer first text", Access::Usual).unwrap();
        let mut reader = File::open(&path).unwrap();
        match replace_file(&path, b"second", Access::Usual) {
            // who has the old one open keeps it
            Ok(()) => assert_eq!(
                io::read_to_string(&mut reader).unwrap(),
                "a longer first text"
            ),
            // Server 2016 replaces no file that is open
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                assert_eq!(names(dir.path()), ["file"]);
                drop(reader);
                replace_file(&path, b"second", Access::Usual).unwrap();
            }
        }
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert_eq!(names(dir.path()), ["file"]);
    }

    #[test]
    fn a_file_that_is_not_finished_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        fs::write(at("file"), "old").unwrap();
        let mut new = NewFile::create(at("new"), at("file"), Access::Usual).unwrap();
        new.write_all(b"half").unwrap();
        assert_eq!(names(dir.path()), ["file", "new"]);
        drop(new);
        assert_eq!(names(dir.path()), ["file"]);
        assert_eq!(fs::read(at("file")).unwrap(), b"old");

        fs::create_dir(at("directory")).unwrap();
        assert!(replace_file(&at("directory"), b"new", Access::Usual).is_err());
        assert_eq!(names(dir.path()), ["directory", "file"]);
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    use super::tests::names;
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn a_leftover_is_removed_and_a_link_in_its_place_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        fs::write(at("other"), "of others").unwrap();
        symlink(at("other"), at("file.tmp")).unwrap();
        replace_file(&at("file"), b"new", Access::GroupReads).unwrap();
        assert_eq!(fs::read(at("other")).unwrap(), b"of others");
        assert_eq!(names(dir.path()), ["file", "other"]);

        fs::create_dir(at("file.tmp")).unwrap();
        assert!(replace_file(&at("file"), b"newer", Access::Usual).is_err());
        assert_eq!(fs::read(at("file")).unwrap(), b"new");
    }

    #[test]
    fn the_rights_are_those_that_were_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let after = |access| {
            replace_file(&path, b"", access).unwrap();
            mode(&path)
        };
        assert_eq!(after(Access::GroupReads) & 0o137, 0);
        assert_eq!(after(Access::EverybodyReads), 0o664);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o604)).unwrap();
        assert_eq!(after(Access::Kept), 0o604);
        fs::remove_file(&path).unwrap();
        assert_eq!(after(Access::Kept), after(Access::Usual));
    }
}
