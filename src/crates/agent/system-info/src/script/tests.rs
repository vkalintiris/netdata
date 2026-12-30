// SPDX-License-Identifier: GPL-3.0-or-later
use std::time::Instant;

use super::*;

async fn shell(script: &str, timeout: Duration) -> Result<Vec<u8>, ScriptError> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    run(command, timeout).await
}

fn applied(output: &str) -> (SystemInfo, usize) {
    let mut info = SystemInfo::default();
    let count = info.apply_startup(output.as_bytes()).applied.len();
    (info, count)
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

    let started = Instant::now();
    assert!(matches!(
        shell("sleep 10", Duration::from_millis(50)).await,
        Err(ScriptError::Deadline)
    ));
    // what the script leaves behind is killed with it
    assert_eq!(shell("sleep 10 & exit 0", limit).await.unwrap(), b"");
    assert!(started.elapsed() < Duration::from_secs(3));
}

// the results are those of system_info_parse_startup() on the same outputs
#[test]
fn startup_lines_are_read_as_in_c() {
    let (info, count) = applied(
        "malformed\n=empty-name\nUNKNOWN_SYSTEM_INFO_KEY=value\nNETDATA_SYSTEM_TOTAL_RAM=\n",
    );
    assert_eq!((info, count), (SystemInfo::default(), 0));
    assert_eq!(applied("\n").1, 0);
    assert_eq!(applied("NETDATA_PROTOCOL_VERSION=1.1\n").1, 1);

    let (info, _) = applied(
        "NETDATA_HOST_OS_NAME=\"A  B\"\r\nNETDATA_SYSTEM_KERNEL_NAME=a=b\rjunk\n\
         NETDATA_SYSTEM_KERNEL_VERSION=\r\n",
    );
    assert_eq!(info.get(SystemField::HostOsName), Some("'A B'"));
    assert_eq!(info.get(SystemField::KernelName), Some("a=b"));
    assert_eq!(info.get(SystemField::KernelVersion), None);

    let (info, _) = applied(
        "NETDATA_SYSTEM_TOTAL_RAM=unknown\nNETDATA_SYSTEM_TOTAL_RAM=5\nNETDATA_SYSTEM_ARCHITECTURE=x",
    );
    assert_eq!(info.get(SystemField::HostRamTotal), Some("5"));
    assert_eq!(info.get(SystemField::Architecture), Some("x"));
}

#[test]
fn a_route_without_an_interface_is_no_network() {
    let (info, count) = applied(
        "NETDATA_SYSTEM_DEFAULT_INTERFACE_NAME=unknown\nNETDATA_SYSTEM_DEFAULT_INTERFACE_IP=unknown\n\
         NETDATA_SYSTEM_DEFAULT_INTERFACE_DETECTION=route\n",
    );
    // the plugins still get what the script said
    assert_eq!((info, count), (SystemInfo::default(), 3));

    let (info, _) = applied(
        "NETDATA_SYSTEM_DEFAULT_INTERFACE_NAME=unknown\nNETDATA_SYSTEM_DEFAULT_INTERFACE_IP=1.2.3.4\n",
    );
    assert_eq!(info.get(SystemField::NetworkDefaultIface), Some("unknown"));
}

#[tokio::test]
async fn detection_runs_the_script_in_its_mode() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("system-info.sh");
    // Another process makes the file that is run: a process that another test starts meanwhile would inherit it open for
    // writing, and then it cannot be run ("text file busy").
    let text = dir.path().join("text");
    std::fs::write(
        &text,
        "#!/bin/sh\n[ \"$1\" = --bounded ] && echo NETDATA_SYSTEM_ARCHITECTURE=x86_64\n",
    )
    .unwrap();
    let made = std::process::Command::new("install")
        .args(["-m", "755"])
        .args([&text, &script])
        .status();
    assert!(made.unwrap().success());

    let mut info = SystemInfo::default();
    info.detect(&script).await.unwrap();
    assert_eq!(info.get(SystemField::Architecture), Some("x86_64"));
    // it prints nothing and fails in the other mode
    assert!(matches!(
        RuntimeDetection::detect(&script).await,
        Err(ScriptError::Failed(_))
    ));
}
