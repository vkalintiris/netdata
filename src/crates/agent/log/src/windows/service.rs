// SPDX-License-Identifier: GPL-3.0-or-later
//! The event log, and the files that take the lines when it does not.

use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use nd_sys::windows::registry;

use super::calls::Publisher;
use super::output::{LogFile, has_stderr};
use crate::config::Config;
use crate::events::{Event, publisher_id};
use crate::field::{Field, Record};
use crate::format;
use crate::types::{Priority, Source};

/// How long Windows may take to connect a new publisher to its channels. It is there at once as a rule.
const CONNECTED: Duration = Duration::from_secs(5);

/// A service of the system that takes logs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Service {
    EventLog,
}

impl Service {
    /// The names that an output may have in netdata.conf: also those of a file from another system, which would else
    /// become names of files.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        matches!(name, "etw" | "wel" | "journal" | "syslog").then_some(Self::EventLog)
    }

    /// The method that plugins are told. Without the event log they write to the daemon, which has the files.
    pub(crate) fn plugin_method(self, connection: Option<&Connection>) -> &'static str {
        match connection {
            Some(Connection {
                publisher: Some(_), ..
            }) => "etw",
            _ => "stderr",
        }
    }
}

/// The event log for a process that has no stderr, as a service: what it says before netdata.conf is read would be lost.
pub(crate) fn early_service() -> Option<Service> {
    (!has_stderr()).then_some(Service::EventLog)
}

/// An open way to the event log, and the files beside it.
pub(crate) struct Connection {
    /// `None` when Windows takes no events from Netdata.
    publisher: Option<Publisher>,
    program: String,
    directory: Option<PathBuf>,
    /// Opened with the first line that needs them.
    files: [OnceLock<Option<LogFile>>; 5],
}

/// Registers the process as the publisher, and waits until a channel takes its events.
fn publisher() -> Result<Publisher, String> {
    let id = publisher_id();
    let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\WINEVT\Publishers\{id}");
    // the default value of the key is the name. Other errors say nothing about the channels
    if registry::text(&key, "").is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Err(
            "its publisher 'Netdata' is not registered. Install Netdata again, or register it as an administrator \
             with 'wevtutil im' and the file wevt_netdata_manifest.xml"
                .to_owned(),
        );
    }
    let publisher = Publisher::new().map_err(|e| e.to_string())?;
    let start = Instant::now();
    while !publisher.is_heard() {
        if start.elapsed() > CONNECTED {
            return Err(
                "all channels of its publisher 'Netdata' are off. An administrator switches them on with \
                 'wevtutil sl Netdata/Daemon /e:true', and so the others"
                    .to_owned(),
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(publisher)
}

impl Connection {
    /// It is there also without the event log, for the files. `None` when there is no directory for them either.
    pub(crate) fn open(
        service: Service,
        config: &Config,
        program: &str,
        errors: &mut Vec<String>,
    ) -> Option<Self> {
        let Service::EventLog = service;
        let directory = config.settings.log_dir.clone();
        let publisher = publisher();
        if let Err(why) = &publisher {
            let instead = match &directory {
                Some(directory) => format!("files in '{}'", directory.display()),
                None => "stderr".to_owned(),
            };
            errors.push(format!(
                "The event log of Windows takes no logs of Netdata: {why}. Until the next start they go to {instead}."
            ));
        }
        let publisher = publisher.ok();
        (publisher.is_some() || directory.is_some()).then(|| Self {
            publisher,
            program: program.to_owned(),
            directory,
            files: Default::default(),
        })
    }

    /// `false` when neither the event log nor a file took the line.
    pub(crate) fn write(
        &self,
        source: Source,
        _priority: Priority,
        record: &Record,
        deadline: Instant,
    ) -> bool {
        let refused = match &self.publisher {
            Some(publisher) => match publisher.write(&Event::new(source, record)) {
                Ok(()) => return true,
                Err(e) => Some(e),
            },
            None => None,
        };
        let Some(file) = self.file(source, refused.as_ref(), deadline) else {
            return false;
        };
        let mut line = format::logfmt(record);
        line.push(b'\n');
        file.write(&line, deadline)
    }

    /// The file of a source. A new one starts with the reason, if Windows `refused` a line: nobody else says it.
    fn file(
        &self,
        source: Source,
        refused: Option<&io::Error>,
        deadline: Instant,
    ) -> Option<&LogFile> {
        let file = self.files.get(source as usize)?;
        let file = file.get_or_init(|| {
            let directory = self.directory.as_ref()?;
            let path = directory.join(format!("{}.log", source.name()));
            let file = LogFile::open(&path, None, None).ok()?;
            if let Some(why) = refused {
                let mut record = Record::default();
                record.number(Field::Time, nd_base::now_us());
                record.text(Field::Comm, self.program.as_str());
                record.text(Field::Source, source.name());
                record.number(Field::Level, Priority::Warning.number().into());
                record.text(
                    Field::Msg,
                    format!("The event log of Windows did not take what follows: {why}"),
                );
                let mut line = format::logfmt(&record);
                line.push(b'\n');
                file.write(&line, deadline);
            }
            Some(file)
        });
        file.as_ref()
    }

    /// The variable that leads plugins to the same place.
    pub(crate) fn variable(&self) -> Option<(&'static str, String)> {
        None
    }
}
