// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of what users changed, which the C daemon reads and writes too.

use std::fs;

use nd_dyncfg::DynCfg;
use tempfile::TempDir;

use crate::support::*;

fn without_times(text: &str) -> String {
    text.split('\n')
        .filter(|l| !l.starts_with("created=") && !l.starts_with("modified="))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Written by the C daemon for a job that a user added.
fn c_job_file(id: &str, payload: &str, user_disabled: bool) -> String {
    format!(
        "version=1\nid={id}\ntemplate=test:tmpl\nhost=11111111222233334444555555555555\n\
         path=/collectors/test\ntype=job\nsource_type=dyncfg\nsource={SOURCE}\n\
         created=1798571762884900\nmodified=1798571762884900\nsync=false\n\
         user_disabled={user_disabled}\nsaves=1\n\
         cmds=get schema update test remove enable disable restart userconfig \n\
         content_type=application/json\ncontent_length={}\n---\n{payload}",
        payload.len()
    )
}

#[tokio::test]
async fn an_added_job_is_saved_as_c_saves_it() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, TEMPLATE));
    plugin.calls();

    let id = "test:tmpl:we%ird/na$me|x";
    assert_eq!(
        daemon
            .admin("add", "test:tmpl", "we%ird/na$me|x", r#"{"a":1}"#)
            .await,
        200
    );
    assert_eq!(plugin.calls(), ["config test:tmpl add we%ird/na$me|x"]);
    let file = saved(&dir, "test%3Atmpl%3Awe%ird%2Fna%24me%7Cx.dyncfg").unwrap();
    assert_eq!(
        without_times(&file),
        without_times(&c_job_file(id, r#"{"a":1}"#, false))
    );
}

#[tokio::test]
async fn a_file_of_c_is_applied_when_the_plugin_registers_the_template() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("test%3Atmpl%3Aj1.dyncfg"),
        c_job_file("test:tmpl:j1", r#"{"j":1}"#, true),
    )
    .unwrap();

    let daemon = start(&dir);
    let orphan = daemon.node("test:tmpl:j1").await;
    assert_eq!(orphan["status"], "orphan");
    // C leaves a loaded orphan open to anybody
    assert_eq!(
        daemon
            .user(ANONYMOUS, "remove", "test:tmpl:j1", "", "")
            .await
            .status,
        403
    );

    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, TEMPLATE));
    let calls = plugin.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        [(
            "config test:tmpl add j1".to_string(),
            r#"{"j":1}"#.to_string()
        )]
    );
    plugin.calls();

    // the user had disabled it, so it is disabled again once the plugin has it
    assert!(daemon.line(
        &plugin,
        "CONFIG test:tmpl:j1 create accepted job /collectors/test dyncfg 'src' \
         'get schema update enable disable restart remove' 0x0 0x0"
    ));
    assert_eq!(plugin.calls(), ["config test:tmpl:j1 disable"]);
}

#[tokio::test]
async fn only_accepted_changes_are_saved() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));

    plugin.answer(|_| Some(400));
    assert_eq!(
        daemon
            .admin("update", "test:single", "", r#"{"a":1}"#)
            .await,
        400
    );
    assert_eq!(saved(&dir, "test%3Asingle.dyncfg"), None);

    plugin.answer(|_| Some(298));
    assert_eq!(daemon.admin("disable", "test:single", "", "").await, 298);
    let node = daemon.node("test:single").await;
    // the status is the plugin's to report
    assert_eq!(
        (&node["status"], &node["user_disabled"], &node["saves"]),
        (&"running".into(), &true.into(), &1.into())
    );
    assert!(
        saved(&dir, "test%3Asingle.dyncfg")
            .unwrap()
            .contains("user_disabled=true")
    );
}

#[tokio::test]
async fn ids_cannot_leave_the_directory() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, TEMPLATE));
    assert_eq!(daemon.admin("add", "test:tmpl", "../../x", "{}").await, 200);
    assert!(saved(&dir, "test%3Atmpl%3A..%2F..%2Fx.dyncfg").is_some());
    assert_eq!(fs::read_dir(dir.path().join("lib")).unwrap().count(), 1);
    for name in ["a b", "a'b", "a\"b", "a\nb"] {
        assert_eq!(
            daemon.admin("add", "test:tmpl", name, "{}").await,
            400,
            "{name:?}"
        );
    }
    assert!(!DynCfg::can_store(&"x".repeat(300)));
}

#[tokio::test]
async fn a_damaged_file_is_left_alone() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("test%3Asingle.dyncfg"), "not a configuration").unwrap();

    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));
    daemon.admin("disable", "test:single", "", "").await;
    assert_eq!(
        saved(&dir, "test%3Asingle.dyncfg").unwrap(),
        "not a configuration"
    );
}

/// What stands where a saved configuration would be.
#[derive(Debug)]
enum Unusable {
    Directory,
    Text(Vec<u8>),
    /// A file of zeros of this length.
    Length(u64),
}

/// A file that tells nothing still claims its name: what the user saved in it is unknown, not absent.
#[tokio::test]
async fn an_unusable_file_keeps_the_job_waiting() {
    use Unusable::{Directory, Length, Text};

    // the payload is too big, so only the id can be taken from this one
    let mut oversized = b"version=1\nid=test:single\nuser_disabled=true\n---\n".to_vec();
    oversized.resize(oversized.len() + 20 * 1024 * 1024 + 1, b'x');
    let replaced = b"id=test:single\nid=test:other\nuser_disabled=true\n";
    let cases = [
        ("empty", "test%3Asingle.dyncfg", Text(Vec::new())),
        (
            "under the id itself",
            "test:single.dyncfg",
            Text(Vec::new()),
        ),
        ("a directory", "test%3Asingle.dyncfg", Directory),
        ("too big a payload", "older.dyncfg", Text(oversized)),
        ("a replaced id", "older.dyncfg", Text(replaced.to_vec())),
        // a file larger than any that is read
        (
            "too big a file",
            "test%3Asingle.dyncfg",
            Length(21 * 1024 * 1024),
        ),
    ];
    for (case, name, content) in cases {
        let dir = TempDir::new().unwrap();
        // a `:` in a name is not the file's on Windows, but a stream of another file
        let path = dir
            .path()
            .join("lib/config")
            .join(&*nd_files::name_on_disk(name));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        match content {
            Directory => fs::create_dir(&path).unwrap(),
            Text(text) => fs::write(&path, text).unwrap(),
            Length(length) => fs::File::create(&path).unwrap().set_len(length).unwrap(),
        }

        let daemon = start(&dir);
        let plugin = Plugin::new();
        plugin.answer(|_| Some(422));
        assert!(daemon.line(&plugin, &format!("{SINGLE} restore-v1 g1 request")));
        let calls = plugin.calls();
        assert!(
            matches!(calls.as_slice(), [c] if c.ends_with(" unknown blocked")),
            "{case}: {calls:?}"
        );
    }
}

#[tokio::test]
async fn an_unusable_template_file_blocks_its_jobs() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("test%3Atmpl.dyncfg"), "").unwrap();

    let daemon = start(&dir);
    let plugin = Plugin::new();
    plugin.answer(|_| Some(422));
    assert!(daemon.line(&plugin, &format!("{TEMPLATE} restore-v1 g1 template")));
    assert!(daemon.line(
        &plugin,
        "CONFIG test:tmpl:j1 create accepted job /collectors/test stock 'src' \
         'schema enable disable' 0x0 0x0 restore-v1 g2 request"
    ));
    let calls = plugin.calls();
    assert!(
        matches!(calls.as_slice(), [c] if c.ends_with(" unknown blocked")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn a_job_over_an_unusable_file_is_not_added() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("test%3Atmpl%3Aj1.dyncfg"), "").unwrap();

    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, TEMPLATE));
    plugin.calls();
    let reply = daemon.user(ADMIN, "add", "test:tmpl", "j1", "{}").await;
    assert_eq!(reply.status, 503);
    assert!(String::from_utf8_lossy(&reply.body).contains("repair the saved configuration"));
    assert!(plugin.calls().is_empty());
}

/// The temporary file is made next to the target of a link, which may be on another file system.
#[cfg(unix)]
#[tokio::test]
async fn a_linked_file_is_replaced_from_its_own_directory() {
    use std::time::SystemTime;

    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    let target = elsewhere.join("single");
    fs::write(&target, "version=1\nid=test:single\nuser_disabled=false\n").unwrap();
    let link = config.join("test%3Asingle.dyncfg");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));
    let untouched = SystemTime::UNIX_EPOCH;
    fs::File::open(&config)
        .unwrap()
        .set_modified(untouched)
        .unwrap();

    assert_eq!(daemon.admin("disable", "test:single", "", "").await, 200);
    assert_eq!(
        fs::metadata(&config).unwrap().modified().unwrap(),
        untouched
    );
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(
        fs::read_to_string(&target)
            .unwrap()
            .contains("user_disabled=true")
    );
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
}
