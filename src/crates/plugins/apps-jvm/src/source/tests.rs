// SPDX-License-Identifier: GPL-3.0-or-later
//! A tree that looks like `/proc` of one Java process, with a real file behind its map.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;

use super::*;

struct FakeProc {
    dir: tempfile::TempDir,
    owner: Owner,
    inner: u32,
}

impl FakeProc {
    fn new(content: &[u8]) -> FakeProc {
        let dir = tempfile::tempdir().unwrap();
        let owner = Owner {
            pid: 4242,
            start_ticks: 777,
            uid: rustix::process::getuid().as_raw(),
        };
        let proc = FakeProc {
            dir,
            owner,
            inner: 1,
        };
        proc.add(owner, proc.inner, content);
        proc
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("proc")
    }

    fn task(&self, pid: u32) -> PathBuf {
        self.root().join(pid.to_string())
    }

    fn file(&self, pid: u32, inner: u32) -> PathBuf {
        self.dir
            .path()
            .join(format!("root{pid}/tmp/hsperfdata_app/{inner}"))
    }

    /// One more process, in a namespace of its own where it is `inner`.
    fn add(&self, owner: Owner, inner: u32, content: &[u8]) {
        let Owner {
            pid,
            start_ticks,
            uid,
        } = owner;
        let task = self.task(pid);
        fs::create_dir_all(&task).unwrap();
        let file = self.file(pid, inner);
        let directory = file.parent().unwrap();
        fs::create_dir_all(directory).unwrap();
        fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(&file, content).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let _ = symlink(
            self.dir.path().join(format!("root{pid}")),
            task.join("root"),
        );
        fs::write(
            task.join("stat"),
            format!("{pid} (java) S 1{} {start_ticks} 0 0\n", " 0".repeat(17)),
        )
        .unwrap();
        fs::write(
            task.join("status"),
            format!("Name:\tjava\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nNSpid:\t{pid}\t{inner}\n"),
        )
        .unwrap();
        self.map(pid, inner);
    }

    fn map(&self, pid: u32, inner: u32) {
        let stat = fs::metadata(self.file(pid, inner)).unwrap();
        let line = format!(
            "7f0000000000-7f{:010x} rw-s 00000000 {:x}:{:x} {}    /tmp/hsperfdata_app/{inner}\n",
            stat.len(),
            major(stat.dev()),
            minor(stat.dev()),
            stat.ino()
        );
        let text = format!("00400000-00401000 r-xp 00000000 00:00 0 /usr/bin/java\n{line}");
        fs::write(self.task(pid).join("maps"), text).unwrap();
    }

    fn open(&self) -> Result<Source, SourceError> {
        open(&self.root(), self.owner)
    }

    fn refused(&self) -> SourceError {
        match self.open() {
            Ok(_) => panic!("accepted"),
            Err(error) => error,
        }
    }
}

const CONTENT: [u8; 64] = [7; 64];

#[test]
fn the_mapped_file_is_opened_for_reading() {
    let proc = FakeProc::new(&CONTENT);
    let source = proc.open().unwrap();
    let mut bytes = [0; 64];
    assert_eq!(rustix::io::pread(&source.file, &mut bytes, 0), Ok(64));
    assert_eq!(bytes, CONTENT);
    assert_eq!(rustix::io::write(&source.file, b"x"), Err(Errno::BADF));
    assert_eq!(source.verify(proc.owner), Ok(()));
}

#[test]
fn another_process_or_user_is_refused() {
    let mut proc = FakeProc::new(&CONTENT);
    proc.owner.start_ticks += 1;
    assert_eq!(proc.refused(), SourceError::Ambiguous);
    proc.owner.start_ticks -= 1;
    proc.owner.uid += 1;
    assert_eq!(proc.refused(), SourceError::Ambiguous);
    proc.owner.uid -= 1;
    proc.owner.pid += 1;
    assert_eq!(proc.refused(), SourceError::NoFile);
}

#[test]
fn a_file_that_is_not_private_is_refused() {
    let proc = FakeProc::new(&CONTENT);
    let file = proc.file(4242, 1);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(proc.refused(), SourceError::Ambiguous);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&file, file.with_file_name("other")).unwrap();
    assert_eq!(proc.refused(), SourceError::Ambiguous);
    fs::remove_file(file.with_file_name("other")).unwrap();

    let directory = file.parent().unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(proc.refused(), SourceError::Ambiguous);
}

#[test]
fn a_replaced_file_is_refused() {
    let proc = FakeProc::new(&CONTENT);
    let source = proc.open().unwrap();
    let file = proc.file(4242, 1);

    // a link in place of the file is not followed
    let moved = file.with_file_name("moved");
    fs::rename(&file, &moved).unwrap();
    symlink(&moved, &file).unwrap();
    assert_eq!(proc.refused(), SourceError::Ambiguous);

    // another inode under the same name does not match the map
    fs::remove_file(&file).unwrap();
    fs::write(&file, CONTENT).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(proc.refused(), SourceError::Ambiguous);
    assert_eq!(source.verify(proc.owner), Err(SourceError::Ambiguous));
}

#[test]
fn only_one_mapping_of_the_right_kind_counts() {
    let proc = FakeProc::new(&CONTENT);
    let maps = proc.task(4242).join("maps");
    let good = fs::read_to_string(&maps).unwrap();

    fs::write(&maps, good.replace("rw-s", "rw-p")).unwrap();
    assert_eq!(proc.refused(), SourceError::NoFile);
    fs::write(&maps, good.replace("/1\n", "/1 (deleted)\n")).unwrap();
    assert_eq!(proc.refused(), SourceError::NoFile);
    fs::write(&maps, format!("{good}{good}")).unwrap();
    assert_eq!(proc.refused(), SourceError::Ambiguous);
    fs::write(&maps, "x".repeat(MAPS_LIMIT as usize + 1)).unwrap();
    assert_eq!(proc.refused(), SourceError::Limit);
}
