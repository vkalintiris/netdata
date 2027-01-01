// SPDX-License-Identifier: GPL-3.0-or-later
//! The event log, and the files that take the lines when it does not.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;
use std::{fs, io};

use nd_sys::windows::registry;

use super::calls::Publisher;
use super::output::{LogFile, has_stderr};
use crate::config::Config;
use crate::events::{Event, publisher_id};
use crate::field::{Field, Record};
use crate::format;
use crate::types::{Priority, Source};

/// How large a file beside the event log gets. Then it becomes `<name>.log.old` and a new one begins: Windows has nothing
/// that rotates logs, and a machine without the publisher would fill its disk.
const FILE_SIZE: u64 = 20 << 20;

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
                publisher: Some(publisher),
                ..
            }) if publisher.is_heard() => "etw",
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
    /// `None` when Windows does not know Netdata.
    publisher: Option<Publisher>,
    program: String,
    directory: Option<PathBuf>,
    /// One for each source, opened with the first line that needs it.
    files: [Mutex<Option<LogFile>>; 5],
}

/// Registers the process as the publisher `Netdata`, if the installer has made that known to Windows.
pub(super) fn publisher() -> Result<Publisher, String> {
    let id = publisher_id();
    let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\WINEVT\Publishers\{id}");
    // the default value of the key is the name. Other errors say nothing about the channels
    if registry::text(&key, "").is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Err(
            "its publisher 'Netdata' is not registered. Install Netdata again, or register it as an administrator \
             with 'wevtutil im' and the file wevt_netdata_manifest.xml, and restart Netdata"
                .to_owned(),
        );
    }
    Publisher::new().map_err(|e| e.to_string())
}

fn is_full(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|file| file.len() >= FILE_SIZE)
}

fn line(record: &Record) -> Vec<u8> {
    let mut line = format::logfmt(record);
    line.push(b'\n');
    line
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
        let why_not = match &publisher {
            // Windows connects the channels while it registers the process, so there is nothing to wait for. One that is
            // switched on later gets its events from then on
            Ok(publisher) if !publisher.is_heard() => Some(
                "all channels of its publisher 'Netdata' are off. An administrator switches them on with \
                 'wevtutil sl Netdata/Daemon /e:true', and so the others",
            ),
            Ok(_) => None,
            Err(why) => Some(why.as_str()),
        };
        if let Some(why) = why_not {
            let instead = match &directory {
                Some(directory) => format!("files in '{}'", directory.display()),
                None => "stderr".to_owned(),
            };
            errors.push(format!(
                "The event log of Windows takes no logs of Netdata: {why}. Until then they go to {instead}."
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
        match self.publish(source, record) {
            Ok(()) => true,
            Err(refused) => self.write_to_file(source, refused.as_ref(), &line(record), deadline),
        }
    }

    /// For a finished line of a plugin. It is the message of the event that `record` makes of it: a service has no stderr
    /// that somebody could read. A file takes the line as it came.
    pub(crate) fn write_line(
        &self,
        record: impl FnOnce() -> Record,
        line: &[u8],
        deadline: Instant,
    ) -> bool {
        match self.publish(Source::Collector, &record()) {
            Ok(()) => true,
            Err(refused) => self.write_to_file(Source::Collector, refused.as_ref(), line, deadline),
        }
    }

    /// The error is what Windows said, if there is a publisher to ask.
    fn publish(&self, source: Source, record: &Record) -> Result<(), Option<io::Error>> {
        let publisher = self.publisher.as_ref().ok_or(None)?;
        publisher.write(&Event::new(source, record)).map_err(Some)
    }

    /// A new file starts with the reason, if Windows `refused` a line: nobody else says it.
    fn write_to_file(
        &self,
        source: Source,
        refused: Option<&io::Error>,
        text: &[u8],
        deadline: Instant,
    ) -> bool {
        let (Some(directory), Some(file)) = (&self.directory, self.files.get(source as usize))
        else {
            return false;
        };
        let path = directory.join(format!("{}.log", source.name()));
        let mut file = nd_base::lock(file);
        // an open file can be renamed. If it cannot, it grows: better than a lost line
        if is_full(&path) && fs::rename(&path, path.with_extension("log.old")).is_ok() {
            *file = None;
        }
        if file.is_none() {
            // tried again with the next line
            let Ok(new) = LogFile::open(&path, None, None) else {
                return false;
            };
            if let Some(why) = refused {
                new.write(&self.reason(source, why), deadline);
            }
            *file = Some(new);
        }
        file.as_ref().is_some_and(|file| file.write(text, deadline))
    }

    fn reason(&self, source: Source, refused: &io::Error) -> Vec<u8> {
        let mut record = Record::default();
        record.number(Field::Time, nd_base::now_us());
        record.text(Field::Comm, self.program.as_str());
        record.text(Field::Source, source.name());
        record.number(Field::Level, Priority::Warning.number().into());
        record.text(
            Field::Msg,
            format!("The event log of Windows did not take what follows: {refused}"),
        );
        line(&record)
    }

    /// The variable that leads plugins to the same place.
    pub(crate) fn variable(&self) -> Option<(&'static str, String)> {
        None
    }
}
