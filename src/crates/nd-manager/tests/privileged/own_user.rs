// SPDX-License-Identifier: GPL-3.0-or-later

//! A container can give the manager another user than root, or fewer capabilities than it needs.

use crate::state::logged;
use crate::{
    ACCOUNT, Check, EXTRA_GROUP, GID, HOME, UID, assert_nothing_left_of, caps, field, policy,
    processes_of, programs, read_line, refused, request, run, run_checks, start,
};
use nd_manager::client::Channel;
use nd_manager::launcher::Launcher;
use nd_manager::policy::Policy;
use nd_manager::service::Service;
use nd_manager::setup::{become_user, configure, configure_with, is_root, prepare_process};
use nd_manager::state::prepare;
use std::collections::BTreeMap;
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// Has no name, as on platforms that choose the number themselves.
const NAMELESS: u32 = 1_234_567;
const KILL: libc::c_ulong = 5;
const SETGID: libc::c_ulong = 6;
const SETUID: libc::c_ulong = 7;
const SETPCAP: libc::c_ulong = 8;

/// Runs the manager as such containers do, each time in a new process.
pub fn driver() {
    let file = "/usr/lib/netdata/nd-manager/policy.json";
    std::fs::create_dir_all(Path::new(file).parent().unwrap()).unwrap();
    std::fs::write(file, policy()).unwrap();

    let manager = |lacks: &'static [libc::c_ulong], uid: u32| {
        let mut command = Command::new(format!("{HOME}/privileged"));
        command.args(["driver", "own-user-manager"]);
        command.env("NETDATA_USER_CONFIG_DIR", HOME);
        command.env("HOME", "/home/of-nobody");
        if uid != 0 {
            // This also takes all other groups away.
            command.uid(uid).gid(0);
        }
        // SAFETY: it only calls prctl().
        unsafe {
            command.pre_exec(move || {
                for cap in lacks {
                    libc::prctl(libc::PR_CAPBSET_DROP, *cap, 0, 0, 0);
                }
                Ok(())
            })
        };
        let output = command.output().unwrap();
        print!("{}", String::from_utf8_lossy(&output.stdout));
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.code(), errors)
    };

    let (code, errors) = manager(&[], NAMELESS);
    assert_eq!(code, Some(0), "{errors}");
    assert_warning(&errors, "kill, setgid, setuid, setpcap", NAMELESS);
    println!("ok   a user without a name and in the group of root runs the Agent");

    let (code, errors) = manager(&[KILL, SETPCAP], 0);
    assert_eq!(code, Some(0), "{errors}");
    assert_warning(&errors, "kill, setpcap", UID);
    println!("ok   root with too few capabilities becomes the user of the Agent");

    let mut command = Command::new(format!("{HOME}/privileged"));
    let output = command.args(["driver", "able-user"]).output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    println!("ok   another user than root can have all that the manager needs");

    let (code, errors) = manager(&[SETUID], 0);
    assert_eq!(code, Some(3), "{errors}");
    assert!(
        errors.contains("the Agent does not run as root"),
        "{errors}"
    );
    println!("ok   root that cannot become another user starts nothing");
}

fn assert_warning(errors: &str, lacks: &str, uid: u32) {
    let warnings: Vec<&str> = errors.lines().filter(|l| l.contains("WARNING")).collect();
    let [warning] = warnings[..] else {
        panic!("{errors}")
    };
    for part in [
        format!("these capabilities: {lacks}. "),
        format!("the number {uid}, "),
    ] {
        assert!(warning.contains(&part), "{warning}");
    }
    let (_, refused) = warning.split_once("These cannot start: ").unwrap();
    let refused: Vec<&str> = refused.split(", ").collect();
    for name in ["probe", "rooted", "owner", "ndsudo"] {
        assert!(refused.contains(&name), "{name}: {warning}");
    }
    for name in ["agent", "plain", "modest", "absent"] {
        assert!(!refused.contains(&name), "{name}: {warning}");
    }
}

/// Becomes a user without a name, but keeps the capabilities that the manager needs.
pub fn able_user() {
    let needs = [KILL, SETGID, SETUID, SETPCAP];
    let bits = needs.iter().fold(0u32, |bits, cap| bits | 1 << cap);
    let header = [0x2008_0522u32, 0];
    // The effective, permitted and inheritable ones, and the same for those from 32.
    let sets = [bits, bits, 0, 0, 0, 0];
    // SAFETY: the pointers are valid.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0), 0);
        assert_eq!(libc::setresuid(NAMELESS, NAMELESS, NAMELESS), 0);
        let set = libc::syscall(libc::SYS_capset, header.as_ptr(), sets.as_ptr());
        assert_eq!(set, 0);
    }
    let config = configure(Path::new("/"), ACCOUNT).unwrap();
    assert!(config.own_user.is_none());
    assert_eq!(config.netdata.uid, UID);
}

pub fn manager() {
    let policy = Policy::from_json(&policy()).unwrap();
    let service = configure_with(policy, Path::new("/"), ACCOUNT).unwrap();
    assert!(service.own_user.is_none());
    let error = Launcher::new(service).err().expect("an error");
    assert!(error.starts_with("the manager needs these"), "{error}");

    let config = configure(Path::new("/"), ACCOUNT).unwrap();
    if !is_root() {
        assert_eq!(config.env["HOME"], "/home/of-nobody");
        // This one is root's, and only root can give it away.
        let root = BTreeMap::from([("NETDATA_LIB_DIR".to_string(), HOME.to_string())]);
        let log = logged(|| prepare(&root, &config.netdata));
        assert_eq!(log, "");
    }
    prepare_process().unwrap();
    let lacks = config.own_user.expect("too few capabilities");
    if is_root()
        && let Err(e) = become_user(&config.netdata, lacks)
    {
        eprintln!("{e}");
        std::process::exit(3);
    }
    let uid = config.netdata.uid;
    let status = programs::own_status();
    assert_eq!(field(&status, "Uid"), format!("{uid} {uid} {uid} {uid}"));
    for set in ["CapInh", "CapPrm", "CapEff", "CapAmb"] {
        assert_eq!(caps(&status, set), 0, "{set}");
    }
    // SAFETY: it has no preconditions.
    assert_eq!(unsafe { libc::setresuid(0, 0, 0) }, -1);

    // This one, and orphans of earlier modes.
    let before = processes_of(uid);
    let mut launcher = Launcher::new(config).unwrap();
    let stdio = [
        std::io::stdin().as_fd().try_clone_to_owned().unwrap(),
        std::io::stdout().as_fd().try_clone_to_owned().unwrap(),
        std::io::stderr().as_fd().try_clone_to_owned().unwrap(),
    ];
    let agent = launcher
        .start(&request("agent", &["agent", "own-user"]), stdio)
        .unwrap();
    let status = launcher.run(agent, &mut Service::default()).unwrap();
    assert_nothing_left_of(uid, before);
    std::process::exit((status != 0) as i32);
}

pub fn agent(channel: &Channel) {
    let checks: &[Check] = &[
        ("programs run as the user of the manager", same_user),
        ("what needs more is refused", needs_more),
        ("programs of the same user can be stopped", stopping),
    ];
    // This one stays behind, and must not outlive the Agent.
    let (_process, mut out) = start(channel, "plain", &["stubborn"]);
    read_line(&mut out);
    run_checks(channel, checks);
}

fn same_user(channel: &Channel) {
    let own = programs::own_status();
    let groups = if field(&own, "Uid").starts_with(&NAMELESS.to_string()) {
        assert_eq!(field(&own, "Gid"), "0 0 0 0");
        String::new()
    } else {
        assert_eq!(field(&own, "Gid"), format!("{GID} {GID} {GID} {GID}"));
        // As often as /etc/group names the user there.
        let groups = field(&own, "Groups");
        assert!(
            groups.starts_with(&format!("{GID} {EXTRA_GROUP}")),
            "{groups}"
        );
        groups
    };
    for program in ["plain", "modest"] {
        let (status, exit) = run(channel, program, &["status"]);
        assert_eq!(exit, 0);
        assert_eq!(field(&status, "Uid"), field(&own, "Uid"));
        assert_eq!(field(&status, "Gid"), field(&own, "Gid"));
        assert_eq!(field(&status, "Groups"), groups);
        for set in ["CapInh", "CapPrm", "CapEff", "CapAmb"] {
            assert_eq!(caps(&status, set), 0, "{program}: {set}");
        }
        assert_eq!(field(&status, "NoNewPrivs"), "1");
    }
    // No way back through a setuid file.
    let (status, _) = run(channel, "plain", &["run", &format!("{HOME}/setuid")]);
    assert_eq!(field(&status, "Uid"), field(&own, "Uid"));
}

fn needs_more(channel: &Channel) {
    let reason = refused(channel, request("probe", &["status"]));
    assert!(reason.contains("dac_read_search"), "{reason}");
    let reason = refused(channel, request("rooted", &["status"]));
    assert!(reason.contains("sys_rawio"), "{reason}");
    let reason = refused(channel, request("owner", &["status"]));
    assert!(reason.contains("needs root"), "{reason}");
}

fn stopping(channel: &Channel) {
    let (mut process, mut out) = start(channel, "pair", &["stubborn"]);
    let child: i32 = read_line(&mut out).parse().unwrap();
    process.stop().unwrap();
    assert!(process.next_status().unwrap().is_some());
    // The pipe closes only when the child is gone too.
    assert_eq!(read_line(&mut out), "");
    // It exists until somebody has asked for its status.
    let start = Instant::now();
    // SAFETY: signal 0 only asks.
    while unsafe { libc::kill(child, 0) } == 0 {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    }
}
