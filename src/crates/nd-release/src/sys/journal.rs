// SPDX-License-Identifier: GPL-3.0-or-later

//! What a loss of power could leave on the disk.
//!
//! Records what the store does to a directory, and makes from it the images that a file system could have after a loss
//! of power. The rules are those that every file system keeps, and no more: the contents of a file are on disk once the
//! file was flushed, and a change of a name once a directory it is in was. Until then, each change may be there or
//! not, whatever happened to those before it. A move is one change, never half of it.
//!
//! The flush of the whole file system does not count. It may hide errors, see [`Dir::sync_tree`], so the store must be
//! right without it.

use super::{AsFd, Dir, Kind, OsStr, OsString, rfs};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

/// A file or directory, whatever its names are. Inode numbers are used again, these are not.
type Id = usize;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Node {
    Dir,
    /// The contents, and whether it is a program. Until both reach the disk, the file is empty.
    File(Vec<u8>, bool),
    Link(PathBuf),
}

#[derive(Clone, Debug)]
enum Op {
    New(Id, Node),
    Data(Id, Node),
    /// A directory gets an entry, or loses one.
    Set(Id, OsString, Id),
    Unset(Id, OsString),
    /// An entry with what it leads to.
    Move(Id, Id, OsString, Id, OsString),
    /// Two directories trade what they have under one name: what the first and the second have afterwards.
    Exchange(Id, Id, OsString, Id, Id),
    Flush(Id),
}

type Entries<'a> = BTreeMap<&'a OsStr, Id>;

pub type Image = BTreeMap<PathBuf, Node>;

#[derive(Default)]
pub struct Journal {
    ops: Vec<Op>,
    /// The changes before this one are on disk.
    start: usize,
    ids: HashMap<u64, Id>,
}

thread_local!(static JOURNAL: RefCell<Option<Journal>> = const { RefCell::new(None) });

/// Records what is done from now on. Everything that is there now is on disk.
pub fn start(root: &Path) {
    let mut journal = Journal::default();
    journal.scan(root);
    journal.start = journal.ops.len();
    JOURNAL.set(Some(journal));
}

pub fn stop() -> Journal {
    JOURNAL.take().expect("it was started")
}

/// How much was recorded so far.
pub fn len() -> usize {
    JOURNAL.with_borrow(|journal| journal.as_ref().map_or(0, Journal::len))
}

fn record(work: impl FnOnce(&mut Journal)) {
    JOURNAL.with_borrow_mut(|journal| {
        if let Some(journal) = journal {
            work(journal);
        }
    });
}

fn ino(fd: impl AsFd) -> u64 {
    rfs::fstat(fd).unwrap().st_ino
}

pub fn created(dir: &Dir, name: &OsStr) {
    record(|journal| {
        let path = dir.join(name);
        let node = match dir.kind(name).unwrap().unwrap() {
            Kind::Dir => Node::Dir,
            Kind::File => Node::File(Vec::new(), false),
            Kind::Link => Node::Link(fs::read_link(&path).unwrap()),
            Kind::Other => unreachable!(),
        };
        let id = journal.add(path.symlink_metadata().unwrap().ino(), node);
        journal.set(ino(&dir.fd), name, id);
    });
}

pub fn linked(dir: &Dir, name: &OsStr) {
    record(|journal| {
        let id = journal.ids[&dir.join(name).symlink_metadata().unwrap().ino()];
        journal.set(ino(&dir.fd), name, id);
    });
}

pub fn written(dir: &Dir, name: &OsStr) {
    record(|journal| {
        let path = dir.join(name);
        let meta = path.symlink_metadata().unwrap();
        let id = journal.ids[&meta.ino()];
        journal.ops.push(Op::Data(id, read(&path, &meta)));
    });
}

pub fn moved(from: &Dir, name: &OsStr, to: &Dir, new: &OsStr) {
    record(|journal| {
        let id = journal.ids[&to.join(new).symlink_metadata().unwrap().ino()];
        let (from, to) = (journal.ids[&ino(&from.fd)], journal.ids[&ino(&to.fd)]);
        journal
            .ops
            .push(Op::Move(id, from, name.into(), to, new.into()));
    });
}

pub fn exchanged(one: &Dir, two: &Dir, name: &OsStr) {
    record(|journal| {
        let id = |dir: &Dir| journal.ids[&dir.join(name).symlink_metadata().unwrap().ino()];
        let dir = |dir: &Dir| journal.ids[&ino(&dir.fd)];
        let op = Op::Exchange(dir(one), id(one), name.into(), dir(two), id(two));
        journal.ops.push(op);
    });
}

pub fn removed(dir: &Dir, name: &OsStr) {
    record(|journal| {
        let dir = journal.ids[&ino(&dir.fd)];
        journal.ops.push(Op::Unset(dir, name.into()));
    });
}

pub fn flushed(fd: impl AsFd) {
    record(|journal| {
        let id = journal.ids[&ino(fd)];
        journal.ops.push(Op::Flush(id));
    });
}

fn read(path: &Path, meta: &fs::Metadata) -> Node {
    Node::File(fs::read(path).unwrap(), meta.mode() & 0o100 != 0)
}

impl Journal {
    fn add(&mut self, ino: u64, node: Node) -> Id {
        let id = self.ops.len();
        self.ids.insert(ino, id);
        self.ops.push(Op::New(id, node));
        id
    }

    fn set(&mut self, dir: u64, name: &OsStr, id: Id) {
        let dir = self.ids[&dir];
        self.ops.push(Op::Set(dir, name.into(), id));
    }

    fn scan(&mut self, path: &Path) -> Id {
        let meta = path.symlink_metadata().unwrap();
        if let Some(id) = self.ids.get(&meta.ino()) {
            return *id;
        }
        if meta.is_symlink() {
            return self.add(meta.ino(), Node::Link(fs::read_link(path).unwrap()));
        }
        if meta.is_file() {
            return self.add(meta.ino(), read(path, &meta));
        }
        let id = self.add(meta.ino(), Node::Dir);
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let child = self.scan(&entry.path());
            self.ops.push(Op::Set(id, entry.file_name(), child));
        }
        id
    }

    /// How many changes were recorded. Power can be lost after each number of them.
    pub fn len(&self) -> usize {
        self.ops.len() - self.start
    }

    /// Those of the first `n` changes that may not have reached the disk, except changes of the names in `boring`, which
    /// is a directory in the root.
    pub fn unflushed(&self, n: usize, boring: &str) -> Vec<usize> {
        let boring = self.ops.iter().find_map(|op| match op {
            Op::Set(0, name, id) if name == boring => Some(*id),
            _ => None,
        });
        let mut unflushed: Vec<usize> = Vec::new();
        for at in self.start..self.start + n {
            match &self.ops[at] {
                Op::New(..) => {}
                Op::Flush(id) => unflushed.retain(|i| match &self.ops[*i] {
                    Op::Data(file, _) => file != id,
                    Op::Set(dir, ..) | Op::Unset(dir, _) => dir != id,
                    Op::Move(_, from, _, to, _) | Op::Exchange(from, _, _, to, _) => {
                        from != id && to != id
                    }
                    Op::New(..) | Op::Flush(_) => unreachable!(),
                }),
                Op::Set(dir, ..) | Op::Unset(dir, _) if Some(*dir) == boring => {}
                _ => unflushed.push(at),
            }
        }
        unflushed
    }

    /// Whether no loss of power after the first `n` changes could undo any of them, except in `boring`.
    pub fn is_settled(&self, n: usize, boring: &str) -> bool {
        let (_, dirs) = self.replay(n, &BTreeSet::new());
        let mut elsewhere = BTreeSet::new();
        let mut left = vec![0];
        while let Some(id) = left.pop() {
            elsewhere.insert(id);
            let entries = dirs[id]
                .iter()
                .filter(|(name, _)| id != 0 || **name != boring);
            left.extend(entries.map(|(_, child)| *child));
        }
        self.unflushed(n, boring)
            .iter()
            .all(|at| match &self.ops[*at] {
                Op::Data(id, _) | Op::Set(id, ..) | Op::Unset(id, _) => !elsewhere.contains(id),
                _ => false,
            })
    }

    /// The disk after the first `n` changes, without those that were lost.
    pub fn image(&self, n: usize, lost: &BTreeSet<usize>) -> Image {
        let (nodes, dirs) = self.replay(n, lost);
        let mut image = Image::new();
        let mut left = vec![(0, PathBuf::new())];
        while let Some((id, path)) = left.pop() {
            for (name, child) in &dirs[id] {
                let path = path.join(name);
                let node = nodes[*child].expect("it was created before it got a name");
                image.insert(path.clone(), node.clone());
                left.push((*child, path));
            }
        }
        image
    }

    fn replay(&self, n: usize, lost: &BTreeSet<usize>) -> (Vec<Option<&Node>>, Vec<Entries<'_>>) {
        // Both by the number of the file or directory.
        let mut nodes: Vec<Option<&Node>> = vec![None; self.start + n];
        let mut dirs: Vec<Entries> = vec![BTreeMap::new(); self.start + n];
        for (at, op) in self.ops[..self.start + n].iter().enumerate() {
            if lost.contains(&at) {
                continue;
            }
            match op {
                Op::New(id, node) | Op::Data(id, node) => nodes[*id] = Some(node),
                Op::Set(dir, name, id) => _ = dirs[*dir].insert(name, *id),
                Op::Unset(dir, name) => _ = dirs[*dir].remove(&**name),
                // It implies that the entry was there, even if its creation was not flushed.
                Op::Move(id, from, name, to, new) => {
                    if dirs[*from].get(&**name) == Some(id) {
                        dirs[*from].remove(&**name);
                    }
                    dirs[*to].insert(new, *id);
                }
                Op::Exchange(one, in_one, name, two, in_two) => {
                    dirs[*one].insert(name, *in_one);
                    dirs[*two].insert(name, *in_two);
                }
                Op::Flush(_) => {}
            }
        }
        (nodes, dirs)
    }
}

/// Puts an image into an empty directory. A file with several names becomes several files.
pub fn write(image: &Image, to: &Path) {
    for (path, node) in image {
        let path = to.join(path);
        let mode = |mode| fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
        match node {
            Node::Dir => {
                fs::create_dir(&path).unwrap();
                mode(0o755);
            }
            Node::File(data, program) => {
                fs::write(&path, data).unwrap();
                mode(if *program { 0o755 } else { 0o644 });
            }
            Node::Link(target) => symlink(target, &path).unwrap(),
        }
    }
}
