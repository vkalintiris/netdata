// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, lchown, symlink};

use nix::sys::socket::{AddressFamily, SockFlag, SockType, socket};

use super::*;

fn unix_socket() -> OwnedFd {
    socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )
    .unwrap()
}

/// A directory with everything in it of one user. As root that is somebody else, as the rules know root.
struct Place {
    dir: tempfile::TempDir,
    user: Owner,
}

impl Place {
    /// `None`, with a line that says so, for a root that knows no other user: in a user namespace with one user.
    fn new() -> Option<Self> {
        let dir = tempfile::tempdir().unwrap();
        let meta = dir.path().metadata().unwrap();
        let id = |id: u32| if id == 0 { 12345 } else { id };
        // on BSD a new directory has the group of the one that it is in
        let user = Owner {
            uid: id(meta.uid()),
            gid: id(nix::unistd::getegid().as_raw()),
        };
        if let Err(e) = lchown(dir.path(), Some(user.uid), Some(user.gid)) {
            assert_eq!(e.raw_os_error(), Some(libc::EINVAL), "{e}");
            let _ = nd_test::has("user besides root", false);
            return None;
        }
        Some(Self { dir, user })
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn own(&self, name: &str) {
        // no change for a user that is not root
        lchown(self.at(name), Some(self.user.uid), Some(self.user.gid)).unwrap();
    }

    fn file(&self, name: &str, text: &str) {
        fs::write(self.at(name), text).unwrap();
        self.own(name);
    }

    fn dir(&self, name: &str) {
        fs::create_dir(self.at(name)).unwrap();
        self.own(name);
    }

    fn link(&self, target: impl AsRef<Path>, name: &str) {
        symlink(target, self.at(name)).unwrap();
        self.own(name);
    }

    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.at(name)).unwrap()
    }

    /// For whom the files here are those of somebody else.
    fn other(&self) -> Owner {
        Owner {
            uid: self.user.uid + 1,
            gid: self.user.gid,
        }
    }

    fn log(&self, name: &str, user: Owner) -> io::Result<File> {
        open_log_as_root(&self.at(name), Some(user.uid)).map(|log| match log {
            Log::File(file) => file,
            Log::Stream(stream) => panic!("{stream:?}"),
        })
    }

    fn pid(&self, name: &str, user: Owner) -> io::Result<File> {
        open_pid_file(&self.at(name), Some(user.uid))
    }
}

fn why<T>(result: io::Result<T>) -> String {
    match result {
        Ok(_) => "it was opened".to_owned(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_log_is_made_or_continued() {
    let Some(place) = Place::new() else { return };
    for user in [place.user, place.other()] {
        place
            .log("a.log", user)
            .unwrap()
            .write_all(b"line\n")
            .unwrap();
    }
    assert_eq!(place.text("a.log"), "line\nline\n");
    assert!(place.log("none/a.log", place.user).is_err());
    assert!(place.log("", place.user).is_err());
}

#[test]
fn a_link_of_others_leads_only_to_files_of_the_user() {
    let Some(place) = Place::new() else { return };
    place.file("file", "old\n");
    place.link("file", "a.log");
    place.link(place.at("a.log"), "b.log");
    place.link("missing", "c.log");
    for name in ["a.log", "b.log"] {
        let mut file = place.log(name, place.user).unwrap();
        file.write_all(b"new\n").unwrap();
        let error = why(place.log(name, place.other()));
        assert!(error.contains("netdata.conf"), "{error}");
    }
    assert_eq!(place.text("file"), "old\nnew\nnew\n");
    assert!(why(place.log("c.log", place.user)).contains("netdata.conf"));
    assert!(!place.at("missing").exists());

    place.link("loop", "loop");
    assert!(place.log("loop", place.user).is_err());
}

#[test]
fn a_link_to_a_standard_stream_is_one_whoever_made_it() {
    let Some(place) = Place::new() else { return };
    for (name, meaning) in KNOWN {
        place.link(name, "a.log");
        let found = find(
            &place.at("a.log"),
            Some(place.other().uid),
            LastLink::JudgeByOwner,
        )
        .unwrap();
        assert!(
            matches!(found, Found::Known(known) if known == meaning),
            "{name}"
        );
        fs::remove_file(place.at("a.log")).unwrap();
    }
    place.link("/dev/null", "null.log");
    place.log("null.log", place.other()).unwrap();
    for name in ["/dev/zero", "/dev/../dev/null"] {
        place.link(name, "a.log");
        assert!(place.log("a.log", place.user).is_err(), "{name}");
        fs::remove_file(place.at("a.log")).unwrap();
    }
}

#[test]
fn a_directory_behind_a_link_of_others_must_be_the_users() {
    let Some(place) = Place::new() else { return };
    place.dir("dir");
    place.link("dir", "link");
    place.log("link/a.log", place.user).unwrap();
    place.pid("link/pid", place.user).unwrap();
    assert!(place.log("link/b.log", place.other()).is_err());
    assert!(place.pid("link/pid2", place.other()).is_err());
    // the parent of a directory of the user is judged by itself
    place.link("dir/../..", "up");
    let above = fs::metadata(place.at("up")).unwrap().uid();
    // on macOS that parent is the user's own: each user has a directory for temporary files
    if above != place.user.uid {
        assert!(place.log("up/nd-log-test-never-made", place.user).is_err());
    }
    assert_eq!(fs::read_dir(place.at("dir")).unwrap().count(), 2);
}

#[test]
fn files_with_several_names_are_used_only_by_their_user() {
    let Some(place) = Place::new() else { return };
    place.file("file", "old");
    fs::hard_link(place.at("file"), place.at("a.log")).unwrap();
    place.log("a.log", place.user).unwrap();
    assert!(why(place.log("a.log", place.other())).contains("several names"));
    assert!(why(place.pid("a.log", place.user)).contains("one name"));
    assert_eq!(place.text("file"), "old");

    let file = File::open(place.at("file")).unwrap();
    assert!(why(give(&file, place.other())).contains("several names"));
    give(&file, place.user).unwrap();
}

#[test]
fn the_pid_file_is_a_file_of_its_own() {
    let Some(place) = Place::new() else { return };
    place.file("file", "old");
    place.link("file", "link");
    place.link("missing", "dangling");
    place.dir("dir");
    nix::unistd::mkfifo(&place.at("fifo"), Mode::S_IRWXU).unwrap();
    for name in ["link", "dangling", "dir", "fifo"] {
        assert!(place.pid(name, place.user).is_err(), "{name}");
    }
    assert_eq!(place.text("file"), "old");
    assert!(!place.at("missing").exists());

    place.pid("file", place.other()).unwrap();
    assert_eq!(place.text("file"), "");
    place.pid("new", place.user).unwrap();
    assert_eq!(place.text("new"), "");
}

#[test]
fn a_pipe_stays_whose_it_is() {
    let pipe = io::pipe().unwrap().0;
    let nobody = Owner { uid: 1, gid: 1 };
    give(&pipe, nobody).unwrap();
}

#[test]
fn what_is_the_users_already_is_left_alone() {
    let Some(place) = Place::new() else { return };
    place.dir("dir");
    place.file("dir/file", "");
    fs::hard_link(place.at("dir/file"), place.at("name")).unwrap();
    place.link("/", "link");
    place.link("dir", "to-dir");
    for dir in ["", "to-dir"] {
        let problems = give_dir(&place.at(dir), place.user, true);
        assert_eq!(problems, Vec::<String>::new());
    }
    let problems = give_dir(&place.at("link"), place.user, false);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(give_dir(&place.at("none"), place.user, false).len(), 1);
}

#[test]
fn a_tree_that_is_too_deep_or_full_of_problems_ends() {
    let Some(place) = Place::new() else { return };
    let mut deep = String::new();
    for _ in 0..MOST_LEVELS + 5 {
        deep.push_str("d/");
        place.dir(&deep);
    }
    let problems = give_dir(place.dir.path(), place.user, true);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("too many directories"));

    place.dir("full");
    for n in 0..MOST_PROBLEMS + 5 {
        let name = format!("full/{n}");
        place.file(&name, "");
        fs::hard_link(place.at(&name), place.at(&format!("{n}"))).unwrap();
    }
    // the directory itself can be given away by root only
    let mut giving = Giving {
        owner: place.other(),
        recursive: false,
        problems: Problems::default(),
    };
    let (dir, mut stat) = open_dir(nix::fcntl::AT_FDCWD, &place.at("full")).unwrap();
    stat.st_uid = giving.owner.uid;
    giving.directory(dir, &stat, &place.at("full"), 0).unwrap();
    let problems = giving.problems.told(&place.at("full"));
    assert_eq!(problems.len(), MOST_PROBLEMS + 1);
    assert!(problems[0].contains("several names"), "{problems:?}");
    assert!(problems[MOST_PROBLEMS].starts_with("5 more"));
    assert_eq!(
        fs::metadata(place.at("full/0")).unwrap().uid(),
        place.user.uid
    );
}

#[test]
fn a_link_of_root_beside_a_group_that_can_write_is_trusted() {
    let made = |mode: libc::mode_t, uid: u32, names: libc::nlink_t| {
        let mut stat = fstat(File::open("/").unwrap()).unwrap();
        (stat.st_mode, stat.st_uid, stat.st_nlink) = (mode, uid, names);
        stat
    };
    let dir = |mode, uid| made(libc::S_IFDIR | mode, uid, 2);
    let link = |uid, names| made(libc::S_IFLNK | 0o777, uid, names);
    let top = Hands::of(&dir(0o755, 0));
    for (dirs, link, trusted) in [
        (&[dir(0o775, 0)][..], link(0, 1), true),
        (&[dir(0o775, 0)], link(0, 2), false),
        (&[dir(0o775, 0)], link(1000, 1), false),
        (&[dir(0o775, 1000)], link(0, 1), false),
        (&[dir(0o1777, 0)], link(0, 1), false),
        (&[dir(0o775, 0), dir(0o755, 0)], link(0, 1), true),
        (&[dir(0o755, 1000), dir(0o755, 0)], link(0, 1), false),
        (&[dir(0o755, 0)], link(1000, 1), true),
    ] {
        let hands = dirs
            .iter()
            .fold(top, |hands, dir| hands.and(Hands::of(dir)));
        assert_eq!(hands.made(&link), trusted);
    }
}

#[test]
fn only_a_file_of_a_sane_size_is_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    fs::write(at("file"), "12345").unwrap();
    symlink("file", at("link")).unwrap();
    nix::unistd::mkfifo(&at("fifo"), Mode::S_IRWXU).unwrap();
    symlink("/dev/zero", at("zero")).unwrap();
    symlink("/dev/null", at("null")).unwrap();
    assert_eq!(read(&at("link"), 5).unwrap(), b"12345");
    assert_eq!(read(&at("null"), 5).unwrap(), b"");
    let refused = |name: &str, most| read(&at(name), most).unwrap_err().kind();
    assert_eq!(refused("file", 4), io::ErrorKind::FileTooLarge);
    assert_eq!(refused("missing", 5), io::ErrorKind::NotFound);
    for name in ["fifo", "zero", "."] {
        assert_eq!(refused(name, 5), io::ErrorKind::InvalidInput, "{name}");
    }
}

#[test]
fn what_the_daemon_reads_is_judged_as_its_logs() {
    let Some(place) = Place::new() else { return };
    place.dir("dir");
    place.file("dir/file", "old");
    place.link("dir/file", "link");
    place.link("dir", "to-dir");
    nix::unistd::mkfifo(&place.at("fifo"), Mode::S_IRWXU).unwrap();
    let file = |name: &str, user: Owner| open_identity_as_root(&place.at(name), Some(user.uid));
    let dir = |name: &str, user: Owner| open_own_dir_as_root(&place.at(name), Some(user.uid));
    for name in ["dir/file", "link", "to-dir/file"] {
        file(name, place.user).unwrap();
    }
    file("dir/file", place.other()).unwrap();
    dir("to-dir", place.user).unwrap();
    for name in ["link", "to-dir/file"] {
        assert!(why(file(name, place.other())).contains("does not belong"));
    }
    assert!(why(dir("to-dir", place.other())).contains("does not belong"));
    assert!(file("fifo", place.user).is_err());
    assert_eq!(
        file("none", place.user).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
fn a_pipe_with_configuration_is_read_to_its_end() {
    let (from, mut to) = io::pipe().unwrap();
    let path = PathBuf::from(format!("/dev/fd/{}", from.as_raw_fd()));
    if !nd_test::has("name for every descriptor in /dev/fd", path.exists()) {
        return;
    }
    let writer = std::thread::spawn(move || {
        for _ in 0..2 {
            to.write_all(&[b'x'; 5000]).unwrap();
            // so that the reader has to wait for the second part
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    assert_eq!(
        read_named(&path, 10_000, nd_test::LIMIT).unwrap().len(),
        10_000
    );
    writer.join().unwrap();
    assert!(read(&path, 10_000).is_err());

    let (from, mut to) = io::pipe().unwrap();
    let path = PathBuf::from(format!("/dev/fd/{}", from.as_raw_fd()));
    let short = Duration::from_millis(200);
    let failed = |most| read_named(&path, most, short).unwrap_err().kind();
    assert_eq!(failed(5), io::ErrorKind::TimedOut);
    to.write_all(b"123456").unwrap();
    assert_eq!(failed(5), io::ErrorKind::FileTooLarge);
}

#[test]
fn links_of_others_are_found_at_every_level() {
    let Some(place) = Place::new() else { return };
    place.dir("dir");
    place.file("dir/file", "");
    place.link("missing", "dir/link");
    place.link("dir", "to-dir");
    place.link("/dev/stdout", "dir/log");
    let dirs = [place.at("dir"), place.at(""), place.at("none")];
    let (links, all) = links_of_others(dirs.iter().map(PathBuf::as_path));
    assert_eq!(links, [place.at("dir/link"), place.at("to-dir")]);
    assert_eq!(all, 2);
}

#[test]
fn only_a_regular_file_is_opened() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    fs::write(at("file"), "x").unwrap();
    symlink("file", at("link")).unwrap();
    symlink("missing", at("dangling")).unwrap();
    nix::unistd::mkfifo(&at("fifo"), Mode::S_IRWXU).unwrap();
    let mut options = OpenOptions::new();
    options.read(true);
    let open = |name: &str, links| open_regular(&at(name), &options, links).map(drop);
    open("file", Links::Refused).unwrap();
    open("link", Links::Followed).unwrap();
    for name in ["link", "dangling"] {
        assert!(why(open(name, Links::Refused)).contains("a link"), "{name}");
    }
    for name in ["fifo", ".", "/dev/null"] {
        let refused = open(name, Links::Followed).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{name}");
    }
    options.write(true).create(true);
    open_regular(&at("new"), &options, Links::Refused).unwrap();
    assert!(at("new").exists());
}

#[test]
fn a_private_directory_is_closed_to_others() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a/b");
    create_private_dir(&path, 0o700).unwrap();
    create_private_dir(&path, 0o700).unwrap();
    assert_eq!(path.metadata().unwrap().mode() & 0o077, 0);
}

#[test]
fn a_name_is_stored_as_it_is() {
    assert_eq!(name_on_disk("a:b"), "a:b");
}

#[test]
fn a_new_socket_can_be_opened_to_all() {
    let dir = tempfile::tempdir().unwrap();
    let place = make_place_for_socket(&dir.path().join("sock"), None).unwrap();
    assert!(place.open_to_all().is_err());
    let path = dir.path().join("sock");
    place.bind(unix_socket()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    place.open_to_all().unwrap();
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o666);
}

#[test]
fn only_an_old_socket_makes_place_for_a_new_one() {
    let Some(place) = Place::new() else { return };
    place.dir("dir");
    place.file("dir/file", "old");
    place.link("file", "dir/link");
    place.link("dir", "to-dir");
    let make = |name: &str, user: Owner| make_place_as_root(&place.at(name), Some(user.uid));
    for _ in 0..2 {
        let made = make("to-dir/sock", place.user).unwrap();
        made.bind(unix_socket()).unwrap();
        let kind = fs::symlink_metadata(place.at("dir/sock")).unwrap();
        assert!(kind.file_type().is_socket());
    }
    assert!(make("to-dir/sock", place.other()).is_err());
    assert!(why(make("dir/file", place.user).map(drop)).contains("not a socket"));
    assert!(why(make("dir/link", place.user).map(drop)).contains("is a link"));
    assert_eq!(fs::read_dir(place.at("dir")).unwrap().count(), 3);
}

#[test]
fn a_directory_that_all_can_write_is_not_for_root_alone() {
    let Some(place) = Place::new() else { return };
    assert!(!is_for_root_alone(&place.at("file")));
    assert!(!is_for_root_alone(Path::new("/none/at/all")));
}

#[test]
fn a_directory_of_root_is_for_root_alone() {
    let etc = fs::metadata("/etc").unwrap();
    let is_of_root = etc.uid() == 0 && etc.mode() & 0o022 == 0;
    if nd_test::has("/etc of root alone", is_of_root) {
        assert!(is_for_root_alone(Path::new("/etc/nd-files-never-made")));
    }
}
