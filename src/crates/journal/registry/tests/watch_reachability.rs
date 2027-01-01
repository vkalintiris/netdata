//! Watches and unwatches follow what a directory scan and notify watch can
//! reach: late index updates, symlinks, `..` paths and vanished directories.

use journal_common::Seconds;
use journal_registry::{File, Monitor, Registry};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn registered_paths(registry: &Registry) -> Vec<PathBuf> {
    registry
        .find_files_in_range(Seconds(0), Seconds(u32::MAX))
        .unwrap()
        .into_iter()
        .map(|info| info.file.as_path().to_path_buf())
        .collect()
}

#[test]
fn late_time_range_update_does_not_hide_rescanned_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("system.journal");
    std::fs::write(&path, b"").unwrap();
    let file = File::from_path(&path).unwrap();
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);

    registry.update_time_range(
        &file,
        registry.file_identity(&file).as_ref(),
        Seconds(1),
        Seconds(2),
        Seconds(3),
        false,
    );
    registry
        .watch_directory(dir.path().to_str().unwrap())
        .unwrap();

    assert!(registered_paths(&registry).contains(&path));
}

#[cfg(unix)]
#[test]
fn parent_watch_keeps_files_of_watched_symlinked_child() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let target = dir.path().join("target");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("system.journal"), b"").unwrap();
    let link = root.join("link");
    symlink(&target, &link).unwrap();
    let linked_file = link.join("system.journal");
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);

    registry.watch_directory(link.to_str().unwrap()).unwrap();
    assert!(registered_paths(&registry).contains(&linked_file));
    registry.watch_directory(root.to_str().unwrap()).unwrap();

    assert!(registered_paths(&registry).contains(&linked_file));
}

#[test]
fn dotdot_sibling_watch_receives_new_files() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let lexical_b = a.join("..").join("b");
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);

    registry.watch_directory(a.to_str().unwrap()).unwrap();
    registry
        .watch_directory(lexical_b.to_str().unwrap())
        .unwrap();
    let journal = lexical_b.join("system.journal");
    std::fs::write(&journal, b"").unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !registered_paths(&registry).contains(&journal) {
        if let Ok(event) = events.try_recv() {
            registry.process_event(event).unwrap();
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(registered_paths(&registry).contains(&journal));
}

#[cfg(unix)]
#[test]
fn unwatching_symlinked_child_keeps_files_its_parent_reaches() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let target = dir.path().join("target");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("system.journal"), b"").unwrap();
    let link = root.join("link");
    symlink(&target, &link).unwrap();
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);

    registry.watch_directory(root.to_str().unwrap()).unwrap();
    registry.watch_directory(link.to_str().unwrap()).unwrap();
    registry.unwatch_directory(link.to_str().unwrap()).unwrap();

    // The parent's scan follows the symlink, as the Netdata plugin does.
    assert!(registered_paths(&registry).contains(&link.join("system.journal")));
}

/// A watched child removed on disk must not make later watches and unwatches
/// of other directories fail.
#[test]
fn deleted_child_does_not_block_unrelated_watch() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let c = a.join("c");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&c).unwrap();
    std::fs::create_dir(&other).unwrap();
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(a.to_str().unwrap()).unwrap();
    registry.watch_directory(c.to_str().unwrap()).unwrap();
    std::fs::remove_dir(&c).unwrap();
    let watched = registry.watch_directory(other.to_str().unwrap());
    assert!(watched.is_ok(), "{:?}", watched.err());
    let unwatched = registry.unwatch_directory(other.to_str().unwrap());
    assert!(unwatched.is_ok(), "{:?}", unwatched.err());
    let unwatched = registry.unwatch_directory(c.to_str().unwrap());
    assert!(unwatched.is_ok(), "{:?}", unwatched.err());
}

fn wait_until(
    registry: &Registry,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<notify::Event>,
    done: impl Fn(&[PathBuf]) -> bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if done(&registered_paths(registry)) {
            return true;
        }
        if let Ok(event) = events.try_recv() {
            registry.process_event(event).unwrap();
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    done(&registered_paths(registry))
}

/// A watched child renamed out of the tree is not reached by its parent, so
/// its files are forgotten.
#[test]
fn renamed_away_child_files_are_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("p");
    let c = p.join("c");
    std::fs::create_dir_all(&c).unwrap();
    std::fs::write(c.join("system.journal"), b"").unwrap();
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(p.to_str().unwrap()).unwrap();
    registry.watch_directory(c.to_str().unwrap()).unwrap();
    std::fs::rename(&c, dir.path().join("moved")).unwrap();
    registry.unwatch_directory(c.to_str().unwrap()).unwrap();
    assert!(!registered_paths(&registry).contains(&c.join("system.journal")));
}

/// A `..` watch path stays armed even when a component before the `..`
/// briefly vanishes.
#[test]
fn dotdot_watch_survives_transient_missing_component() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("p");
    let b = p.join("a").join("b");
    let t = dir.path().join("t");
    let q = dir.path().join("q");
    std::fs::create_dir_all(&b).unwrap();
    std::fs::create_dir(&t).unwrap();
    std::fs::create_dir(&q).unwrap();
    let lexical_t = b.join("..").join("..").join("..").join("t");
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(p.to_str().unwrap()).unwrap();
    registry
        .watch_directory(lexical_t.to_str().unwrap())
        .unwrap();
    std::fs::remove_dir(&b).unwrap();
    registry.watch_directory(q.to_str().unwrap()).unwrap();
    std::fs::create_dir(&b).unwrap();
    let journal = lexical_t.join("system.journal");
    std::fs::write(&journal, b"").unwrap();
    assert!(wait_until(&registry, &mut events, |paths| paths.contains(&journal)));
}

/// Unwatching a parent keeps the notify watch of a separately armed `..`
/// child that notify keys under the parent's path.
#[test]
fn parent_unwatch_keeps_dotdot_child_armed() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("p");
    let a = p.join("a");
    let t = dir.path().join("t");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir(&t).unwrap();
    let lexical_t = a.join("..").join("..").join("t");
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(p.to_str().unwrap()).unwrap();
    registry
        .watch_directory(lexical_t.to_str().unwrap())
        .unwrap();
    registry.unwatch_directory(p.to_str().unwrap()).unwrap();
    let journal = lexical_t.join("system.journal");
    std::fs::write(&journal, b"").unwrap();
    assert!(wait_until(&registry, &mut events, |paths| paths.contains(&journal)));
}

/// Symlinked journal directories and files are followed, as the Netdata
/// plugin does; files keep the path they were reached by, a file reached by
/// two routes is registered once, and new files in a linked directory are
/// reported under the same path.
#[cfg(unix)]
#[test]
fn symlinked_directories_and_files_are_followed() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let target = dir.path().join("target");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("system.journal"), b"").unwrap();
    std::fs::write(target.join("other.journal"), b"").unwrap();
    symlink(&target, root.join("link")).unwrap();
    symlink(target.join("other.journal"), root.join("file.journal")).unwrap();
    // A loop back to the root and a dangling link must not stop the scan.
    symlink(&root, root.join("loop")).unwrap();
    symlink(dir.path().join("missing"), root.join("dangling")).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(root.to_str().unwrap()).unwrap();

    let linked = root.join("link").join("system.journal");
    let paths = registered_paths(&registry);
    // `other.journal` is reached as `link/other.journal` and as the file
    // symlink `file.journal`; the route whose file name is the file's own is
    // kept, because the name gives the file's source and status.
    let mut want = vec![linked.clone(), root.join("link").join("other.journal")];
    want.sort();
    let mut paths = paths;
    paths.sort();
    assert_eq!(paths, want);

    // FSEvents reports nothing of what is behind a symlink below the watched directory
    if cfg!(target_os = "macos") {
        return;
    }
    let created = root.join("link").join("user-1000.journal");
    std::fs::write(target.join("user-1000.journal"), b"").unwrap();
    assert!(wait_until(&registry, &mut events, |paths| paths.contains(&created)));
}

/// The scan stops ten directory levels below a watched directory, as the
/// Netdata plugin does.
#[test]
fn scan_stops_below_maximum_depth() {
    let dir = tempfile::tempdir().unwrap();
    let mut deep = dir.path().to_path_buf();
    let mut at_limit = None;
    for level in 1..=11 {
        deep.push(format!("d{level}"));
        std::fs::create_dir(&deep).unwrap();
        std::fs::write(deep.join("system.journal"), b"").unwrap();
        if level == 10 {
            at_limit = Some(deep.join("system.journal"));
        }
    }
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry
        .watch_directory(dir.path().to_str().unwrap())
        .unwrap();
    let paths = registered_paths(&registry);
    assert!(paths.contains(&at_limit.unwrap()), "{paths:?}");
    assert!(!paths.contains(&deep.join("system.journal")), "{paths:?}");
}

/// A separately armed watched directory that vanishes is dropped, and once
/// recreated it can be watched again and receives new files.
#[test]
fn vanished_armed_directory_can_be_watched_again() {
    let dir = tempfile::tempdir().unwrap();
    let c = dir.path().join("c");
    let other = dir.path().join("other");
    std::fs::create_dir(&c).unwrap();
    std::fs::create_dir(&other).unwrap();
    std::fs::write(c.join("system.journal"), b"").unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(c.to_str().unwrap()).unwrap();
    std::fs::remove_dir_all(&c).unwrap();
    registry.watch_directory(other.to_str().unwrap()).unwrap();
    assert!(!registered_paths(&registry).contains(&c.join("system.journal")));

    std::fs::create_dir(&c).unwrap();
    registry.watch_directory(c.to_str().unwrap()).unwrap();
    let journal = c.join("user-1000.journal");
    std::fs::write(&journal, b"").unwrap();
    assert!(wait_until(&registry, &mut events, |paths| paths.contains(&journal)));
}

/// Applies queued events for `window`, so a removal reported meanwhile is
/// handled before the test goes on.
fn drain_for(
    registry: &Registry,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<notify::Event>,
    window: Duration,
) {
    let deadline = Instant::now() + window;
    while Instant::now() < deadline {
        match events.try_recv() {
            Ok(event) => registry.process_event(event).unwrap(),
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// A separately armed directory deleted and recreated before its removal is
/// handled is a new inode with no watch; the registry re-arms it (PR #31
/// review).
#[test]
fn recreated_armed_directory_keeps_receiving_files() {
    let dir = tempfile::tempdir().unwrap();
    let c = dir.path().join("c");
    std::fs::create_dir(&c).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(c.to_str().unwrap()).unwrap();
    std::fs::remove_dir_all(&c).unwrap();
    std::fs::create_dir(&c).unwrap();
    drain_for(&registry, &mut events, Duration::from_millis(500));

    let journal = c.join("system.journal");
    std::fs::write(&journal, b"").unwrap();
    assert!(wait_until(&registry, &mut events, |paths| paths.contains(&journal)));
}

/// Dropping a vanished watched path that shares its inode with another
/// watched path (a symlink and its target) rebuilds the watcher instead of
/// removing the shared kernel watch.
#[cfg(unix)]
#[test]
fn dropping_vanished_symlink_watch_keeps_its_target_armed() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let link = dir.path().join("link");
    let other = dir.path().join("other");
    std::fs::create_dir(&target).unwrap();
    std::fs::create_dir(&other).unwrap();
    symlink(&target, &link).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(target.to_str().unwrap()).unwrap();
    registry.watch_directory(link.to_str().unwrap()).unwrap();
    std::fs::remove_file(&link).unwrap();
    // Any watch call drops vanished directories first.
    registry.watch_directory(other.to_str().unwrap()).unwrap();

    let journal = target.join("system.journal");
    std::fs::write(&journal, b"").unwrap();
    assert!(wait_until(&registry, &mut events, |paths| paths.contains(&journal)));
}

/// A symlink met at the depth limit is not descended, so it must not hide
/// the shallow directory it points to from the scan.
#[cfg(unix)]
#[test]
fn deep_symlink_does_not_hide_shallow_directory() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let mut shallow = Vec::new();
    for index in 0..8 {
        let target = root.join(format!("x{index}"));
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("system.journal"), b"").unwrap();
        shallow.push(target.join("system.journal"));
    }
    // Created after the targets, so directory order differs between them on
    // common filesystems; eight targets make an early deep visit likely.
    let mut deep = root.clone();
    for level in 1..=10 {
        deep.push(format!("d{level}"));
    }
    std::fs::create_dir_all(&deep).unwrap();
    for index in 0..8 {
        symlink(
            root.join(format!("x{index}")),
            deep.join(format!("l{index}")),
        )
        .unwrap();
    }
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(root.to_str().unwrap()).unwrap();
    let paths = registered_paths(&registry);
    for journal in &shallow {
        assert!(
            paths.contains(journal),
            "{journal:?} missing from {paths:?}"
        );
    }
}

/// A journal file reached through a symlink and directly is registered once,
/// as systemd keys files by their resolved path, and a removal or rename
/// reported under either route unregisters it. Several directory names are
/// used because the walk order, which picks the route, follows the
/// filesystem's directory order (PR #31 review, decision 13).
#[cfg(unix)]
#[test]
fn journal_file_reached_by_two_routes_is_registered_once() {
    use std::os::unix::fs::symlink;

    let pairs = [
        ("real", "link"),
        ("a", "b"),
        ("b", "a"),
        ("m", "n"),
        ("n", "m"),
    ];
    for (real_name, link_name) in pairs {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let real = root.join(real_name);
        std::fs::create_dir_all(&real).unwrap();
        let journal = real.join("system.journal");
        std::fs::write(&journal, b"").unwrap();
        symlink(&journal, root.join("alias.journal")).unwrap();
        symlink(&real, root.join(link_name)).unwrap();
        let (monitor, mut events) = Monitor::new().unwrap();
        let registry = Registry::new(monitor);
        registry.watch_directory(root.to_str().unwrap()).unwrap();
        let resolved = |paths: &[PathBuf]| -> Vec<PathBuf> {
            let mut real: Vec<PathBuf> = paths
                .iter()
                .filter_map(|path| std::fs::canonicalize(path).ok())
                .collect();
            real.sort();
            real
        };
        let real_journal = std::fs::canonicalize(&journal).unwrap();
        let paths = registered_paths(&registry);
        assert_eq!(paths.len(), 1, "{real_name}/{link_name}: {paths:?}");
        assert_eq!(resolved(&paths), vec![real_journal.clone()]);
        // Not the file symlink `alias.journal`: the name gives the source.
        assert_eq!(paths[0].file_name(), journal.file_name(), "{paths:?}");

        // A symlink with another name created later is the same file.
        symlink(&journal, root.join("renamed.journal")).unwrap();
        drain_for(&registry, &mut events, Duration::from_millis(300));
        let paths = registered_paths(&registry);
        assert_eq!(paths.len(), 1, "{real_name}/{link_name}: {paths:?}");
        std::fs::remove_file(root.join("renamed.journal")).unwrap();

        let created = real.join("user-1000.journal");
        std::fs::write(&created, b"").unwrap();
        assert!(wait_until(&registry, &mut events, |paths| paths.len() == 2));
        std::fs::remove_file(root.join("alias.journal")).unwrap();
        std::fs::remove_file(&journal).unwrap();
        let archived = real.join(
            "user-1000@0123456789abcdef0123456789abcdef-0000000000000001-0000000000000002.journal",
        );
        std::fs::rename(&created, &archived).unwrap();
        assert!(
            wait_until(&registry, &mut events, |paths| paths.len() == 1
                && paths[0].file_name() == archived.file_name()),
            "{real_name}/{link_name}: {:?}",
            registered_paths(&registry)
        );
        drain_for(&registry, &mut events, Duration::from_millis(300));
        let paths = registered_paths(&registry);
        assert_eq!(paths.len(), 1, "{real_name}/{link_name}: {paths:?}");
        assert_eq!(
            resolved(&paths),
            vec![std::fs::canonicalize(&archived).unwrap()]
        );
    }
}

/// A journal file registered through a file symlink in one watched directory
/// and suppressed in another stays registered when the symlink is deleted:
/// the surviving route takes over.
#[cfg(unix)]
#[test]
fn deleting_registered_symlink_route_keeps_surviving_route() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let target = b.join("system.journal");
    std::fs::write(&target, b"").unwrap();
    symlink(&target, a.join("system.journal")).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(a.to_str().unwrap()).unwrap();
    registry.watch_directory(b.to_str().unwrap()).unwrap();
    assert_eq!(registered_paths(&registry), vec![a.join("system.journal")]);

    std::fs::remove_file(a.join("system.journal")).unwrap();
    assert!(
        wait_until(&registry, &mut events, |paths| paths == [target.clone()]),
        "{:?}",
        registered_paths(&registry)
    );
}

/// A rescan that reaches a registered file by another route keeps the
/// registration and its indexed time range.
#[cfg(unix)]
#[test]
fn rescan_by_another_route_keeps_indexed_time_range() {
    use std::os::unix::fs::symlink;

    for (real_name, link_name) in [
        ("real", "link"),
        ("a", "b"),
        ("b", "a"),
        ("m", "n"),
        ("n", "m"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let real = root.join(real_name);
        std::fs::create_dir_all(&real).unwrap();
        let journal = real.join("system.journal");
        std::fs::write(&journal, b"").unwrap();
        symlink(&real, root.join(link_name)).unwrap();
        let (monitor, _events) = Monitor::new().unwrap();
        let registry = Registry::new(monitor);
        registry.watch_directory(real.to_str().unwrap()).unwrap();
        let file = File::from_path(&journal).unwrap();
        registry.update_time_range(
            &file,
            registry.file_identity(&file).as_ref(),
            Seconds(1),
            Seconds(2),
            Seconds(3),
            false,
        );

        registry.watch_directory(root.to_str().unwrap()).unwrap();
        let infos = registry
            .find_files_in_range(Seconds(0), Seconds(u32::MAX))
            .unwrap();
        assert_eq!(infos.len(), 1, "{real_name}/{link_name}");
        assert!(
            matches!(
                infos[0].time_range,
                journal_registry::TimeRange::Bounded { .. }
            ),
            "{real_name}/{link_name}: {:?} lost its time range",
            infos[0].file.path()
        );
    }
}

fn time_ranges(registry: &Registry) -> Vec<(PathBuf, journal_registry::TimeRange)> {
    registry
        .find_files_in_range(Seconds(0), Seconds(u32::MAX))
        .unwrap()
        .into_iter()
        .map(|info| (info.file.as_path().to_path_buf(), info.time_range))
        .collect()
}

/// Retargeting a directory symlink inside a watched tree re-registers its
/// route with a fresh time range, without waiting for a rescan (PR #31
/// review, decision 14).
#[cfg(unix)]
#[test]
fn retargeted_symlink_route_drops_old_time_range() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    for d in [&root, &a, &b] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(a.join("system.journal"), b"").unwrap();
    std::fs::write(b.join("system.journal"), b"").unwrap();
    let link = root.join("link");
    symlink(&a, &link).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(root.to_str().unwrap()).unwrap();
    let file = File::from_path(&link.join("system.journal")).unwrap();
    registry.update_time_range(
        &file,
        registry.file_identity(&file).as_ref(),
        Seconds(1),
        Seconds(2),
        Seconds(3),
        false,
    );

    std::fs::remove_file(&link).unwrap();
    symlink(&b, &link).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let fresh = |registry: &Registry| {
        matches!(
            time_ranges(registry).as_slice(),
            [(path, journal_registry::TimeRange::Unknown)] if path == file.as_path()
        )
    };
    while !fresh(&registry) && Instant::now() < deadline {
        drain_for(&registry, &mut events, Duration::from_millis(50));
    }
    assert!(fresh(&registry), "{:?}", time_ranges(&registry));
}

/// A rescan registers a file replaced at its registered path again, so the
/// replacement does not keep the old file's time range (PR #31 review,
/// decision 15).
#[cfg(unix)]
#[test]
fn rescan_drops_time_range_of_replaced_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let real = root.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let journal = real.join("system.journal");
    std::fs::write(&journal, b"").unwrap();
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(real.to_str().unwrap()).unwrap();
    let file = File::from_path(&journal).unwrap();
    registry.update_time_range(
        &file,
        registry.file_identity(&file).as_ref(),
        Seconds(1),
        Seconds(2),
        Seconds(3),
        false,
    );

    let replacement = real.join("replacement.tmp");
    std::fs::write(&replacement, b"").unwrap();
    std::fs::rename(&replacement, &journal).unwrap();
    registry.watch_directory(root.to_str().unwrap()).unwrap();
    assert!(
        matches!(
            time_ranges(&registry).as_slice(),
            [(path, journal_registry::TimeRange::Unknown)] if path == &journal
        ),
        "{:?}",
        time_ranges(&registry)
    );
}

/// A watched directory reached through a symlink created after its parent's
/// watch keeps its own watch: notify does not follow symlinks created later,
/// so new files in it are still reported.
#[cfg(unix)]
#[test]
fn symlinked_child_added_later_keeps_its_own_watch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(root.to_str().unwrap()).unwrap();
    let remote = root.join("remote");
    std::os::unix::fs::symlink(&data, &remote).unwrap();
    registry.watch_directory(remote.to_str().unwrap()).unwrap();
    drain_for(&registry, &mut events, Duration::from_millis(200));

    std::fs::write(data.join("system.journal"), b"").unwrap();
    assert!(
        wait_until(&registry, &mut events, |paths| paths.len() == 1),
        "{:?}",
        registered_paths(&registry)
    );
}

/// Replaces `path` atomically by a new empty file.
fn replace_file(path: &std::path::Path) {
    let staging = path.with_extension("staging");
    std::fs::write(&staging, b"").unwrap();
    std::fs::rename(&staging, path).unwrap();
}

/// An index result for a file that was replaced since is ignored, so it
/// cannot give the new file the old file's time range (PR #31 review,
/// decision 17).
#[test]
fn time_range_from_replaced_file_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("system.journal");
    std::fs::write(&journal, b"").unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry
        .watch_directory(dir.path().to_str().unwrap())
        .unwrap();
    let file = File::from_path(&journal).unwrap();
    let indexed = registry.file_identity(&file);

    replace_file(&journal);
    let deadline = Instant::now() + Duration::from_secs(5);
    while registry.file_identity(&file) == indexed && Instant::now() < deadline {
        drain_for(&registry, &mut events, Duration::from_millis(50));
    }
    assert_ne!(registry.file_identity(&file), indexed);
    registry.update_time_range(
        &file,
        indexed.as_ref(),
        Seconds(1),
        Seconds(2),
        Seconds(3),
        false,
    );
    assert!(
        matches!(
            time_ranges(&registry).as_slice(),
            [(_, journal_registry::TimeRange::Unknown)]
        ),
        "{:?}",
        time_ranges(&registry)
    );
    let current = registry.file_identity(&file);
    registry.update_time_range(
        &file,
        current.as_ref(),
        Seconds(1),
        Seconds(2),
        Seconds(3),
        false,
    );
    assert!(matches!(
        time_ranges(&registry).as_slice(),
        [(_, journal_registry::TimeRange::Bounded { .. })]
    ));
}

/// A journal-file symlink retargeted in place (a new symlink renamed over
/// it) is registered again with a fresh time range (PR #31 review,
/// decision 16).
#[cfg(unix)]
#[test]
fn retargeted_journal_file_symlink_drops_old_time_range() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("one.journal"), b"").unwrap();
    std::fs::write(data.join("two.journal"), b"").unwrap();
    let alias = root.join("system.journal");
    symlink(data.join("one.journal"), &alias).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(root.to_str().unwrap()).unwrap();
    let file = File::from_path(&alias).unwrap();
    let source = registry.file_identity(&file);
    registry.update_time_range(
        &file,
        source.as_ref(),
        Seconds(1),
        Seconds(2),
        Seconds(3),
        false,
    );

    let staging = root.join("next.link");
    symlink(data.join("two.journal"), &staging).unwrap();
    std::fs::rename(&staging, &alias).unwrap();
    let fresh = |registry: &Registry| {
        matches!(
            time_ranges(registry).as_slice(),
            [(path, journal_registry::TimeRange::Unknown)] if path == &alias
        )
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fresh(&registry) && Instant::now() < deadline {
        drain_for(&registry, &mut events, Duration::from_millis(50));
    }
    assert!(fresh(&registry), "{:?}", time_ranges(&registry));
}

/// When a retarget takes the only registration of a file away, the route
/// the registry suppressed for that file takes over, and the new target
/// stays registered once (PR #31 review, decision 16).
#[cfg(unix)]
#[test]
fn retarget_restores_suppressed_route_to_old_target() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let alias = dir.path().join("alias");
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    for d in [&alias, &a, &b] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(a.join("system.journal"), b"").unwrap();
    std::fs::write(b.join("system.journal"), b"").unwrap();
    let route = alias.join("system.journal");
    symlink(a.join("system.journal"), &route).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    for d in [&alias, &a, &b] {
        registry.watch_directory(d.to_str().unwrap()).unwrap();
    }
    let mut expected = vec![route.clone(), b.join("system.journal")];
    expected.sort();
    let mut registered = registered_paths(&registry);
    registered.sort();
    assert_eq!(registered, expected);

    let staging = alias.join("next.link");
    symlink(b.join("system.journal"), &staging).unwrap();
    std::fs::rename(&staging, &route).unwrap();
    let mut want = vec![a.join("system.journal"), b.join("system.journal")];
    want.sort();
    assert!(
        wait_until(&registry, &mut events, |paths| {
            let mut paths = paths.to_vec();
            paths.sort();
            paths == want
        }),
        "{:?}",
        registered_paths(&registry)
    );
}

/// A scan reaching a registered file through another watched directory
/// still notices that the file was replaced (PR #31 review, decision 16).
#[cfg(unix)]
#[test]
fn overlapping_scan_drops_time_range_of_replaced_file() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let journal = real.join("system.journal");
    std::fs::write(&journal, b"").unwrap();
    std::os::unix::fs::symlink(&real, root.join("link")).unwrap();
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(real.to_str().unwrap()).unwrap();
    let file = File::from_path(&journal).unwrap();
    let source = registry.file_identity(&file);
    registry.update_time_range(
        &file,
        source.as_ref(),
        Seconds(1),
        Seconds(2),
        Seconds(3),
        false,
    );

    replace_file(&journal);
    registry.watch_directory(root.to_str().unwrap()).unwrap();
    assert!(
        matches!(
            time_ranges(&registry).as_slice(),
            [(_, journal_registry::TimeRange::Unknown)]
        ),
        "{:?}",
        time_ranges(&registry)
    );
}

/// A journal-file symlink retargeted to a path that does not exist is
/// unregistered, so neither its old identity nor the old target's cached
/// index outlives the retarget.
#[cfg(unix)]
#[test]
fn journal_file_symlink_retargeted_to_dangling_path_is_unregistered() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("one.journal"), b"").unwrap();
    let alias = root.join("system.journal");
    symlink(data.join("one.journal"), &alias).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(root.to_str().unwrap()).unwrap();
    assert_eq!(registered_paths(&registry), vec![alias.clone()]);

    let staging = root.join("next.link");
    symlink(data.join("missing.journal"), &staging).unwrap();
    std::fs::rename(&staging, &alias).unwrap();
    assert!(
        wait_until(&registry, &mut events, |paths| paths.is_empty()),
        "{:?}",
        registered_paths(&registry)
    );
    assert_eq!(
        registry.file_identity(&File::from_path(&alias).unwrap()),
        None
    );
}

/// A symlinked route that cannot be resolved for a reason other than a
/// missing target (here a permission error) keeps its registration, as a
/// rescan keeps files it cannot inspect (PR #31 maintainer review).
#[cfg(unix)]
#[test]
fn unresolvable_symlink_route_keeps_registration() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("system.journal"), b"").unwrap();
    let alias = root.join("system.journal");
    symlink(data.join("system.journal"), &alias).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(root.to_str().unwrap()).unwrap();
    assert_eq!(registered_paths(&registry), vec![alias.clone()]);

    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o000)).unwrap();
    let denied = std::fs::canonicalize(&alias).is_err();
    if denied {
        // Any symlink created in a watched tree triggers the retarget check.
        symlink(dir.path(), root.join("trigger.link")).unwrap();
        drain_for(&registry, &mut events, Duration::from_millis(500));
    }
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !denied {
        eprintln!("skipped: permissions are not enforced for this user");
        return;
    }
    assert_eq!(registered_paths(&registry), vec![alias]);
}

/// A replacement reported only under an alias of a registered file (its
/// target directory is watched too) re-registers the file under its route
/// (PR #31 maintainer review).
#[cfg(unix)]
#[test]
fn replacement_seen_through_alias_reregisters_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let target = data.join("system.journal");
    std::fs::write(&target, b"").unwrap();
    let alias = root.join("system.journal");
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    let (monitor, mut events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry.watch_directory(root.to_str().unwrap()).unwrap();
    registry.watch_directory(data.to_str().unwrap()).unwrap();
    assert_eq!(registered_paths(&registry), vec![alias.clone()]);
    let file = File::from_path(&alias).unwrap();
    let indexed = registry.file_identity(&file);
    registry.update_time_range(
        &file,
        indexed.as_ref(),
        Seconds(1),
        Seconds(2),
        Seconds(3),
        false,
    );

    replace_file(&target);
    let deadline = Instant::now() + Duration::from_secs(5);
    while registry.file_identity(&file) == indexed && Instant::now() < deadline {
        drain_for(&registry, &mut events, Duration::from_millis(50));
    }
    assert_ne!(registry.file_identity(&file), indexed);
    assert!(
        matches!(
            time_ranges(&registry).as_slice(),
            [(path, journal_registry::TimeRange::Unknown)] if path == &alias
        ),
        "{:?}",
        time_ranges(&registry)
    );
}

/// An index result for the file now at the path is applied even when the
/// registry has not processed the replacement yet, and its identity becomes
/// the recorded one (PR #31 maintainer review).
#[test]
fn time_range_for_current_file_is_applied_before_replacement_event() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("system.journal");
    std::fs::write(&journal, b"").unwrap();
    let (monitor, _events) = Monitor::new().unwrap();
    let registry = Registry::new(monitor);
    registry
        .watch_directory(dir.path().to_str().unwrap())
        .unwrap();
    let file = File::from_path(&journal).unwrap();

    replace_file(&journal);
    let current = journal_registry::FileIdentity::of(&journal);
    assert_ne!(registry.file_identity(&file), current);
    registry.update_time_range(
        &file,
        current.as_ref(),
        Seconds(1),
        Seconds(2),
        Seconds(3),
        false,
    );
    assert!(matches!(
        time_ranges(&registry).as_slice(),
        [(_, journal_registry::TimeRange::Bounded { .. })]
    ));
    assert_eq!(registry.file_identity(&file), current);
}

/// A watched directory that is reached through a symlink, as `/var` is on macOS.
#[cfg(unix)]
#[test]
fn events_name_files_below_the_asked_path() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    let link = dir.path().join("link");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let (mut monitor, mut events) = Monitor::new().unwrap();
    monitor.watch_directory(link.to_str().unwrap()).unwrap();

    let file = link.join("system.journal");
    let mut saw = |wanted: fn(&notify::EventKind) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            while let Ok(event) = events.try_recv() {
                if wanted(&event.kind) && event.paths.contains(&file) {
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    };

    let mut writer = std::fs::File::create(real.join("system.journal")).unwrap();
    assert!(saw(notify::EventKind::is_create), "no create");
    writer.write_all(b"more").unwrap();
    writer.sync_all().unwrap();
    assert!(saw(notify::EventKind::is_modify), "no growth");
    drop(writer);
    std::fs::remove_file(real.join("system.journal")).unwrap();
    assert!(saw(notify::EventKind::is_remove), "no remove");
    monitor.unwatch_directory(link.to_str().unwrap()).unwrap();
}
