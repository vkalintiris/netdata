// SPDX-License-Identifier: GPL-3.0-or-later

//! Proves the shipped policy with the real programs: each delivers as much as with all of root's privileges, and less
//! without any one of its capabilities. A plain `cargo test` runs none of it; see run-shipped.sh.
//!
//! This binary is the driver, and, as `usr/sbin/netdata` of a release, the Agent that the real nd-manager starts.

use nd_manager::caps::CapSet;
use nd_manager::client::Channel;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

#[path = "shipped/deliver.rs"]
mod deliver;

/// What a program delivered. Each check says what its items are.
pub type Items = BTreeSet<String>;

/// Capabilities whose loss no check here can show, and why.
const NOT_SHOWN: [(&str, &str, &str); 3] = [
    (
        "wmi.plugin",
        "net_raw",
        "needs a Windows host; go.d.plugin shows it for the same ping library",
    ),
    (
        "ebpf-go.plugin",
        "sys_resource",
        "only for kernels before 5.11, which count its maps as locked memory",
    ),
    (
        "cgroup-network",
        "dac_read_search",
        "only for old kernels, such as 4.18 and 5.10, where /proc/PID/fdinfo is closed to others",
    ),
];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Stands for a mail program: its group can read the queue, the Netdata account cannot.
    if args[0].ends_with("postqueue") {
        return print!("{}", fs::read_to_string("/srv/nd/mail-queue").unwrap());
    }
    match args.get(1).map(String::as_str) {
        Some("check") => {
            let channel = unsafe { Channel::from_env() }.unwrap().expect("a channel");
            for item in deliver::items(&channel, &args[2]) {
                println!("ITEM {item}");
            }
            println!("DONE");
        }
        Some("driver") => driver(&args[2], &args[3..]),
        _ => println!("shipped: not run, needs root; use nd-manager/tests/run-shipped.sh"),
    }
}

/// `release` has the programs. This makes the rest of it.
fn driver(release: &str, programs: &[String]) {
    let shipped: Value = serde_json::from_str(include_str!("../policy.json")).unwrap();
    let mut failed = 0;
    for name in programs {
        let program = &shipped["programs"][name];
        assert!(program.is_object(), "{name} is not in the policy");
        let with = |entry: Value| {
            let mut policy = shipped.clone();
            policy["programs"][name] = entry;
            // The checks start helpers directly too.
            policy["programs"]["netdata"]["may_start"]
                .as_array_mut()
                .unwrap()
                .extend(["ndsudo", "local-listeners", "netdata-otelcol"].map(Value::from));
            policy
        };
        if name == "ebpf-go.plugin" {
            kill_a_predecessor(release, name, &with(as_today(name, program)));
        }
        let run = |entry: Value| run(release, name, &with(entry));
        let delivered = run(program.clone());
        let (exact, missing) = (&delivered.0, &delivered.1);
        println!(
            "\n{name}: {} items, for example {}",
            exact.len(),
            few(exact)
        );
        if exact.is_empty() {
            let end: Vec<_> = missing.lines().rev().take(8).collect();
            println!("FAIL {name}: nothing delivered\n{}", end.join("\n"));
            failed += 1;
            continue;
        }

        let (full, _) = run(as_today(name, program));
        let lost: Items = full.difference(exact).cloned().collect();
        println!(
            "{} {name}: root with every capability delivers {} more{}",
            if lost.is_empty() { "ok  " } else { "FAIL" },
            lost.len(),
            if lost.is_empty() {
                String::new()
            } else {
                format!(": {}", few(&lost))
            }
        );
        failed += !lost.is_empty() as i32;

        // The Agent has it off for alert notifications, which no check here sends.
        if program["no_new_privs"] == json!(false) {
            let mut entry = program.clone();
            entry["no_new_privs"] = json!(true);
            let lost: Items = exact.difference(&run(entry).0).cloned().collect();
            let mark = if lost.is_empty() { "FAIL" } else { "ok  " };
            println!(
                "{mark} {name}: with no_new_privs it loses {}: {}",
                lost.len(),
                few(&lost)
            );
            failed += lost.is_empty() as i32;
        }

        for cap in granted(program) {
            let (without, log) = run(remove(program, &cap));
            let lost: Items = exact.difference(&without).cloned().collect();
            let excuse = NOT_SHOWN.iter().find(|(p, c, _)| p == name && *c == cap);
            match (lost.is_empty(), excuse) {
                (false, _) => {
                    println!(
                        "ok   {name}: without {cap} it loses {}: {}",
                        lost.len(),
                        few(&lost)
                    );
                    if let Some(line) = log.lines().find(|l| complains(l)) {
                        println!(
                            "       it says: {}",
                            line.chars().take(200).collect::<String>()
                        );
                    }
                }
                (true, Some((_, _, why))) => println!("NOT SHOWN {name}: {cap}: {why}"),
                (true, None) => {
                    println!("FAIL {name}: {cap} is not needed for anything checked here");
                    failed += 1;
                }
            }
        }
    }
    println!("{failed} failures");
    std::process::exit((failed != 0) as i32);
}

fn complains(line: &str) -> bool {
    let line = line.to_lowercase();
    [
        "not permitted",
        "permission denied",
        "cannot start",
        "capabilit",
    ]
    .iter()
    .any(|word| line.contains(word))
}

fn few(items: &Items) -> String {
    let list: Vec<_> = items.iter().take(3).map(String::as_str).collect();
    list.join(" | ")
}

const LEFT_BY_KILLED: &str = "/srv/nd/shm";

fn copy_shared_memory(from: &str, to: &str) {
    let from = format!("{from}/.");
    let copied = Command::new("cp").args(["-a", &from, to]).status();
    assert!(copied.unwrap().success());
}

/// Keeps what the plugin leaves in shared memory when it is killed. A plugin that cannot take this over does not share
/// anything again until the next boot.
fn kill_a_predecessor(release: &str, name: &str, policy: &Value) {
    write_policy(release, policy);
    let mut check = manager(release, name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(20));
    let _ = fs::remove_dir_all(LEFT_BY_KILLED);
    fs::create_dir_all(LEFT_BY_KILLED).unwrap();
    let plugin = fs::read_dir("/proc").unwrap().flatten().find(|process| {
        let exe = fs::read_link(process.path().join("exe"));
        exe.is_ok_and(|path| path.ends_with(name))
    });
    let pid = plugin.expect("the plugin runs").file_name();
    let killed = Command::new("kill").arg("-KILL").arg(pid).status();
    assert!(killed.unwrap().success());
    check.wait().unwrap();
    copy_shared_memory("/dev/shm", LEFT_BY_KILLED);
    let left = fs::read_dir(LEFT_BY_KILLED).unwrap().count();
    assert!(left > 0, "{name} left nothing in shared memory");
    println!("\n{name}: one that was killed left {left} files");
}

fn write_policy(release: &str, policy: &Value) {
    let dir = format!("{release}/usr/lib/netdata/nd-manager");
    fs::create_dir_all(&dir).unwrap();
    fs::write(format!("{dir}/policy.json"), policy.to_string()).unwrap();
}

fn manager(release: &str, name: &str) -> Command {
    // What old versions of systemd give a service. A login has far more, which hides who needs sys_resource.
    let mut command = Command::new("prlimit");
    command.arg("--memlock=65536:65536");
    command.arg(Path::new(release).join("nd-manager"));
    command.args(["--release", release, "check", name]);
    command.env("ND_TEST_SERVICE_PORT", deliver::SERVICE_PORT.to_string());
    command
}

/// Runs the check of one program under the real manager. Returns what was delivered, and everything that was logged.
fn run(release: &str, name: &str, policy: &Value) -> (Items, String) {
    if name != "ebpf-go.plugin" {
        return run_once(release, name, policy, false);
    }
    // It creates the shared memory in the first run, and takes it over in the second.
    let (mut items, mut log) = run_once(release, name, policy, false);
    let (again, more) = run_once(release, name, policy, true);
    items.extend(again.into_iter().map(|i| format!("after a kill: {i}")));
    log.push_str(&more);
    (items, log)
}

fn run_once(release: &str, name: &str, policy: &Value, after_kill: bool) -> (Items, String) {
    write_policy(release, policy);
    for file in fs::read_dir("/dev/shm").unwrap().flatten() {
        fs::remove_file(file.path()).unwrap();
    }
    // With it, the collector for SMBIOS tables runs even if it cannot read them.
    let _ = fs::remove_file("/var/lib/netdata/smbios-memory.json");
    // Files that a setuid plugin wrote belong to root, and the same plugin cannot write to them as another user.
    let state = ["/var/cache/netdata", "/var/lib/netdata", "/var/log/netdata"];
    let owned = Command::new("chown")
        .args(["-R", "netdata:"])
        .args(state)
        .status();
    assert!(owned.unwrap().success());
    if after_kill {
        copy_shared_memory(LEFT_BY_KILLED, "/dev/shm");
    }
    let output = manager(release, name).output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout);
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    if !out.contains("DONE\n") {
        println!("     the check of {name} did not finish: {}", output.status);
    }
    let items = out.lines().filter_map(|l| l.strip_prefix("ITEM "));
    (items.map(String::from).collect(), log)
}

/// As the setuid files of today, which have all the capabilities of the service.
fn as_today(name: &str, program: &Value) -> Value {
    let mut entry = program.clone();
    let all: Vec<String> = CapSet::available().unwrap().into();
    entry["capabilities"] = json!(all);
    entry["optional_capabilities"] = json!([]);
    entry["first_of"] = json!([]);
    entry["no_new_privs"] = json!(true);
    // The pipeline here needs the environment of the service, which only this user can get.
    if entry["user"] == "netdata" && !name.contains("otelcol") {
        entry.as_object_mut().unwrap().remove("service_env");
        entry["user"] = json!("setuid");
    }
    entry
}

/// The capabilities the program gets here.
fn granted(program: &Value) -> Vec<String> {
    let policy = json!({"programs": {"p": with_name(program)}});
    let policy = nd_manager::policy::Policy::from_json(&policy.to_string()).unwrap();
    let available = CapSet::available().unwrap();
    policy.programs["p"].granted(available).unwrap().into()
}

fn with_name(program: &Value) -> Value {
    let mut entry = program.clone();
    entry["path"] = json!("p");
    entry["may_start"] = json!([]);
    entry
}

/// The same entry as it is here, without one capability.
fn remove(program: &Value, cap: &str) -> Value {
    let mut entry = program.clone();
    let rest: Vec<String> = granted(program).into_iter().filter(|c| c != cap).collect();
    entry["capabilities"] = json!(rest);
    entry["optional_capabilities"] = json!([]);
    entry["first_of"] = json!([]);
    entry
}
