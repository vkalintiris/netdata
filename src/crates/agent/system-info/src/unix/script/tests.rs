// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::info::SystemField;

async fn shell(script: &str, timeout: Duration) -> Result<Vec<u8>, ScriptError> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    run(command, timeout).await
}

// the process cases of rrdhost_system_info_unittest()
#[tokio::test]
async fn runs_within_the_limits_of_c() {
    let limit = Duration::from_secs(5);
    assert_eq!(shell("printf 'a\\n'", limit).await.unwrap(), b"a\n");
    assert_eq!(
        shell("printf '%065535d' 0", limit).await.unwrap().len(),
        65535
    );
    assert!(matches!(
        shell("printf '%065536d' 0", limit).await,
        Err(ScriptError::TooLong)
    ));
    assert!(matches!(
        shell("echo x; exit 7", limit).await,
        Err(ScriptError::Failed(_))
    ));
    assert!(matches!(
        shell("kill -TERM $$", limit).await,
        Err(ScriptError::Failed(_))
    ));
    assert!(matches!(
        shell("printf 'a\\000b'", limit).await,
        Err(ScriptError::Nul)
    ));

    assert!(matches!(
        shell("sleep 10", Duration::from_millis(50)).await,
        Err(ScriptError::Deadline)
    ));
    // what the script leaves behind is killed with it: it would hold the pipe open past the limit
    assert_eq!(shell("sleep 10 & exit 0", limit).await.unwrap(), b"");
}

#[tokio::test]
async fn detection_runs_the_script_in_its_mode() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("system-info.sh");
    nd_test::write_program(
        &script,
        "#!/bin/sh\n[ \"$1\" = --bounded ] && echo NETDATA_SYSTEM_ARCHITECTURE=x86_64\n",
    );

    let mut info = SystemInfo::default();
    info.detect(&script).await.unwrap();
    assert_eq!(info.get(SystemField::Architecture), Some("x86_64"));
}
