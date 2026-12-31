// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the programs of a module that work on this kernel. Several are tried, the cheapest first: CO-RE with trampolines, CO-RE with probes,
//! legacy. What one kernel accepts another refuses for reasons that nobody can foresee, so only trying tells.

use std::{
    error::Error,
    fs,
    os::fd::{AsFd as _, AsRawFd as _},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

use aya::{
    Btf, Endianness,
    maps::{Map, MapError},
};
use nd_plugin::Failure;

use crate::{
    Hook, Loaded, Point,
    choose::{Counts, legacy_file},
    config::{Format, Settings},
    core::Way,
    counters::{self, ProcessLevel},
    kernel::Kernel,
    load,
    object::ObjectFile,
};

/// The CO-RE files by subject; see `build.rs`. Empty in a build without them.
pub(crate) static CORE_FILES: &[(&str, &[u8])] =
    &include!(concat!(env!("OUT_DIR"), "/core_files.rs"));

/// The programs of a module, and where they count.
pub struct Subject<'a> {
    /// As in the names of the legacy files.
    pub legacy: &'a str,
    /// Points that the legacy file does not tell itself.
    pub legacy_extras: &'a [Point<'static>],
    /// The CO-RE file.
    pub core: &'a str,
    /// What is attached for each way. [`from_sections`] when the file tells it.
    pub points: &'a (dyn Fn(Way) -> Vec<Point<'static>> + Sync),
    /// The maps with one row for each process, for modules that have them.
    pub processes: Option<ProcessMaps>,
}

/// For files with tracepoints only: their sections name them.
pub fn from_sections(_: Way) -> Vec<Point<'static>> {
    Vec::new()
}

#[derive(Clone, Copy, Debug)]
pub struct ProcessMaps {
    pub rows: &'static str,
    /// Where the programs read whether to fill the other.
    pub control: &'static str,
}

/// How the programs of a module were loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Core(Way),
    Legacy,
}

pub struct Opened {
    loaded: Loaded,
    pub method: Method,
}

/// What all modules need to open their programs.
pub struct Programs {
    kernel: Kernel,
    /// Of the legacy files.
    directory: PathBuf,
    types_file: PathBuf,
    types: Mutex<Types>,
}

/// The types of the kernel take tens of megabytes, so they are kept only while the modules start.
enum Types {
    NotRead,
    Kept(Option<Arc<Btf>>),
}

impl Programs {
    pub fn new(kernel: Kernel, directory: PathBuf, types_file: PathBuf) -> Self {
        Self {
            kernel,
            directory,
            types_file,
            types: Mutex::new(Types::NotRead),
        }
    }

    /// None when the kernel does not describe its types.
    fn types(&self) -> Option<Arc<Btf>> {
        let mut types = self.types.lock().unwrap_or_else(PoisonError::into_inner);
        if let Types::Kept(types) = &*types {
            return types.clone();
        }
        let read = Btf::parse_file(&self.types_file, Endianness::default())
            .inspect_err(|error| {
                tracing::info!(
                    "no types of the kernel in {} ({}): using legacy programs",
                    self.types_file.display(),
                    chain(error)
                );
            })
            .ok()
            .map(Arc::new);
        *types = Types::Kept(read.clone());
        read
    }

    /// All modules have started.
    pub fn forget_types(&self) {
        *self.types.lock().unwrap_or_else(PoisonError::into_inner) = Types::NotRead;
    }

    /// Loads and attaches the programs of a module. The reason why nothing works has one part for each attempt.
    pub fn open(&self, subject: &Subject<'_>, settings: &Settings) -> Result<Opened, Failure> {
        let mut refused = Vec::new();
        for method in self.methods(subject, settings) {
            match self.attempt(subject, settings, method) {
                Ok(loaded) => {
                    for (point, why) in &loaded.skipped {
                        tracing::debug!("{}: without {point}: {}", subject.legacy, chain(why));
                    }
                    if !refused.is_empty() {
                        tracing::info!(
                            "{}: using {} because of {}",
                            subject.legacy,
                            method.name(),
                            refused.join("; ")
                        );
                    }
                    return Ok(Opened { loaded, method });
                }
                Err(why) => refused.push(format!("{}: {}", method.name(), chain(&*why))),
            }
        }
        Err(Failure::Disable(format!(
            "the kernel takes none of the programs: {}",
            refused.join("; ")
        )))
    }

    fn methods(&self, subject: &Subject<'_>, settings: &Settings) -> Vec<Method> {
        let mut methods = Vec::new();
        if settings.format != Format::Legacy
            && core_file(subject.core).is_some()
            && self.kernel.can_use_core()
            && self.types().is_some()
        {
            methods.push(Method::Core(settings.way));
            // some files have the same programs for each way
            let probes = (subject.points)(Way::Probe);
            if !probes.is_empty() && probes != (subject.points)(settings.way) {
                methods.push(Method::Core(Way::Probe));
            }
        }
        methods.push(Method::Legacy);
        methods
    }

    fn attempt(
        &self,
        subject: &Subject<'_>,
        settings: &Settings,
        method: Method,
    ) -> Result<Loaded, Box<dyn Error>> {
        let object = match method {
            Method::Core(_) => {
                let file = core_file(subject.core).ok_or("not in this build")?;
                ObjectFile::new(file.to_vec(), &self.kernel)?
            }
            Method::Legacy => {
                let file = fs::read(self.legacy_path(subject, settings)?)?;
                ObjectFile::new(file, &self.kernel)?
            }
        };
        let points = match method {
            Method::Core(way) => match (subject.points)(way) {
                points if points.is_empty() => object.points()?,
                points => points,
            },
            Method::Legacy => {
                let mut points = object.points()?;
                points.extend(subject.legacy_extras.iter().cloned());
                points.retain(|point| !counts_all_reads(point));
                points
            }
        };
        // A kernel that does not tell its types can have the parent of a process elsewhere than where the legacy programs look for it.
        let level = match method {
            Method::Legacy if !self.types_file.exists() => ProcessLevel::All,
            _ => settings.level,
        };
        let sizes = subject
            .processes
            .map(|maps| (maps.rows, settings.process_entries(level)));
        let types = match method {
            Method::Core(_) => self.types(),
            Method::Legacy => None,
        };
        let mut loaded = load(
            object.bytes(),
            &points,
            sizes.as_slice(),
            types.as_deref(),
            &self.kernel,
        )?;
        if let Some(maps) = subject.processes {
            let control = loaded.ebpf.map_mut(maps.control).ok_or("no control map")?;
            counters::count_processes(control, settings.per_process(), level)?;
        }
        Ok(loaded)
    }

    fn legacy_path(
        &self,
        subject: &Subject<'_>,
        settings: &Settings,
    ) -> Result<PathBuf, Box<dyn Error>> {
        let names: Vec<String> = fs::read_dir(&self.directory)
            .map_err(|error| format!("{}: {error}", self.directory.display()))?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        let find = |counts| {
            let names = names.iter().map(String::as_str);
            legacy_file(names, subject.legacy, counts, &self.kernel)
        };
        // a few subjects have no file that counts errors
        let name = settings
            .errors
            .then(|| find(Counts::CallsAndErrors))
            .flatten()
            .or_else(|| find(Counts::Calls));
        Ok(self.directory.join(name.ok_or("no file for this kernel")?))
    }
}

/// Before Linux 5.10 Btrfs read files through a function that all file systems share: the legacy programs there count the reads of
/// everything as its own.
fn counts_all_reads(point: &Point<'_>) -> bool {
    let shared = Hook::Function("generic_file_read_iter");
    point.one_of.iter().any(|choice| choice.hook == shared)
}

fn core_file(subject: &str) -> Option<&'static [u8]> {
    let mut files = CORE_FILES.iter();
    files
        .find(|(name, _)| *name == subject)
        .map(|(_, file)| *file)
}

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Self::Core(Way::Trampoline) => "CO-RE with trampolines",
            Self::Core(Way::Probe) => "CO-RE with probes",
            Self::Core(Way::Tracepoint) => "CO-RE with tracepoints",
            Self::Legacy => "legacy programs",
        }
    }
}

/// What loaded programs take in the kernel, for the charts about the plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InKernel {
    pub is_core: bool,
    pub maps: u64,
    /// Bytes of the maps.
    pub memory: u64,
    /// The kernel keeps a copy of the counters for each processor.
    pub per_processor: bool,
}

impl Opened {
    pub fn in_kernel(&self) -> InKernel {
        let maps = || self.loaded.ebpf.maps().map(|(_, map)| map);
        InKernel {
            is_core: matches!(self.method, Method::Core(_)),
            maps: maps().count() as u64,
            memory: maps().filter_map(memory).sum(),
            per_processor: maps()
                .any(|map| matches!(map, Map::PerCpuArray(_) | Map::PerCpuHashMap(_))),
        }
    }

    pub fn map(&self, name: &str) -> Result<&Map, Failure> {
        let map = self.loaded.ebpf.map(name);
        map.ok_or_else(|| Failure::disable(format!("the programs have no map {name}")))
    }

    pub fn map_mut(&mut self, name: &str) -> Result<&mut Map, Failure> {
        let map = self.loaded.ebpf.map_mut(name);
        map.ok_or_else(|| Failure::disable(format!("the programs have no map {name}")))
    }

    pub fn maps(&self) -> impl Iterator<Item = (&str, &Map)> {
        self.loaded.ebpf.maps()
    }

    /// The first counters of a map with one number for each key.
    pub fn totals<const N: usize>(&self, map: &str) -> Result<[u64; N], Failure> {
        let numbers = counters::array::<1>(self.map(map)?).map_err(unread)?;
        let mut totals = [0; N];
        for (total, [number]) in totals.iter_mut().zip(numbers) {
            *total = number;
        }
        Ok(totals)
    }
}

/// As the kernel tells it. None for kinds of maps that these programs do not have.
fn memory(map: &Map) -> Option<u64> {
    let (Map::Array(data)
    | Map::HashMap(data)
    | Map::LruHashMap(data)
    | Map::PerCpuArray(data)
    | Map::PerCpuHashMap(data)
    | Map::PerCpuLruHashMap(data)) = map
    else {
        return None;
    };
    let path = format!("/proc/self/fdinfo/{}", data.fd().as_fd().as_raw_fd());
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    lines.find_map(|line| line.strip_prefix("memlock:")?.trim().parse().ok())
}

/// A map that cannot be read now may be readable at the next tick.
pub fn unread(error: MapError) -> Failure {
    Failure::Skip(format!("cannot read what was counted: {}", chain(&error)))
}

/// An error with all its causes, on one line. The verifier writes many lines: the last ones tell the reason.
pub fn chain(error: &dyn Error) -> String {
    const LONGEST: usize = 400;
    let mut text = error.to_string();
    let mut next = error.source();
    while let Some(error) = next {
        text += &format!(": {error}");
        next = error.source();
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let text = lines.join(" | ");
    match text.char_indices().rev().nth(LONGEST) {
        Some((start, _)) => format!("...{}", text.get(start..).unwrap_or_default()),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_of_a_long_error_is_kept() {
        let error = std::io::Error::other(format!("{}\nR1 invalid", "x\n".repeat(1000)));
        let text = chain(&error);
        assert!(text.starts_with("...") && text.ends_with("x | R1 invalid"));
        assert!(text.len() < 410);
    }
}
