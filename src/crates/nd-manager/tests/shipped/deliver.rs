// SPDX-License-Identifier: GPL-3.0-or-later

//! What each program delivers when it runs. The system under test is set up by prepare-shipped.sh.

use crate::Items;
use nd_manager::client::{Channel, Process};
use nd_manager::proto::{Request, Status};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::net::TcpStream;
use std::os::fd::AsFd;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel as queue};
use std::time::{Duration, Instant};

/// The pipeline of prepare-shipped.sh takes it from the environment of the service.
pub const SERVICE_PORT: u16 = 515;

const INVOCATION_ID: &str = "11111111-2222-3333-4444-555555555555";

pub fn items(channel: &Channel, program: &str) -> Items {
    let plugin = |seconds, args: &[&str]| charts(channel, program, args, seconds);
    match program {
        // Only what comes from the workload of prepare-shipped.sh. Of that not the use of processors, which every user can
        // read and which is sometimes zero, nor the pipe it has while it starts a program.
        "apps.plugin" => plugin(6, &["1"])
            .into_iter()
            .filter(|item| item.contains("user.workload_") && !item.contains("_cpu_"))
            .filter(|item| !item.ends_with("_fds_open pipes"))
            .collect(),
        "slabinfo.plugin" | "debugfs.plugin" | "nfacct.plugin" => plugin(12, &["1"]),
        // Its own metrics come without a device too.
        "ipmi.plugin" => plugin(45, &["1"])
            .into_iter()
            .filter(|item| !item.contains("jobmgr"))
            .collect(),
        "perf.plugin" => plugin(6, &["1", "all"]),
        // Which dimensions, applications and services count something in the time given changes, and whether the page cache
        // has misses.
        "ebpf.plugin" | "ebpf-go.plugin" => plugin(25, &["1"])
            .into_iter()
            .filter(|item| !item.starts_with("mem.cachestat_misses"))
            .map(|item| match item.split_once(' ') {
                Some((chart, _)) if chart.starts_with("app.") => "app.*".into(),
                Some((chart, _)) if chart.starts_with("systemd_") => "systemd_*".into(),
                Some((chart, _)) if !item.starts_with("/dev/shm") => chart.to_string(),
                _ => item,
            })
            .collect(),
        // The jobs that prepare-shipped.sh configured.
        "go.d.plugin" => plugin(45, &["1"])
            .into_iter()
            .filter(|item| item.starts_with("go.d:collector:"))
            .collect(),
        // There is no Windows host, and without one it does not ping either.
        "wmi.plugin" => plugin(20, &["1"])
            .into_iter()
            .filter(|item| item.starts_with("wmi:collector:"))
            .collect(),
        "network-viewer.plugin" => {
            function(channel, program, "network-connections sockets:detailed")
        }
        "systemd-journal.plugin" => function(channel, program, "systemd-journal last:20"),
        "local-listeners" => output(
            channel,
            program,
            &[
                "no-udp6",
                "no-local",
                "no-inbound",
                "no-outbound",
                "no-namespaces",
            ],
        ),
        "cgroup-network" => {
            let cgroups = std::fs::read_to_string("/srv/nd/cgroups").unwrap();
            let interfaces = |cgroup| output(channel, program, &["--cgroup", cgroup]);
            cgroups.lines().flat_map(interfaces).collect()
        }
        "ndsudo" => ndsudo(channel),
        // Through the plugin, which validates the pipeline and then runs it.
        "netdata-otelcol" | "otelcol.plugin" => {
            let items = charts(channel, "otelcol.plugin", &["1"], 30);
            items
                .into_iter()
                .filter(|item| item.starts_with("a pipeline"))
                .collect()
        }
        _ => panic!("no check for {program}"),
    }
}

/// What the eBPF plugins share with others, who check that it belongs to the Netdata account. The Go plugin names itself
/// in it, which tells its own from what a killed predecessor left.
fn shared_memory(items: &mut Items) {
    use std::os::unix::fs::{FileExt, MetadataExt};
    for file in std::fs::read_dir("/dev/shm").unwrap().flatten() {
        let name = file.file_name().into_string().unwrap();
        if !name.contains("_shm_") {
            continue;
        }
        let uid = file.metadata().unwrap().uid();
        if name.contains("ebpfgo") {
            let mut pid = [0; 4];
            let header = std::fs::File::open(file.path());
            if header.and_then(|f| f.read_exact_at(&mut pid, 20)).is_err() {
                continue;
            }
            let comm = format!("/proc/{}/comm", u32::from_ne_bytes(pid));
            if !std::fs::read_to_string(comm).is_ok_and(|c| c.starts_with("ebpf-go")) {
                continue;
            }
        }
        items.insert(format!("/dev/shm/{name} of uid {uid}"));
    }
}

struct Running {
    process: Process,
    stdin: Option<PipeWriter>,
    lines: Receiver<String>,
}

fn start(channel: &Channel, program: &str, args: &[&str]) -> Result<Running, String> {
    start_with(channel, program, args, false)
}

/// With what it says on stderr among the lines.
fn start_merged(channel: &Channel, program: &str, args: &[&str]) -> Result<Running, String> {
    start_with(channel, program, args, true)
}

fn start_with(
    channel: &Channel,
    program: &str,
    args: &[&str],
    merged: bool,
) -> Result<Running, String> {
    let (input, stdin) = std::io::pipe().unwrap();
    let (output, stdout) = std::io::pipe().unwrap();
    let request = Request {
        program: program.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        env: BTreeMap::from([
            ("NETDATA_LOG_METHOD".into(), "stderr".into()),
            // Plugins show it to the Agent that prepare-shipped.sh starts.
            ("NETDATA_INVOCATION_ID".into(), INVOCATION_ID.into()),
        ]),
    };
    let stderr = std::io::stderr();
    let errors = if merged {
        stdout.as_fd()
    } else {
        stderr.as_fd()
    };
    let stdio = [input.as_fd(), stdout.as_fd(), errors];
    let mut process = channel.start(&request, stdio, &[]).unwrap();
    if let Some(Status::Refused { reason }) = process.next_status().unwrap() {
        return Err(reason);
    }
    Ok(Running {
        process,
        stdin: Some(stdin),
        lines: read_lines(output),
    })
}

fn read_lines(output: PipeReader) -> Receiver<String> {
    let (sender, lines) = queue();
    std::thread::spawn(move || {
        for line in BufReader::new(output).split(b'\n').map_while(Result::ok) {
            if sender.send(String::from_utf8_lossy(&line).into()).is_err() {
                return;
            }
        }
    });
    lines
}

/// The dimensions that had a value other than zero, by the id of their chart. Which slabs are empty changes all the time.
fn charts(channel: &Channel, program: &str, args: &[&str], seconds: u64) -> Items {
    let mut items = Items::new();
    let mut running = match start(channel, program, args) {
        Ok(running) => running,
        Err(reason) => {
            eprintln!("{reason}");
            return items;
        }
    };
    let mut stdin = running.stdin.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut chart = String::new();
    let mut jobs = 0;
    while let Ok(line) = next(&running.lines, deadline) {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[..] {
            // Jobs of the Go plugins wait for the Agent to enable them.
            ["CONFIG", id, "create", _, "job" | "single", ..] => {
                jobs += 1;
                let call = format!("config {id} enable");
                let _ = writeln!(stdin, "FUNCTION e{jobs} 60 \"{call}\" 0xffff \"source\"");
            }
            ["CONFIG", id, "status", "running"] => _ = items.insert(format!("{id} runs")),
            ["CONFIG", id, "status", "failed"] if program == "wmi.plugin" => {
                items.insert(format!("{id} tried its host"));
            }
            ["BEGIN", id, ..] => chart = id.trim_matches(['\'', '"']).into(),
            ["SET", dim, "=", value, ..] if value != "0" || program == "slabinfo.plugin" => {
                items.insert(format!("{chart} {}", dim.trim_matches(['\'', '"'])));
            }
            _ => {}
        }
    }
    if program.starts_with("ebpf") {
        shared_memory(&mut items);
    }
    if program == "otelcol.plugin" && TcpStream::connect(("127.0.0.1", SERVICE_PORT)).is_ok() {
        items.insert(format!("a pipeline listens on port {SERVICE_PORT}"));
    }
    running.process.stop().unwrap();
    items
}

fn next(lines: &Receiver<String>, deadline: Instant) -> Result<String, RecvTimeoutError> {
    lines.recv_timeout(deadline.saturating_duration_since(Instant::now()))
}

/// The lines a program prints before it exits.
fn output(channel: &Channel, program: &str, args: &[&str]) -> Items {
    let running = match start(channel, program, args) {
        Ok(running) => running,
        Err(reason) => {
            eprintln!("{reason}");
            return Items::new();
        }
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut items = Items::new();
    while let Ok(line) = next(&running.lines, deadline) {
        items.insert(line);
    }
    items
}

/// The answer to a function call, with one item per element of its JSON lists.
fn function(channel: &Channel, program: &str, call: &str) -> Items {
    let mut running = match start(channel, program, &["1"]) {
        Ok(running) => running,
        Err(reason) => {
            eprintln!("{reason}");
            return Items::new();
        }
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut stdin = running.stdin.take().unwrap();
    // Until the program has announced it, the function is not there.
    while next(&running.lines, deadline).is_ok_and(|line| !line.starts_with("FUNCTION ")) {}
    let call = format!("FUNCTION t1 30 \"{call}\" 0xffff \"source\"");
    writeln!(stdin, "{call}").unwrap();
    let mut text = String::new();
    let (mut not_yet, mut retries) = (false, 5);
    while let Ok(line) = next(&running.lines, deadline) {
        if line.starts_with("FUNCTION_RESULT_BEGIN") {
            text.clear();
            not_yet = line.contains(" 404 ");
        } else if !line.starts_with("FUNCTION_RESULT_END") {
            text += &line;
            text.push('\n');
        } else if not_yet {
            // The program announces a function a moment before it answers calls.
            std::thread::sleep(Duration::from_millis(300));
            writeln!(stdin, "{call}").unwrap();
        } else if retries > 0 && parse(program, &text).is_empty() {
            // The journal plugin may still be looking for files.
            retries -= 1;
            std::thread::sleep(Duration::from_secs(1));
            writeln!(stdin, "{call}").unwrap();
        } else {
            break;
        }
    }
    running.process.stop().unwrap();
    parse(program, &text)
}

fn parse(program: &str, text: &str) -> Items {
    let answer: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    let rows = answer["data"].as_array().into_iter().flatten();
    match program {
        // Direction, protocol, kind of network, process, user and port of what listens.
        "network-viewer.plugin" => rows
            .filter(|row| row[0] == "listen")
            .map(|row| [0, 1, 2, 5, 6, 20].map(|i| row[i].as_str().unwrap_or("-")))
            .map(|parts| parts.join(" "))
            .collect(),
        _ if rows.count() > 0 => Items::from(["log entries".into()]),
        _ => Items::new(),
    }
}

/// The tools of ndsudo that a virtual machine can have, and what shows that each could do its work. There is no optical
/// module, so ethtool can only get as far as the driver.
const TOOLS: [(&[&str], &str); 15] = [
    (&["nvme-list"], "ModelNumber"),
    (
        &["nvme-smart-log", "--device", "/dev/nvme0"],
        "critical_warning",
    ),
    (&["smartctl-json-scan"], "/dev/sda"),
    (
        &[
            "smartctl-json-device-info",
            "--deviceName",
            "/dev/sda",
            "--deviceType",
            "sat",
            "--powerMode",
            "standby",
        ],
        "ata_smart_attributes",
    ),
    (&["lvs-report-json", "--options", "vg_name,lv_name"], "data"),
    (&["dmsetup-status-cache"], "nd-data"),
    (&["fail2ban-client-status"], "Jail list"),
    (
        &["fail2ban-client-status-jail", "--jail", "sshd"],
        "Total banned",
    ),
    (&["chronyc-serverstats"], "NTP packets received"),
    (&["exim-bpc"], "0"),
    (&["nsd-control-stats"], "num.queries"),
    (&["smbstatus-profile"], "connect_count"),
    (&["varnishadm-backend-list"], "healthy"),
    (
        &[
            "varnishstat-stats",
            "--instanceName",
            "/var/lib/varnish/varnishd",
        ],
        "MAIN.uptime",
    ),
    (
        &["ethtool-module-info", "--devname", "eth0"],
        "Operation not supported",
    ),
];

fn ndsudo(channel: &Channel) -> Items {
    let mut items = Items::new();
    for (args, sign) in TOOLS {
        let running = match start_merged(channel, "ndsudo", args) {
            Ok(running) => running,
            Err(reason) => {
                eprintln!("{reason}");
                break;
            }
        };
        // Some wait for ever for what they may not read.
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut found = false;
        while let Ok(line) = next(&running.lines, deadline) {
            found |= line.contains(sign);
            if !line.starts_with([' ', '{', '}']) {
                eprintln!("{}: {line}", args[0]);
            }
        }
        running.process.stop().unwrap();
        if found {
            items.insert(args[0].into());
        }
    }
    items
}
