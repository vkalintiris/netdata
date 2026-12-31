// SPDX-License-Identifier: GPL-3.0-or-later
//! Loads every eBPF file that the plugin would use on this kernel, does a known number of things, and compares what the programs counted.
//!
//! Only for virtual machines, as root: `trial --objects DIR [--core DIR] [--ways legacy,return,trampoline,probe,tracepoint] [--only a,b]
//! [--file NAME]`. File systems are expected at `/mnt/gate-<name>`, a RAID device at `/dev/md127`, swap must be on.
//! One line for each subject and way: kernel, subject, way, attached, skipped, and each count as `what=got/expected`.

mod checks;
mod work;

use std::{fs, path::PathBuf, process::ExitCode, time::Duration};

use aya::Btf;
use ebpf_plugin::{
    Loaded, Point, choose, core, core::Way, kernel::Kernel, load, object::ObjectFile,
};

type Error = Box<dyn std::error::Error>;

#[derive(Clone, Copy, PartialEq)]
enum How {
    Legacy(choose::Counts),
    Core(Way),
}

const HOWS: [(&str, How); 5] = [
    ("legacy", How::Legacy(choose::Counts::Calls)),
    ("return", How::Legacy(choose::Counts::CallsAndErrors)),
    ("trampoline", How::Core(Way::Trampoline)),
    ("probe", How::Core(Way::Probe)),
    ("tracepoint", How::Core(Way::Tracepoint)),
];

struct Trial {
    kernel: Kernel,
    btf: Option<Btf>,
    objects: PathBuf,
    core: Option<PathBuf>,
    file: Option<String>,
    show_maps: bool,
    pause: Duration,
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let [first, what, count] = arguments.as_slice()
        && first == "--work"
    {
        work::child(what, count.parse().unwrap());
        return ExitCode::SUCCESS;
    }
    if let [first, subject] = arguments.as_slice()
        && first == "--just-work"
    {
        checks::just_work(subject);
        return ExitCode::SUCCESS;
    }
    let option = |name: &str| {
        arguments
            .iter()
            .position(|a| a == name)
            .and_then(|at| arguments.get(at + 1))
            .cloned()
    };
    let list =
        |name: &str| option(name).map(|v| v.split(',').map(str::to_owned).collect::<Vec<_>>());

    nix::sys::resource::setrlimit(
        nix::sys::resource::Resource::RLIMIT_MEMLOCK,
        u64::MAX,
        u64::MAX,
    )
    .unwrap();
    let kernel = Kernel::running().unwrap();
    let trial = Trial {
        kernel,
        btf: Btf::from_sys_fs()
            .inspect_err(|e| eprintln!("no BTF: {e}"))
            .ok(),
        objects: option("--objects").unwrap().into(),
        core: option("--core").map(Into::into),
        file: option("--file"),
        show_maps: arguments.iter().any(|a| a == "--maps"),
        pause: Duration::from_secs(option("--pause").map_or(0, |s| s.parse().unwrap())),
    };
    println!("# {kernel:?}, BTF: {}", trial.btf.is_some());

    let (ways, only) = (list("--ways"), list("--only"));
    let mut bad = 0;
    for (how_name, how) in HOWS {
        if ways
            .as_ref()
            .is_some_and(|w| !w.iter().any(|w| w == how_name))
            || (matches!(how, How::Core(_)) && trial.core.is_none())
        {
            continue;
        }
        for subject in checks::SUBJECTS {
            if only
                .as_ref()
                .is_some_and(|o| !o.iter().any(|o| o == subject))
                || !checks::is_present(subject)
            {
                continue;
            }
            let version = kernel.version;
            print!("{}.{} {subject} {how_name}: ", version.major, version.minor);
            match trial.run(subject, how) {
                Ok((line, right)) => {
                    println!("{} {line}", if right { "RIGHT" } else { "WRONG" });
                    bad += u32::from(!right);
                }
                Err(e) => {
                    println!("FAILED {}", chain(e.as_ref()));
                    bad += 1;
                }
            }
        }
    }
    println!("# not right: {bad}");
    if bad == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

impl Trial {
    fn run(&self, subject: &str, how: How) -> Result<(String, bool), Error> {
        let (name, bytes) = self.read(subject, how)?;
        let object = ObjectFile::new(bytes, &self.kernel)?;
        let points = points(&object, subject, how)?;
        let mut loaded = load(
            object.bytes(),
            &points,
            &[],
            self.btf.as_ref(),
            &self.kernel,
        )?;
        if self.show_maps {
            for (name, map) in loaded.ebpf.maps() {
                eprintln!("  {name}: {map:?}");
            }
        }
        std::thread::sleep(self.pause);
        let counts = checks::check(subject, how, &mut loaded)?;
        let right = counts.iter().all(checks::Count::is_right);
        let Loaded {
            attached, skipped, ..
        } = &loaded;
        let mut line = format!("{name} attached={}", attached.len());
        for (point, error) in skipped {
            line += &format!(" skipped=[{point}: {}]", chain(error));
        }
        for count in &counts {
            line += &format!(" {count}");
        }
        Ok((line, right))
    }

    fn read(&self, subject: &str, how: How) -> Result<(String, Vec<u8>), Error> {
        let path = match how {
            How::Legacy(_) if self.file.is_some() => {
                self.objects.join(self.file.as_deref().unwrap_or_default())
            }
            How::Legacy(counts) => {
                let names: Vec<String> = fs::read_dir(&self.objects)?
                    .filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .collect();
                let name = choose::legacy_file(
                    names.iter().map(String::as_str),
                    subject,
                    counts,
                    &self.kernel,
                );
                self.objects.join(name.ok_or("no file for this kernel")?)
            }
            How::Core(_) => {
                let file = match subject {
                    _ if checks::SYNC_CALLS.contains(&subject) => "sync",
                    _ if core::FILESYSTEMS.iter().any(|f| f.name == subject) => "filesystem",
                    _ => subject,
                };
                self.core
                    .as_ref()
                    .ok_or("no CO-RE files")?
                    .join(format!("{file}.o"))
            }
        };
        Ok((
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            fs::read(path)?,
        ))
    }
}

fn points<'a>(object: &'a ObjectFile, subject: &str, how: How) -> Result<Vec<Point<'a>>, Error> {
    let How::Core(way) = how else {
        let mut points = object.points()?;
        if subject == "disk" {
            points.extend(core::disk_extras());
        }
        return Ok(points);
    };
    Ok(match subject {
        "mount" => core::mount(way),
        "swap" => core::swap(way),
        "mdflush" => core::mdflush(way),
        "disk" => core::disk(),
        "shm" => core::shm(way),
        "vfs" => core::vfs(way, false),
        "process" => core::process(way),
        _ if core::TRACEPOINTS_ONLY.contains(&subject) => object.points()?,
        _ => match checks::SYNC_CALLS.iter().find(|c| **c == subject) {
            Some(call) => core::sync(call, way),
            None => core::filesystem(
                core::FILESYSTEMS
                    .iter()
                    .find(|f| f.name == subject)
                    .ok_or("unknown subject")?,
            ),
        },
    })
}

fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut next = error.source();
    while let Some(error) = next {
        text += &format!(": {error}");
        next = error.source();
    }
    text.replace('\n', " | ")
}
