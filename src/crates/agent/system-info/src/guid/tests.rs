// SPDX-License-Identifier: GPL-3.0-or-later
use std::fs;

use super::*;

const GUID: &str = "11111111-2222-3333-4444-555555555555";

fn read(content: &str) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(FILE_NAME);
    fs::write(&file, content).unwrap();
    read_file(&file, None).ok().map(|g| g.text)
}

// the answers are those of machine_guid_read_from_file() on files with the same contents
#[test]
fn reads_what_c_reads() {
    for content in [
        GUID,
        "11111111222233334444555555555555zzzz",
        "1111-11112222-3333-4444-555555555555",
    ] {
        assert_eq!(read(content).as_deref(), Some(GUID), "{content}");
    }
    assert_eq!(
        read("AAAAAAAA-2222-3333-4444-555555555555\n").as_deref(),
        Some("aaaaaaaa-2222-3333-4444-555555555555")
    );
    for content in [
        "11111111222233334444555555555555",
        "00000000-0000-0000-0000-000000000000",
        "8a795b0c-2311-11e6-8563-000c295076a6",
        "8A795B0C-2311-11E6-8563-000C295076A6",
        "11111111-2222-3333-4444-55555555555",
        "11111111222-233334444555555555555-aa",
        "11111111-2222-3333-444455555555555555",
        "111111112222333344445555-55555555-x",
    ] {
        assert_eq!(read(content), None, "{content}");
    }
    let dir = tempfile::tempdir().unwrap();
    assert!(read_file(dir.path(), None).is_err());
    assert!(read_file(&dir.path().join("missing"), None).is_err());
}

#[test]
fn a_new_guid_is_saved_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let made = machine_guid(dir.path(), None, None);
    let file = dir.path().join("registry").join(FILE_NAME);
    assert_eq!(fs::read_to_string(&file).unwrap(), made.text);
    // read-only, whatever the umask leaves of it
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o333, 0);
    }
    assert_eq!(machine_guid(dir.path(), None, None), made);
    let left: Vec<_> = fs::read_dir(dir.path().join("registry"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 2, "{left:?}");
}

#[test]
fn the_status_file_keeps_the_identity() {
    let dir = tempfile::tempdir().unwrap();
    let remembered = uuid::parse(GUID).unwrap();
    assert_eq!(machine_guid(dir.path(), Some(remembered), None).text, GUID);

    for useless in [uuid::ZERO, uuid::parse(BLACKLIST[0]).unwrap()] {
        let dir = tempfile::tempdir().unwrap();
        let made = machine_guid(dir.path(), Some(useless), None);
        assert!(made.uuid != useless && !uuid::is_null(&made.uuid));
    }
}

#[test]
fn a_bad_file_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("registry")).unwrap();
    let file = dir.path().join("registry").join(FILE_NAME);
    fs::write(&file, BLACKLIST[0]).unwrap();
    let made = machine_guid(dir.path(), None, None);
    assert_ne!(made.text, BLACKLIST[0]);
    assert_eq!(fs::read_to_string(&file).unwrap(), made.text);
}

#[test]
fn a_directory_that_cannot_be_made_still_gives_an_identity() {
    let dir = tempfile::tempdir().unwrap();
    let not_a_directory = dir.path().join("file");
    fs::write(&not_a_directory, "").unwrap();
    assert!(!uuid::is_null(
        &machine_guid(&not_a_directory, None, None).uuid
    ));
}

#[cfg(unix)]
#[test]
fn the_lock_is_not_made_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("registry");
    fs::create_dir(&registry).unwrap();
    let target = dir.path().join("target");
    std::os::unix::fs::symlink(&target, registry.join(format!("{FILE_NAME}.lock"))).unwrap();
    assert!(!uuid::is_null(&machine_guid(dir.path(), None, None).uuid));
    assert!(!target.exists());
}

#[cfg(unix)]
#[test]
fn the_directory_may_be_a_link_to_one_of_the_same_user() {
    nd_test::alone!(|| {
        // a link below /tmp is not one of root alone, so root gives up its rights; as-root.sh tests the links that
        // root follows
        if nix::unistd::geteuid().is_root() {
            nd_sys::unix::become_user(65534, 65534, &[]).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("disk")).unwrap();
        std::os::unix::fs::symlink("disk", dir.path().join("registry")).unwrap();
        let made = machine_guid(dir.path(), None, None);
        let file = dir.path().join("disk").join(FILE_NAME);
        assert_eq!(fs::read_to_string(file).unwrap(), made.text);
        assert_eq!(machine_guid(dir.path(), None, None), made);
    });
}

#[test]
fn contenders_agree() {
    let dir = tempfile::tempdir().unwrap();
    let made: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| machine_guid(dir.path(), None, None).text))
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(made.windows(2).all(|w| w[0] == w[1]), "{made:?}");
}

#[test]
fn a_holder_of_the_lock_that_hangs_is_not_waited_for() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("registry");
    fs::create_dir(&registry).unwrap();
    let held = File::create(registry.join(format!("{FILE_NAME}.lock"))).unwrap();
    held.lock().unwrap();
    let start = Instant::now();
    assert!(!uuid::is_null(&machine_guid(dir.path(), None, None).uuid));
    assert!(start.elapsed() >= LOCK_PATIENCE);
    assert!(!registry.join(FILE_NAME).exists());
}
