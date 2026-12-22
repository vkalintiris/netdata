// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::files::Files;
use proptest::prelude::*;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use tempfile::TempDir;

/// Builds archives that no tar program would.
#[derive(Clone, Default)]
struct Tar(Vec<u8>);

impl Tar {
    fn raw(mut self, change: impl FnOnce(&mut tar::Header), data: &[u8]) -> Self {
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        change(&mut header);
        header.set_cksum();
        self.0.extend_from_slice(header.as_bytes());
        self.0.extend_from_slice(data);
        self.0.resize(self.0.len().next_multiple_of(512), 0);
        self
    }

    fn entry(self, kind: u8, path: &str, link: &str, mode: u32, data: &[u8]) -> Self {
        self.raw(
            |header| {
                header.set_entry_type(EntryType::new(kind));
                header.set_mode(mode);
                let old = header.as_old_mut();
                old.name[..path.len()].copy_from_slice(path.as_bytes());
                old.linkname[..link.len()].copy_from_slice(link.as_bytes());
            },
            data,
        )
    }

    fn file(self, path: &str, data: &[u8]) -> Self {
        self.entry(b'0', path, "", 0o644, data)
    }

    fn dir(self, path: &str) -> Self {
        self.entry(b'5', path, "", 0o755, b"")
    }

    fn link(self, path: &str, target: &str) -> Self {
        self.entry(b'2', path, target, 0o777, b"")
    }

    fn end(mut self) -> Vec<u8> {
        self.0.extend([0; 1024]);
        self.0
    }
}

fn compress(tar: &[u8]) -> Vec<u8> {
    zstd::encode_all(tar, 3).unwrap()
}

/// What a release would say about these bytes, with room for small archives.
fn describe(blob: &[u8]) -> Artifact {
    Artifact {
        digest: Digest::of(blob),
        size: blob.len() as u64,
        unpacked_size: 1 << 16,
        entries: 100,
    }
}

/// The result, and the directory that was unpacked into. Its parent is empty but for it.
struct Unpacked {
    result: Result<(), UnpackError>,
    temp: TempDir,
}

impl Unpacked {
    fn path(&self, path: &str) -> std::path::PathBuf {
        self.temp.path().join("into").join(path)
    }

    fn mode(&self, path: &str) -> u32 {
        self.path(path).symlink_metadata().unwrap().mode() & 0o7777
    }
}

fn unpack_as(blob: &[u8], artifact: &Artifact) -> Unpacked {
    let temp = tempfile::tempdir().unwrap();
    let into = Dir::open(temp.path())
        .unwrap()
        .make_dir("into", 0o755)
        .unwrap();
    let mut list = Vec::new();
    let result = unpack(blob, artifact, &into, &mut list);
    if result.is_ok() {
        let files: Files = str::from_utf8(&list).unwrap().parse().unwrap();
        assert_eq!(files.changes(&into).unwrap(), []);
    }
    // Nothing may appear next to the directory, whatever was in the archive.
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    Unpacked { result, temp }
}

fn unpack_blob(blob: &[u8]) -> Unpacked {
    unpack_as(blob, &describe(blob))
}

fn unpack_tar(tar: Tar) -> Unpacked {
    unpack_blob(&compress(&tar.end()))
}

#[track_caller]
fn assert_entry(tar: Tar, path: &str, expected: EntryError) {
    match unpack_tar(tar).result {
        Err(UnpackError::Entry { path: p, reason }) => {
            assert_eq!((p.as_str(), reason), (path, expected));
        }
        other => panic!("{path}: {other:?}"),
    }
}

fn sample() -> Tar {
    Tar::default()
        .dir("usr/")
        .dir("usr/bin")
        .entry(b'0', "usr/bin/netdata", "", 0o755, &[7; 5000])
        .file("usr/empty", b"")
        .link("usr/bin/link", "../empty")
        .link("bin", "usr/bin")
}

#[test]
fn a_good_archive_is_unpacked() {
    let out = unpack_tar(sample());
    out.result.as_ref().unwrap();
    assert_eq!(
        std::fs::read(out.path("usr/bin/netdata")).unwrap(),
        [7; 5000]
    );
    assert_eq!(std::fs::read(out.path("bin/link")).unwrap(), b"");
    assert_eq!(out.mode("usr"), 0o755);
    assert_eq!(out.mode("usr/bin/netdata"), 0o755);
    assert_eq!(out.mode("usr/empty"), 0o644);
}

#[test]
fn long_paths_use_the_prefix() {
    let (dir, name) = ("d".repeat(100), "n".repeat(100));
    let tar = Tar::default().dir(&dir).raw(
        |header| {
            header.as_old_mut().name.copy_from_slice(name.as_bytes());
            header.as_ustar_mut().unwrap().prefix[..100].copy_from_slice(dir.as_bytes());
        },
        b"x",
    );
    let out = unpack_tar(tar);
    out.result.as_ref().unwrap();
    assert!(out.path(&dir).join(&name).exists());
}

#[test]
fn paths_that_leave_or_confuse_are_refused() {
    for path in [
        "../evil",
        "/evil",
        "a/../../evil",
        "a/..",
        "..",
        ".",
        "./a",
        "a//b",
        "a/./b",
        "a/",
        "",
        "new\nline",
    ] {
        assert_entry(
            Tar::default().dir("a").file(path, b"x"),
            path,
            EntryError::Path,
        );
    }
    let deep = vec!["d"; MAX_DEPTH + 1].join("/");
    assert_entry(Tar::default().file(&deep, b""), &deep, EntryError::Path);
    let not_text = Tar::default().raw(|h| h.as_old_mut().name[0] = 0xff, b"");
    assert_entry(not_text, "\u{fffd}", EntryError::Path);
    assert_entry(
        Tar::default().file("a/b", b"x"),
        "a/b",
        EntryError::NoDirectory,
    );
    assert_entry(
        Tar::default().file("a", b"").file("a/b", b"x"),
        "a/b",
        EntryError::NoDirectory,
    );
}

#[test]
fn nothing_is_written_through_a_link() {
    assert_entry(
        Tar::default()
            .dir("real")
            .link("a", "real")
            .file("a/b", b"x"),
        "a/b",
        EntryError::NoDirectory,
    );
    assert_entry(
        Tar::default().link("a", "b").file("a", b"x"),
        "a",
        EntryError::Duplicate,
    );
}

#[test]
fn links_stay_inside() {
    for target in [
        "/etc/shadow",
        "/",
        "..",
        "../..",
        "../x",
        "x/../../y",
        "x/..",
        "./x",
        "x//y",
        "",
        "../",
    ] {
        assert_entry(Tar::default().link("l", target), "l", EntryError::Link);
    }
    assert_entry(
        Tar::default().dir("a").link("a/l", "../../x"),
        "a/l",
        EntryError::Link,
    );
    // Counting names alone would take the last one for a link to a place inside.
    assert_entry(
        Tar::default()
            .dir("x")
            .dir("a")
            .dir("a/b")
            .link("a/b/c", "../../x")
            .link("l", "a/b/c/../../y"),
        "l",
        EntryError::Link,
    );
    for target in ["../x", "..", "../../x", "../..", "x/y"] {
        let out = unpack_tar(Tar::default().dir("a").dir("a/b").link("a/b/l", target));
        out.result.as_ref().unwrap();
        assert_eq!(
            std::fs::read_link(out.path("a/b/l")).unwrap(),
            Path::new(target)
        );
    }
}

#[test]
fn only_files_directories_and_links() {
    // Hard links, devices, FIFOs, contiguous and sparse files, GNU long names and links, PAX headers, unknown types.
    for kind in *b"13467SKLxgZ" {
        let tar = Tar::default().entry(kind, "e", "passwd", 0o644, b"");
        assert_entry(tar, "e", EntryError::Kind);
    }
}

#[test]
fn modes_come_from_a_list() {
    for mode in [
        0o4755, 0o2755, 0o1755, 0o775, 0o666, 0o777, 0o600, 0, 0o100644,
    ] {
        let tar = Tar::default().entry(b'0', "e", "", mode, b"");
        assert_entry(tar, "e", EntryError::Mode);
        let tar = Tar::default().entry(b'5', "e", "", mode, b"");
        assert_entry(tar, "e", EntryError::Mode);
    }
}

#[test]
fn an_entry_appears_once() {
    let d = Tar::default;
    for tar in [
        d().file("e", b"1").file("e", b"2"),
        d().dir("e").dir("e/"),
        d().dir("e").file("e", b""),
        d().file("e", b"").link("e", "x"),
    ] {
        match unpack_tar(tar).result {
            Err(UnpackError::Entry { reason, .. }) => assert_eq!(reason, EntryError::Duplicate),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn other_header_formats_are_refused() {
    for mut header in [tar::Header::new_gnu(), tar::Header::new_old()] {
        header.as_old_mut().name[0] = b'e';
        header.set_mode(0o644);
        header.set_size(0);
        assert_entry(
            Tar::default().raw(|h| *h = header, b""),
            "e",
            EntryError::Format,
        );
    }
}

#[test]
fn directories_and_links_have_no_contents() {
    for kind in *b"52" {
        let tar = Tar::default().entry(kind, "e", "x", 0o755, b"hidden");
        assert_entry(tar, "e", EntryError::Contents);
    }
}

#[test]
fn the_limits_of_the_release_hold() {
    let blob = compress(
        &Tar::default()
            .file("a", &[1; 600])
            .file("b", &[2; 600])
            .end(),
    );
    let with = |unpacked_size, entries| {
        let artifact = Artifact {
            unpacked_size,
            entries,
            ..describe(&blob)
        };
        unpack_as(&blob, &artifact).result
    };
    with(1200, 2).unwrap();
    assert!(matches!(with(1199, 2), Err(UnpackError::TooLarge(1199))));
    assert!(matches!(with(1200, 1), Err(UnpackError::TooManyEntries(1))));
}

/// A gigabyte of zeros in a few kilobytes, wherever an archive can hide it.
#[test]
fn bombs_do_not_go_off() {
    let zeros = |header: Vec<u8>| {
        let mut encoder = zstd::Encoder::new(Vec::new(), 3).unwrap();
        encoder.write_all(&header).unwrap();
        io::copy(&mut io::repeat(0).take(1 << 30), &mut encoder).unwrap();
        encoder.finish().unwrap()
    };
    let sized = |kind: u8| {
        Tar::default()
            .raw(
                |h| {
                    h.set_entry_type(EntryType::new(kind));
                    h.as_old_mut().name[0] = b'e';
                    h.set_size(1 << 30);
                },
                b"",
            )
            .0
    };
    let too_large = |r| matches!(r, Err(UnpackError::TooLarge(65536)));
    let in_file = zeros(sized(b'0'));
    assert!(in_file.len() < 200_000);
    assert!(too_large(unpack_blob(&in_file).result));
    assert!(too_large(unpack_blob(&zeros(sized(b'L'))).result));
    // After the end of the archive.
    assert!(too_large(
        unpack_blob(&zeros(Tar::default().file("e", b"").end())).result
    ));
}

#[test]
fn the_memory_for_the_window_is_limited() {
    let with_window = |log| {
        let mut encoder = zstd::Encoder::new(Vec::new(), 1).unwrap();
        encoder.window_log(log).unwrap();
        encoder.write_all(&sample().end()).unwrap();
        encoder.finish().unwrap()
    };
    unpack_blob(&with_window(WINDOW_LOG)).result.unwrap();
    let result = unpack_blob(&with_window(WINDOW_LOG + 1)).result;
    assert!(matches!(result, Err(UnpackError::Window)), "{result:?}");
}

#[test]
fn nothing_follows_the_archive() {
    let tar = sample().end();
    let blob = compress(&tar);
    let trailing = |r: &Result<(), UnpackError>| matches!(r, Err(UnpackError::TrailingData));

    let after_frame = |more: &[u8]| unpack_blob(&[&blob[..], more].concat()).result;
    assert!(trailing(&after_frame(b"x")));
    assert!(trailing(&after_frame(&blob)));
    assert!(
        trailing(&after_frame(&[0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0])),
        "skippable frame"
    );

    let after_end = [&tar[..], &Tar::default().file("hidden", b"x").end()].concat();
    assert!(trailing(&unpack_blob(&compress(&after_end)).result));
    // More zeros are what tar programs write.
    let mut padded = tar.clone();
    padded.resize(padded.len().next_multiple_of(10240), 0);
    unpack_blob(&compress(&padded)).result.unwrap();
}

#[test]
fn an_archive_must_have_its_end() {
    let tar = sample().end();
    for cut in [512, 1024] {
        let result = unpack_blob(&compress(&tar[..tar.len() - cut])).result;
        assert!(
            matches!(result, Err(UnpackError::NoEnd)),
            "{cut}: {result:?}"
        );
    }
    let mid_file = unpack_blob(&compress(&tar[..tar.len() - 6144])).result;
    match mid_file {
        Err(UnpackError::Archive(_)) => {}
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        unpack_blob(&compress(b"")).result,
        Err(UnpackError::NoEnd)
    ));
}

/// These have the digest that the release gives, so what is wrong with them was signed.
#[test]
fn what_is_not_an_archive_is_refused() {
    let blob = compress(&sample().end());
    for bad in [&b"not zstd"[..], &blob[..blob.len() / 2], &blob[1..]] {
        let result = unpack_blob(bad).result;
        assert!(
            matches!(result, Err(UnpackError::Compression(_))),
            "{result:?}"
        );
    }
    let noise: Vec<u8> = (0..2048u32).map(|i| (i * 31 % 251) as u8).collect();
    let result = unpack_blob(&compress(&noise)).result;
    assert!(matches!(result, Err(UnpackError::Archive(_))), "{result:?}");
}

/// Reports the damage, not whatever strange thing it made of the archive.
#[test]
fn damaged_downloads_are_named_as_such() {
    let blob = compress(&sample().end());
    let artifact = describe(&blob);
    for at in 0..blob.len() {
        let mut damaged = blob.clone();
        damaged[at] ^= 0x10;
        let result = unpack_as(&damaged, &artifact).result;
        assert!(
            matches!(result, Err(UnpackError::Digest { .. })),
            "{at}: {result:?}"
        );
        let result = unpack_as(&blob[..at], &artifact).result;
        assert!(
            matches!(result, Err(UnpackError::Truncated)),
            "{at}: {result:?}"
        );
    }
    let longer = [&blob[..], b"x"].concat();
    let result = unpack_as(&longer, &artifact).result;
    assert!(matches!(result, Err(UnpackError::TooLong)), "{result:?}");
}

#[test]
fn read_errors_are_reported() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(5))
        }
    }
    let blob = compress(&sample().end());
    let temp = tempfile::tempdir().unwrap();
    let into = Dir::open(temp.path()).unwrap();
    let result = unpack(
        (&blob[..20]).chain(Broken),
        &describe(&blob),
        &into,
        &mut Vec::new(),
    );
    match result {
        Err(UnpackError::Read(e)) => assert_eq!(e.raw_os_error(), Some(5)),
        other => panic!("{other:?}"),
    }
}

/// Follows links as the kernel would, but only on paper.
fn assert_contained(root: &Path) {
    fn walk(root: &Path, dir: &Path) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            assert!(
                meta.is_dir() || meta.is_file() || meta.is_symlink(),
                "{path:?}"
            );
            if meta.is_symlink() {
                if let Ok(real) = path.canonicalize() {
                    assert!(real.starts_with(root), "{path:?} leads to {real:?}");
                }
            } else {
                assert!(matches!(meta.mode() & 0o7777, 0o755 | 0o644), "{path:?}");
            }
            if meta.is_dir() {
                walk(root, &path);
            }
        }
    }
    let root = root.canonicalize().unwrap();
    walk(&root, &root);
}

/// Few names, so that they collide often.
fn any_path() -> impl Strategy<Value = String> {
    let part = prop_oneof![4 => "[ab]", 1 => Just("..".to_owned()), 1 => Just("".to_owned())];
    prop::collection::vec(part, 1..5).prop_map(|parts| parts.join("/"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    #[test]
    fn whatever_is_unpacked_stays_inside(
        entries in prop::collection::vec((prop::sample::select(&b"0025552221"[..]), any_path(), any_path()), 1..12),
    ) {
        // An entry that is refused ends the unpacking, so leave those out one by one to get further.
        let mut accepted = Tar::default();
        for (kind, path, target) in entries {
            let link = if kind == b'2' { &target[..] } else { "" };
            let mode = if kind == b'5' { 0o755 } else { 0o644 };
            let next = accepted.clone().entry(kind, &path, link, mode, b"");
            let out = unpack_tar(next.clone());
            assert_contained(&out.path(""));
            if out.result.is_ok() {
                accepted = next;
            }
        }
    }

    #[test]
    fn damaged_archives_do_not_break_the_reader(
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..6),
        fix in any::<bool>(),
    ) {
        let mut tar = sample().end();
        for (at, byte) in edits {
            let at = at.index(tar.len());
            tar[at] = byte;
            if fix && let Some(header) = tar.get_mut(at / 512 * 512..at / 512 * 512 + 512) {
                // Get past the checksum.
                header[148..156].fill(b' ');
                let sum: u32 = header.iter().map(|b| *b as u32).sum();
                header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            }
        }
        let out = unpack_blob(&compress(&tar));
        assert_contained(&out.path(""));
    }

    #[test]
    fn noise_does_not_break_the_reader(blob in prop::collection::vec(any::<u8>(), 0..2000)) {
        prop_assert!(unpack_blob(&blob).result.is_err());
        // With the magic number of zstd it gets further.
        let blob = [&[0x28, 0xb5, 0x2f, 0xfd][..], &blob].concat();
        prop_assert!(unpack_blob(&blob).result.is_err());
    }
}

#[test]
fn a_list_that_cannot_be_written_is_an_error() {
    let blob = compress(&sample().end());
    let temp = tempfile::tempdir().unwrap();
    let into = Dir::open(temp.path()).unwrap();
    let mut full = &mut [0u8; 20][..];
    match unpack(&blob[..], &describe(&blob), &into, &mut full) {
        Err(UnpackError::Write(e)) => assert!(e.to_string().contains("list of files"), "{e}"),
        other => panic!("{other:?}"),
    }
}
