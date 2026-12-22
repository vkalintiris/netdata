// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks a built tree for what a release cannot hold, so that the build fails and not the installation.

use super::{Result, at, walk};
use crate::document::Platform;
use crate::unpack::{split, stays_inside};
use rustix::io::Errno;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub struct Entry {
    pub path: String,
    pub is_dir: bool,
    /// A file that can be executed.
    pub is_program: bool,
    /// Where a link leads, from the root of the tree.
    pub link: Option<PathBuf>,
}

/// What lives outside of all releases.
const STATE: [&str; 3] = ["etc", "run", "var"];

/// What every system has. Any other interpreter would have to come from the release, whose place is not known here.
const INTERPRETERS: [&str; 2] = ["/bin/sh", "/usr/bin/env"];

/// Lists a tree, and what is wrong with it.
pub fn check(root: &Path, platform: &Platform, problems: &mut Vec<String>) -> Result<Vec<Entry>> {
    let owner = root.metadata().map_err(at(root))?.uid();
    let machine = machine(platform);
    if machine.is_none() {
        problems.push(format!("{platform}: programs for it are not known here"));
    }
    let mut entries = Vec::new();
    for name in walk(root)? {
        if let Some(top) = STATE.iter().find(|top| name.starts_with(top)) {
            if name == Path::new(top) {
                problems.push(format!(
                    "{top}/: configuration and state stay outside of a release, remove it"
                ));
            }
            continue;
        }
        let path = root.join(&name);
        let meta = path.symlink_metadata().map_err(at(&path))?;
        let shown = name.display();
        let mut problem = |text: String| problems.push(format!("{shown}: {text}"));
        let Some(depth) = split(name.as_os_str().as_encoded_bytes(), false).map(|p| p.len() - 1)
        else {
            problem("its name is too long or not plain UTF-8 text".into());
            continue;
        };
        if meta.uid() != owner {
            problem(format!(
                "it belongs to uid {} and the tree to uid {owner}: something else than the build may have written it",
                meta.uid()
            ));
        }
        let kind = meta.file_type();
        let mut link = None;
        if kind.is_symlink() {
            let target = fs::read_link(&path).map_err(at(&path))?;
            if !stays_inside(target.as_os_str().as_encoded_bytes(), depth) {
                problem(format!(
                    "it links to {}, but a link must be relative and stay in the release",
                    target.display()
                ));
            } else if !path.exists() {
                problem(format!(
                    "it links to {}, which is not there",
                    target.display()
                ));
            } else {
                link = Some(leads_to(root, &path, &target).map_err(at(&path))?);
            }
        } else if kind.is_file() {
            check_file(&path, &meta, machine, &mut problem).map_err(at(&path))?;
        } else if !kind.is_dir() {
            problem("only files, directories and symbolic links can be in a release".into());
        }
        entries.push(Entry {
            path: shown.to_string(),
            is_dir: kind.is_dir(),
            is_program: kind.is_file() && meta.permissions().mode() & 0o100 != 0,
            link,
        });
    }
    Ok(entries)
}

/// The entry that a link leads to, which may be another link.
fn leads_to(root: &Path, link: &Path, target: &Path) -> io::Result<PathBuf> {
    let next = link.with_file_name(target);
    let found = match (next.parent(), next.file_name()) {
        (Some(dir), Some(name)) => dir.canonicalize()?.join(name),
        _ => next.canonicalize()?,
    };
    let inside = found.strip_prefix(root.canonicalize()?);
    inside.map(Path::to_owned).map_err(io::Error::other)
}

fn check_file(
    path: &Path,
    meta: &Metadata,
    machine: Option<(u8, u16)>,
    problem: &mut impl FnMut(String),
) -> io::Result<()> {
    let mode = meta.permissions().mode();
    if mode & 0o7000 != 0 {
        problem("setuid, setgid and sticky bits get lost: nd-manager gives the privileges".into());
    }
    match rustix::fs::lgetxattr(path, "security.capability", &mut [0; 64][..]) {
        Err(Errno::NODATA | Errno::NOTSUP) => {}
        Ok(_) | Err(Errno::RANGE) => {
            problem("file capabilities get lost: nd-manager gives the privileges".into());
        }
        Err(e) => return Err(e.into()),
    }
    let mut start = Vec::new();
    File::open(path)?.take(256).read_to_end(&mut start)?;
    if let Some(line) = start.strip_prefix(b"#!") {
        let line = line.split(|b| *b == b'\n').next().unwrap_or_default();
        let line = String::from_utf8_lossy(line);
        let interpreter = line.split_whitespace().next().unwrap_or_default();
        if !INTERPRETERS.contains(&interpreter) {
            problem(format!(
                "it is a script for {interpreter:?}, which a system may not have: use one of {}",
                INTERPRETERS.join(", ")
            ));
        }
    }
    let program = elf(&start).filter(|found| found.1 != EM_BPF);
    if program.is_some_and(|found| machine.is_some_and(|expected| found != expected)) {
        problem("it is a program for another kind of processor".into());
    }
    if (program.is_some() || start.starts_with(b"#!")) && mode & 0o100 == 0 {
        problem("it is a program, but it cannot be executed".into());
    }
    Ok(())
}

const EM_BPF: u16 = 247;

/// The class and the machine in the header of a program.
fn elf(start: &[u8]) -> Option<(u8, u16)> {
    let header = start.strip_prefix(b"\x7fELF")?;
    let machine = header.get(14..16)?;
    Some((header[0], u16::from_le_bytes([machine[0], machine[1]])))
}

/// What programs for a platform have there. The header does not tell the versions of 32-bit ARM apart.
fn machine(platform: &Platform) -> Option<(u8, u16)> {
    match platform.to_string().as_str() {
        "linux/386" => Some((1, 3)),
        "linux/amd64" => Some((2, 62)),
        "linux/arm64" => Some((2, 183)),
        "linux/arm/v6" | "linux/arm/v7" => Some((1, 40)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    fn program(class: u8, machine: u8) -> Vec<u8> {
        let mut header = b"\x7fELF".to_vec();
        header.resize(64, 0);
        header[4] = class;
        header[18] = machine;
        header
    }

    fn runnable(path: &Path) {
        fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
    }

    /// The problems of a tree with this in it.
    fn problems(platform: &str, fill: impl FnOnce(&Path)) -> Vec<String> {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("usr")).unwrap();
        fill(temp.path());
        let mut problems = Vec::new();
        let platform = platform.to_owned().try_into().unwrap();
        check(temp.path(), &platform, &mut problems).unwrap();
        problems
    }

    #[track_caller]
    fn refused(reason: &str, fill: impl FnOnce(&Path)) {
        let problems = problems("linux/amd64", fill);
        assert!(
            problems.len() == 1 && problems[0].contains(reason),
            "{problems:?}"
        );
    }

    #[test]
    fn a_plain_tree_is_accepted() {
        let fill = |tree: &Path| {
            fs::write(tree.join("usr/run"), "#!/usr/bin/env bash\n").unwrap();
            fs::write(tree.join("usr/sh"), "#! /bin/sh -\n").unwrap();
            fs::write(tree.join("usr/kernel.o"), program(2, 247)).unwrap();
            fs::write(tree.join("usr/program"), program(2, 62)).unwrap();
            for name in ["run", "sh", "program"] {
                runnable(&tree.join("usr").join(name));
            }
            fs::write(tree.join("empty"), "").unwrap();
            symlink("../usr/run", tree.join("usr/link")).unwrap();
        };
        assert_eq!(problems("linux/amd64", fill), [""; 0]);
    }

    #[test]
    fn entries_tell_their_kind() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("dir")).unwrap();
        for (name, mode) in [
            ("dir/data", 0o644),
            ("dir/group", 0o654),
            ("dir/run", 0o750),
        ] {
            fs::write(temp.path().join(name), "").unwrap();
            fs::set_permissions(temp.path().join(name), PermissionsExt::from_mode(mode)).unwrap();
        }
        let platform = "linux/amd64".to_owned().try_into().unwrap();
        let entries = check(temp.path(), &platform, &mut Vec::new()).unwrap();
        let found: Vec<_> = entries
            .iter()
            .map(|e| (e.path.as_str(), e.is_dir, e.is_program))
            .collect();
        assert_eq!(
            found,
            [
                ("dir", true, false),
                ("dir/data", false, false),
                ("dir/group", false, false),
                ("dir/run", false, true)
            ]
        );
    }

    #[test]
    fn links_tell_where_they_lead() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("usr/dir")).unwrap();
        fs::write(root.join("usr/dir/file"), "").unwrap();
        for (name, target) in [
            ("usr/a", "dir/file"),
            ("usr/b", "a"),
            ("usr/dir/c", "../dir"),
            ("usr/dir/d", ".."),
            ("usr/e", "dir"),
            ("usr/f", "e/file"),
            ("usr/g", ".."),
        ] {
            symlink(target, root.join(name)).unwrap();
        }
        let platform = "linux/amd64".to_owned().try_into().unwrap();
        let mut problems = Vec::new();
        let entries = check(root, &platform, &mut problems).unwrap();
        assert_eq!(problems, [""; 0]);
        let found: Vec<_> = entries
            .iter()
            .filter_map(|e| Some((e.path.as_str(), e.link.as_ref()?.to_str()?)))
            .collect();
        assert_eq!(
            found,
            [
                ("usr/a", "usr/dir/file"),
                ("usr/b", "usr/a"),
                ("usr/dir/c", "usr/dir"),
                ("usr/dir/d", "usr"),
                ("usr/e", "usr/dir"),
                ("usr/f", "usr/dir/file"),
                ("usr/g", ""),
            ]
        );
    }

    #[test]
    fn what_a_release_cannot_hold_is_refused() {
        for mode in [0o4755, 0o2755, 0o1755] {
            refused("setuid", |tree| {
                fs::write(tree.join("usr/x"), "").unwrap();
                fs::set_permissions(tree.join("usr/x"), PermissionsExt::from_mode(mode)).unwrap();
            });
        }
        refused("only files", |tree| {
            UnixListener::bind(tree.join("usr/x")).unwrap();
        });
        refused("name is too long", |tree| {
            fs::write(tree.join("usr/a\nb"), "").unwrap();
        });
        for target in ["/bin/sh", "../../x", "x/../../usr"] {
            refused("must be relative", |tree| {
                symlink(target, tree.join("usr/x")).unwrap();
            });
        }
        refused("not there", |tree| {
            symlink("nothing", tree.join("usr/x")).unwrap();
        });
        refused("\"/opt/netdata/bin/bash\"", |tree| {
            fs::write(tree.join("usr/x"), "#!/opt/netdata/bin/bash\n").unwrap();
            runnable(&tree.join("usr/x"));
        });
        for program in [program(2, 62), b"#!/bin/sh\n".to_vec()] {
            refused("cannot be executed", |tree| {
                fs::write(tree.join("usr/x"), program).unwrap();
            });
        }
    }

    #[test]
    fn state_is_reported_once() {
        for top in ["etc", "run", "var"] {
            refused("remove it", |tree| {
                fs::create_dir_all(tree.join(top).join("lib")).unwrap();
                fs::write(tree.join(top).join("lib/x"), "").unwrap();
            });
        }
        let fill = |tree: &Path| fs::write(tree.join("variable"), "").unwrap();
        assert_eq!(problems("linux/amd64", fill), [""; 0]);
    }

    #[test]
    fn programs_are_for_the_platform() {
        let kinds = [
            ("linux/386", 1, 3),
            ("linux/amd64", 2, 62),
            ("linux/arm64", 2, 183),
            ("linux/arm/v6", 1, 40),
            ("linux/arm/v7", 1, 40),
        ];
        for (platform, ..) in kinds {
            for (_, class, machine) in kinds {
                let own = kinds.contains(&(platform, class, machine));
                let found = problems(platform, |tree| {
                    fs::write(tree.join("usr/x"), program(class, machine)).unwrap();
                    runnable(&tree.join("usr/x"));
                });
                assert_eq!(found.is_empty(), own, "{platform} {machine}: {found:?}");
            }
        }
        assert_eq!(problems("linux/riscv64", |_| ()).len(), 1);
    }
}
