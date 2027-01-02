// SPDX-License-Identifier: GPL-3.0-or-later
//! Programs of which nobody but root can change any part: neither the file nor what leads to it.

use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::FileExt;
use std::path::{Component, Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, open as open_path, openat, readlinkat};
use nix::sys::stat::{FileStat, Mode, SFlag, fstat, fstatat};

use crate::platform;

/// Who chose the path, and so how it may look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The build, for one program: the path has no links, and the program does not change who runs it.
    Build,
    /// An administrator who installed a program. Links are followed, and checked like all else on the way. The program
    /// may be setuid, as Exim is: it runs as root in any case.
    Installation,
}

/// A file that passed all checks.
#[derive(Debug)]
pub struct Trusted {
    pub file: File,
    /// Where it is, without links. This name leads to the file for as long as root leaves it there.
    pub path: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Untrusted {
    Missing,
    /// The file, directory or link that is not good, the nearest to the root if there are more.
    Unsafe(PathBuf, Why),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Why {
    NotPlain,
    Owner(u32),
    WritableByGroup(u32),
    WritableByAll,
    AccessControlList,
    Filesystem,
    Link,
    TooManyLinks,
    NotADirectory,
    NotAProgram,
    ChangesWhoRunsIt,
    Unreadable(Errno),
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPlain => write!(f, "is no absolute path without '..'"),
            // Numbers, since a name would have to be asked of a service.
            Self::Owner(user) => write!(f, "belongs to the user with id {user}, not to root"),
            Self::WritableByGroup(group) => {
                write!(f, "is writable by the group with id {group}")
            }
            Self::WritableByAll => write!(f, "is writable by everybody"),
            Self::AccessControlList => write!(f, "has an access control list"),
            Self::Filesystem => write!(
                f,
                "is on a filesystem that a user mounted or that ignores the owners of files"
            ),
            Self::Link => write!(f, "is a link"),
            Self::TooManyLinks => write!(f, "leads through too many links"),
            Self::NotADirectory => write!(f, "is not a directory"),
            Self::NotAProgram => write!(f, "is not an executable file"),
            Self::ChangesWhoRunsIt => write!(f, "is setuid or setgid"),
            Self::Unreadable(error) => write!(f, "cannot be read: {}", error.desc()),
        }
    }
}

/// As many as the kernels follow.
const MOST_LINKS: usize = 32;

/// Opens the file at `path` step by step from the root down. The file, each directory above it and each link on the way
/// must belong to root and be writable by nobody else. What was checked is what is opened: each step starts from the
/// descriptor of the one before.
pub fn open(path: &Path, origin: Origin) -> Result<Trusted, Untrusted> {
    // Not to be held up by a pipe or a device that is there instead of the program.
    let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK;
    let refuse = |place: &Path, why| Untrusted::Unsafe(place.to_owned(), why);

    if !path.is_absolute() {
        return Err(refuse(path, Why::NotPlain));
    }
    let root = open_path("/", flags, Mode::empty())
        .map_err(|error| refuse(Path::new("/"), Why::Unreadable(error)))?;
    // What is still to do, the next part last.
    let mut ahead = parts_from_last(path);
    // The name of what is open. It leads to the same file, since nobody else can change the directories above it.
    let mut place = PathBuf::from("/");
    // All that is open on the way from the root to `place`. A `..` in a link goes back in it.
    let mut above: Vec<OwnedFd> = Vec::new();
    let mut current = root;
    let mut links = 0;

    loop {
        let status = fstat(&current).map_err(|error| refuse(&place, Why::Unreadable(error)))?;
        check_rights(&status, &place)?;
        let Some(name) = ahead.pop() else {
            check_program(&status, origin).map_err(|why| refuse(&place, why))?;
            return Ok(Trusted {
                file: File::from(current),
                path: place,
            });
        };
        if !is_of_type(&status, SFlag::S_IFDIR) {
            return Err(refuse(&place, Why::NotADirectory));
        }
        if name == ".." {
            if origin == Origin::Build {
                return Err(refuse(path, Why::NotPlain));
            }
            // Above the root is the root.
            if let Some(directory) = above.pop() {
                current = directory;
                place.pop();
            }
            continue;
        }

        let next = place.join(&name);
        match openat(&current, name.as_os_str(), flags, Mode::empty()) {
            Ok(opened) => {
                if platform::is_untrusted_filesystem(&opened).unwrap_or(true) {
                    return Err(refuse(&next, Why::Filesystem));
                }
                above.push(std::mem::replace(&mut current, opened));
                place = next;
            }
            Err(Errno::ENOENT) => return Err(Untrusted::Missing),
            // FreeBSD says EMLINK.
            Err(Errno::ELOOP | Errno::EMLINK) if origin == Origin::Installation => {
                links += 1;
                if links > MOST_LINKS {
                    return Err(refuse(path, Why::TooManyLinks));
                }
                let target = read_link(&current, &name, &next)?;
                if target.is_absolute() && !above.is_empty() {
                    current = above.swap_remove(0);
                    above.clear();
                    place = PathBuf::from("/");
                }
                ahead.extend(parts_from_last(&target));
            }
            Err(Errno::ELOOP | Errno::EMLINK) => return Err(refuse(&next, Why::Link)),
            Err(error) => return Err(refuse(&next, Why::Unreadable(error))),
        }
    }
}

/// The names in `path` and its `..`, in reverse order.
fn parts_from_last(path: &Path) -> Vec<OsString> {
    path.components()
        .rev()
        .filter(|part| matches!(part, Component::Normal(_) | Component::ParentDir))
        .map(|part| part.as_os_str().to_owned())
        .collect()
}

/// What the link `name` in `directory` says, if only root could have made it. `place` is its whole path.
fn read_link(directory: &OwnedFd, name: &OsString, place: &Path) -> Result<PathBuf, Untrusted> {
    let refuse = |why| Untrusted::Unsafe(place.to_owned(), why);
    let status = fstatat(directory, name.as_os_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
        .map_err(|error| refuse(Why::Unreadable(error)))?;
    // Its mode says nothing: nobody can write to a link.
    if status.st_uid != 0 {
        return Err(refuse(Why::Owner(status.st_uid)));
    }
    if platform::may_have_hidden_rights(place) {
        return Err(refuse(Why::AccessControlList));
    }
    readlinkat(directory, name.as_os_str())
        .map(PathBuf::from)
        .map_err(|error| refuse(Why::Unreadable(error)))
}

fn mode_of(status: &FileStat) -> Mode {
    Mode::from_bits_truncate(status.st_mode)
}

fn is_of_type(status: &FileStat, kind: SFlag) -> bool {
    status.st_mode & SFlag::S_IFMT.bits() == kind.bits()
}

fn check_rights(status: &FileStat, place: &Path) -> Result<(), Untrusted> {
    let why = match who_else_can_change(status) {
        Some(why) => why,
        None if platform::may_have_hidden_rights(place) => Why::AccessControlList,
        None => return Ok(()),
    };
    Err(Untrusted::Unsafe(place.to_owned(), why))
}

fn who_else_can_change(status: &FileStat) -> Option<Why> {
    let mode = mode_of(status);
    if status.st_uid != 0 {
        Some(Why::Owner(status.st_uid))
    } else if mode.contains(Mode::S_IWOTH) {
        Some(Why::WritableByAll)
    } else if mode.contains(Mode::S_IWGRP) {
        Some(Why::WritableByGroup(status.st_gid))
    } else {
        None
    }
}

/// A regular file that root may execute.
fn check_program(status: &FileStat, origin: Origin) -> Result<(), Why> {
    let mode = mode_of(status);
    if !is_of_type(status, SFlag::S_IFREG) || !mode.contains(Mode::S_IXUSR) {
        Err(Why::NotAProgram)
    } else if origin == Origin::Build && mode.intersects(Mode::S_ISUID | Mode::S_ISGID) {
        Err(Why::ChangesWhoRunsIt)
    } else {
        Ok(())
    }
}

/// Opens an installed program. If it is a script, the program that reads it must be as good: that one runs as root. One
/// step is enough, since the kernel of macOS takes no script for that.
///
/// The libraries that a program loads are not checked. Who installs it must see to them, see `Refusal`.
pub fn open_installed(path: &Path) -> Result<Trusted, Untrusted> {
    let program = open(path, Origin::Installation)?;
    let mut start = [0; 512];
    let count = program.file.read_at(&mut start, 0).map_err(|error| {
        let error = Errno::from_raw(error.raw_os_error().unwrap_or(0));
        Untrusted::Unsafe(program.path.clone(), Why::Unreadable(error))
    })?;
    if let Some(interpreter) = interpreter_in(start.get(..count).unwrap_or_default()) {
        match open(&interpreter, Origin::Installation) {
            // Only root can put one there, so the start may fail by itself.
            Ok(_) | Err(Untrusted::Missing) => {}
            Err(refused) => return Err(refused),
        }
    }
    Ok(program)
}

/// The program that the first line of a script names, read as the kernel of macOS does it: a `#` ends the line too.
fn interpreter_in(start: &[u8]) -> Option<PathBuf> {
    let is_space = |byte: &u8| matches!(byte, b' ' | b'\t');
    let line = start.strip_prefix(b"#!")?;
    let name: Vec<u8> = line
        .iter()
        .copied()
        .skip_while(is_space)
        .take_while(|byte| !is_space(byte) && !matches!(byte, b'\n' | b'#'))
        .collect();
    (!name.is_empty()).then(|| OsString::from_vec(name).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn status(kind: SFlag, mode: u32, owner: u32) -> FileStat {
        let mut status = fstat(File::open("/").expect("the root directory")).expect("its status");
        status.st_mode = kind.bits() | mode as nix::sys::stat::mode_t;
        status.st_uid = owner;
        status.st_gid = 80;
        status
    }

    fn refused(path: &str, origin: Origin) -> Untrusted {
        open(Path::new(path), origin).expect_err("refused")
    }

    #[test]
    fn only_files_of_root_that_others_cannot_write_are_trusted() {
        let why = |mode, owner| who_else_can_change(&status(SFlag::S_IFREG, mode, owner));
        assert_eq!(why(0o755, 0), None);
        assert_eq!(why(0o775, 0), Some(Why::WritableByGroup(80)));
        assert_eq!(why(0o757, 0), Some(Why::WritableByAll));
        assert_eq!(why(0o755, 1000), Some(Why::Owner(1000)));
    }

    #[test]
    fn a_program_is_a_plain_executable_file() {
        let check = |kind, mode, origin| check_program(&status(kind, mode, 0), origin);
        for origin in [Origin::Build, Origin::Installation] {
            assert_eq!(check(SFlag::S_IFREG, 0o755, origin), Ok(()));
            assert_eq!(check(SFlag::S_IFREG, 0o644, origin), Err(Why::NotAProgram));
            assert_eq!(check(SFlag::S_IFDIR, 0o755, origin), Err(Why::NotAProgram));
        }
        for mode in [0o4755, 0o2755] {
            let of_build = check(SFlag::S_IFREG, mode, Origin::Build);
            assert_eq!(of_build, Err(Why::ChangesWhoRunsIt));
            assert_eq!(check(SFlag::S_IFREG, mode, Origin::Installation), Ok(()));
        }
    }

    #[test]
    fn links_relative_paths_and_foreign_directories_are_refused() {
        let why = |path| match refused(path, Origin::Build) {
            Untrusted::Unsafe(_, why) => Some(why),
            Untrusted::Missing => None,
        };
        assert_eq!(why("usr/bin/env"), Some(Why::NotPlain));
        assert_eq!(why("/usr/../usr/bin/env"), Some(Why::NotPlain));
        assert_eq!(why("/usr/no-such-directory/x"), None);
        assert!(matches!(
            why("/tmp/x"),
            Some(Why::WritableByAll | Why::Link)
        ));
        assert_eq!(why("/"), Some(Why::NotAProgram));
        // Other systems mount no /proc by default.
        #[cfg(target_os = "linux")]
        assert!(why("/proc/self/exe").is_some());
    }

    #[test]
    fn a_link_of_a_user_is_named_before_it_is_followed() {
        if !nd_test::has("user other than root", !nix::unistd::getuid().is_root()) {
            return;
        }
        let directory = tempfile::tempdir().expect("a directory");
        let link = directory.path().join("link");
        symlink("/bin/sh", &link).expect("a link");
        let Untrusted::Unsafe(place, why) =
            refused(link.to_str().expect("text"), Origin::Installation)
        else {
            panic!("it is there");
        };
        // Something above the link is the user's already.
        assert!(
            why != Why::Link && place.parent().is_some(),
            "{place:?} {why}"
        );

        // And the link itself, in a directory that is good.
        let user = nix::unistd::getuid().as_raw();
        let place = Path::new("/good/link");
        let open = OwnedFd::from(File::open(directory.path()).expect("the directory"));
        assert_eq!(
            read_link(&open, &"link".into(), place),
            Err(Untrusted::Unsafe(place.into(), Why::Owner(user)))
        );
    }

    /// `/etc` and `/tmp` are links of root there.
    #[test]
    #[cfg(target_os = "macos")]
    fn links_of_root_are_followed_to_what_they_mean() {
        let found = |path| open(Path::new(path), Origin::Installation).map(|found| found.path);
        assert_eq!(found("/bin/sh"), Ok("/bin/sh".into()));
        assert_eq!(found("/usr/../bin/./sh"), Ok("/bin/sh".into()));
        assert_eq!(found("/../../bin/sh"), Ok("/bin/sh".into()));
        assert_eq!(found("/etc/../../bin/sh"), Ok("/bin/sh".into()));
        assert_eq!(
            found("/etc/passwd"),
            Err(Untrusted::Unsafe(
                "/private/etc/passwd".into(),
                Why::NotAProgram
            ))
        );
        assert_eq!(
            found("/tmp/x"),
            Err(Untrusted::Unsafe("/private/tmp".into(), Why::WritableByAll))
        );
        assert_eq!(found("/etc/no-such-program"), Err(Untrusted::Missing));
        assert_eq!(
            refused("/etc/passwd", Origin::Build),
            Untrusted::Unsafe("/etc".into(), Why::Link)
        );
    }

    #[test]
    fn scripts_name_their_interpreter() {
        let name = |text: &str| interpreter_in(text.as_bytes());
        assert_eq!(name("#!/bin/sh\n"), Some("/bin/sh".into()));
        assert_eq!(
            name("#! \t/usr/bin/env python3 -E\n"),
            Some("/usr/bin/env".into())
        );
        assert_eq!(name("#!/bin/sh#x\n"), Some("/bin/sh".into()));
        assert_eq!(name("#!python\n"), Some("python".into()));
        for none in [
            "",
            "#",
            "#!",
            "#!\n/bin/sh",
            "#!  \n",
            "\u{7f}ELF",
            " #!/bin/sh",
        ] {
            assert_eq!(name(none), None, "{none:?}");
        }
    }

    /// If the kernel read a first line in another way, it could run a program that was not checked.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_kernel_finds_the_same_interpreter() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("script");
        // Whether /bin/echo ran. A file that the kernel does not take may go to a shell, for which this is a comment.
        let echoes = |line: &str| {
            fs::write(&path, line).expect("a script");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("a mode");
            let output = Command::new(&path).output();
            output.is_ok_and(|output| !output.stdout.is_empty())
        };
        let (near, far) = (" ".repeat(480), " ".repeat(600));
        for (line, expected) in [
            ("#!/bin/echo\n", true),
            ("#! \t/bin/echo x\n", true),
            ("#!/bin/echo#x\n", true),
            (&format!("#!{near}/bin/echo\n"), true),
            (&format!("#!{far}/bin/echo\n"), false),
            ("#!\n#/bin/echo\n", false),
            ("#!#/bin/echo\n", false),
            ("#!/bin/echo\r\n", false),
        ] {
            let start = line.as_bytes().get(..512).unwrap_or(line.as_bytes());
            let is_echo = interpreter_in(start) == Some("/bin/echo".into());
            assert_eq!((is_echo, echoes(line)), (expected, expected), "{line:?}");
        }

        let inner = directory.path().join("inner");
        fs::write(&inner, "#!/bin/echo\n").expect("a script");
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o755)).expect("a mode");
        assert!(!echoes(&format!("#!{}\n", inner.display())));
    }

    #[test]
    fn reasons_are_told_in_words() {
        let text = |why: Why| format!("'/opt/x' {why}");
        assert_eq!(
            text(Why::Owner(501)),
            "'/opt/x' belongs to the user with id 501, not to root"
        );
        assert_eq!(
            text(Why::WritableByGroup(80)),
            "'/opt/x' is writable by the group with id 80"
        );
    }
}
