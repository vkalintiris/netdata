// SPDX-License-Identifier: GPL-3.0-or-later
//! What people call processes: the service that runs in it, or what the program says of itself.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use nd_sys::windows::{Service, file_description, services};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{aside::Aside, system::Title};

/// How long a program may take to say what it is. It can lie on a slow disk, and each is asked only once.
const PATIENCE: Duration = Duration::from_secs(1);
/// Programs are asked again after this time, as they can be replaced, or when there are so many.
const KEPT: Duration = Duration::from_secs(600);
const KEPT_MAX: usize = 1000;

/// The program of a process.
pub struct Program {
    /// Until the program is asked. None also when nobody tells its path.
    path: Option<PathBuf>,
    description: Option<Arc<str>>,
}

impl Program {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            description: None,
        }
    }

    pub fn title(&self) -> Option<Title> {
        let text = self.description.clone()?;
        Some(Title {
            text,
            is_service: false,
        })
    }
}

pub struct Titles {
    /// Services by the ids of their processes, with the name that programs know them by.
    hosted: FxHashMap<u32, (String, Title)>,
    /// What programs said, in the last [`KEPT`].
    described: FxHashMap<PathBuf, Option<Arc<str>>>,
    since: Instant,
    /// Another program lists the services, and it can hang.
    services: Aside<(), io::Result<Vec<Service>>>,
    programs: Aside<PathBuf, Option<Arc<str>>>,
}

impl Default for Titles {
    fn default() -> Self {
        let describe = |path: &PathBuf| describe(path);
        let programs = Aside::new("P[appsnames]", "the names of programs", describe);
        Self {
            hosted: FxHashMap::default(),
            described: FxHashMap::default(),
            since: Instant::now(),
            services: Aside::new("P[appssvcs]", "the services", |()| services()),
            programs: programs.with_patience(PATIENCE),
        }
    }
}

fn describe(path: &Path) -> Option<Arc<str>> {
    let text = file_description(path)
        .inspect_err(|error| tracing::debug!("cannot read '{}': {error}", path.display()))
        .ok()??;
    let text = text.trim();
    (!text.is_empty()).then(|| text.into())
}

/// A process can have many services: it keeps the one that named it first, for its charts follow that name.
fn host(
    services: &[Service],
    before: &FxHashMap<u32, (String, Title)>,
) -> FxHashMap<u32, (String, Title)> {
    let mut hosted = FxHashMap::default();
    for service in services.iter().filter(|service| service.process != 0) {
        let before = before.get(&service.process);
        let named = before.is_some_and(|(name, _)| *name == service.name);
        if named || !hosted.contains_key(&service.process) {
            hosted.insert(service.process, title(service));
        }
    }
    hosted
}

fn title(service: &Service) -> (String, Title) {
    let (name, shown) = (&service.name, service.display_name.trim());
    let text = if shown.is_empty() {
        format!("Service {name}").into()
    } else {
        shown.into()
    };
    let title = Title {
        text,
        is_service: true,
    };
    (name.clone(), title)
}

impl Titles {
    pub fn of_service(&self, process: u32) -> Option<Title> {
        self.hosted.get(&process).map(|(_, title)| title.clone())
    }

    /// Once in each scan, with the programs of all processes. A service can start at any time in a process that is there.
    pub fn update<'a>(&mut self, programs: impl Iterator<Item = &'a mut Program>) {
        let answer = self.services.ask(vec![()]).pop().flatten();
        match answer {
            Some(Ok(services)) => self.hosted = host(&services, &self.hosted),
            Some(Err(error)) => tracing::debug!("cannot list the services: {error}"),
            None => {}
        }
        self.describe(programs);
    }

    fn describe<'a>(&mut self, programs: impl Iterator<Item = &'a mut Program>) {
        let waiting: Vec<_> = programs.filter(|program| program.path.is_some()).collect();
        if waiting.is_empty() {
            return;
        }
        if self.described.len() > KEPT_MAX || self.since.elapsed() > KEPT {
            self.described.clear();
            self.since = Instant::now();
        }
        let paths = waiting.iter().filter_map(|program| program.path.as_ref());
        let unknown: FxHashSet<_> = paths
            .filter(|path| !self.described.contains_key(*path))
            .collect();
        let unknown: Vec<_> = unknown.into_iter().cloned().collect();
        let answers = self.programs.ask(unknown.clone());
        for (path, answer) in unknown.into_iter().zip(answers) {
            // who is late is asked again in the next scan
            if let Some(answer) = answer {
                self.described.insert(path, answer);
            }
        }
        for program in waiting {
            let known = program.path.as_ref();
            if let Some(known) = known.and_then(|path| self.described.get(path)) {
                program.description.clone_from(known);
                program.path = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use nd_sys::windows::ServiceState;

    use super::*;

    fn service(name: &str, display_name: &str, process: u32) -> Service {
        Service {
            name: name.into(),
            display_name: display_name.into(),
            state: ServiceState::Running,
            process,
        }
    }

    #[test]
    fn a_shared_process_keeps_the_name_of_one_service() {
        let text = |hosted: &FxHashMap<u32, (String, Title)>| hosted[&7].1.text.to_string();
        let none = FxHashMap::default();
        let first = host(&[service("b", "B", 7), service("c", "", 9)], &none);
        assert_eq!(text(&first), "B");
        assert_eq!(&*first[&9].1.text, "Service c");
        // another starts that comes first in the list, then the one that gave the name ends
        let both = [
            service("a", "A", 7),
            service("b", "B", 7),
            service("x", "X", 0),
        ];
        let second = host(&both, &first);
        assert_eq!((text(&second), second.len()), ("B".into(), 1));
        assert_eq!(text(&host(&both[..1], &second)), "A");
        assert_eq!(text(&host(&both, &none)), "A");
    }
}
