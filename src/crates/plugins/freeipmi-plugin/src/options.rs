// SPDX-License-Identifier: GPL-3.0-or-later
//! The command line. Its words may come in any order: what one of them means never depends on another before it.

use std::{
    collections::HashSet, ffi::CString, ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf,
};

use crate::ffi::Connection;

/// Seconds between reads: of the sensors, and of the event log. Faster asking would only load the controller.
pub const MIN_SENSORS_EVERY: u32 = 5;
const MIN_EVENTS_EVERY: u32 = 30;

/// `enum ipmi_monitoring_sensor_reading_flags`.
pub mod sensor_flags {
    pub const REREAD_SDR_CACHE: u32 = 0x01;
    pub const IGNORE_NON_INTERPRETABLE: u32 = 0x02;
    pub const BRIDGE_SENSORS: u32 = 0x04;
    pub const INTERPRET_OEM_DATA: u32 = 0x08;
    pub const SHARED_SENSORS: u32 = 0x10;
    pub const DISCRETE_READING: u32 = 0x20;
    pub const IGNORE_SCANNING_DISABLED: u32 = 0x40;
    pub const ASSUME_BMC_OWNER: u32 = 0x80;
}

/// `enum ipmi_monitoring_sel_flags`.
pub mod event_flags {
    pub const REREAD_SDR_CACHE: u32 = 0x01;
    pub const INTERPRET_OEM_DATA: u32 = 0x02;
    pub const ASSUME_SYSTEM_EVENT_RECORD: u32 = 0x04;
}

/// `IPMI_MONITORING_WORKAROUND_FLAGS_PROTOCOL_VERSION_1_5_NO_AUTH_CODE_CHECK`.
const NO_AUTH_CODE_CHECK: u32 = 0x20;
const PROTOCOL_2_0: i32 = 1;

#[derive(Clone, Debug)]
pub struct Options {
    pub debug: bool,
    /// Exit after some hours, to give back what the library leaks.
    pub restart: bool,
    pub events: bool,
    pub sensors_every: u32,
    pub events_every: u32,
    pub connection: Connection,
    pub sensor_flags: u32,
    pub event_flags: u32,
    /// The cache of sensor descriptions is read again at each read, not only at the first.
    pub reread_sdr_cache: bool,
    pub sdr_cache_dir: Option<PathBuf>,
    pub sensor_config: Option<CString>,
    pub sel_config: Option<CString>,
    /// Record ids whose values, and whose states, are not wanted.
    pub ignore: HashSet<i32>,
    pub ignore_status: HashSet<i32>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            debug: false,
            restart: true,
            events: true,
            sensors_every: MIN_SENSORS_EVERY,
            events_every: MIN_EVENTS_EVERY,
            connection: Connection::default(),
            sensor_flags: sensor_flags::DISCRETE_READING | sensor_flags::REREAD_SDR_CACHE,
            event_flags: event_flags::REREAD_SDR_CACHE,
            reread_sdr_cache: false,
            sdr_cache_dir: None,
            sensor_config: None,
            sel_config: None,
            ignore: HashSet::new(),
            ignore_status: HashSet::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Collect,
    Version,
    Help,
}

#[derive(Debug)]
pub struct CommandLine {
    pub action: Action,
    pub options: Options,
    /// What the user should be told about.
    pub complaints: Vec<String>,
    /// Positions of the words that must not be seen in the process list.
    pub secrets: Vec<usize>,
}

/// The drivers inside of the host and the LAN protocols have different names, so each name says which of the two it sets.
fn set_driver(connection: &mut Connection, name: &str) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "kcs" => connection.driver_type = Some(0),
        "ssif" => connection.driver_type = Some(1),
        "open" | "openipmi" => connection.driver_type = Some(2),
        "bmc" | "sunbmc" => connection.driver_type = Some(3),
        "lan" => connection.protocol_version = Some(0),
        "lan_2_0" | "lan20" | "lan_20" | "lan2_0" | "lanplus" => {
            connection.protocol_version = Some(PROTOCOL_2_0)
        }
        _ => return false,
    }
    true
}

/// The names for which the library talks to this host and not over the network.
fn is_localhost(host: &[u8]) -> bool {
    [
        "localhost",
        "127.0.0.1",
        "ipv6-localhost",
        "::1",
        "ip6-localhost",
        "0:0:0:0:0:0:0:1",
    ]
    .iter()
    .any(|name| host.eq_ignore_ascii_case(name.as_bytes()))
}

/// The number at the start of a word, as `5` in `5s`.
fn leading_number(word: &str) -> Option<u32> {
    let end = word
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(word.len());
    word.get(..end)?.parse().ok()
}

/// All numbers of a list such as `1,2,3`; zero is no record.
fn record_ids(list: &str) -> impl Iterator<Item = i32> {
    list.split(|c: char| !c.is_ascii_digit())
        .filter_map(|word| word.parse().ok())
        .filter(|id| *id != 0)
}

fn c_string(word: OsString) -> CString {
    // the words of a command line end at their first NUL
    let mut bytes = word.into_vec();
    if let Some(end) = bytes.iter().position(|b| *b == 0) {
        bytes.truncate(end);
    }
    CString::new(bytes).unwrap_or_default()
}

/// `words` are the arguments without the name of the program.
pub fn parse(words: impl IntoIterator<Item = OsString>) -> CommandLine {
    let mut line = CommandLine {
        action: Action::Collect,
        options: Options::default(),
        complaints: Vec::new(),
        secrets: Vec::new(),
    };
    let mut every = None;
    let mut no_auth_code_check = false;
    let mut words = words.into_iter().enumerate();

    while let Some((_, word)) = words.next() {
        let text = word.to_string_lossy().into_owned();
        let o = &mut line.options;
        if every.is_none()
            && let Some(n) = leading_number(&text)
            && (1..86400).contains(&n)
        {
            every = Some(n);
            continue;
        }
        let sensors = &mut o.sensor_flags;
        match text.as_str() {
            "version" | "-version" | "--version" | "-v" | "-V" => {
                line.action = Action::Version;
                return line;
            }
            "-h" | "--help" => {
                line.action = Action::Help;
                return line;
            }
            "debug" => o.debug = true,
            "no-restart" => o.restart = false,
            "sel" => o.events = true,
            "no-sel" => o.events = false,
            "reread-sdr-cache" => o.reread_sdr_cache = true,
            "interpret-oem-data" => {
                *sensors |= sensor_flags::INTERPRET_OEM_DATA;
                o.event_flags |= event_flags::INTERPRET_OEM_DATA;
            }
            "assume-system-event-record" => {
                o.event_flags |= event_flags::ASSUME_SYSTEM_EVENT_RECORD;
            }
            "ignore-non-interpretable-sensors" => {
                *sensors |= sensor_flags::IGNORE_NON_INTERPRETABLE;
            }
            "bridge-sensors" => *sensors |= sensor_flags::BRIDGE_SENSORS,
            "shared-sensors" => *sensors |= sensor_flags::SHARED_SENSORS,
            "no-discrete-reading" => *sensors &= !sensor_flags::DISCRETE_READING,
            "ignore-scanning-disabled" => *sensors |= sensor_flags::IGNORE_SCANNING_DISABLED,
            "assume-bmc-owner" => *sensors |= sensor_flags::ASSUME_BMC_OWNER,
            "noauthcodecheck" | "no-auth-code-check" => no_auth_code_check = true,
            option if takes_value(option) => {
                let Some((position, value)) = words.next() else {
                    line.complaints
                        .push(format!("option '{option}' needs a value; ignoring it"));
                    continue;
                };
                match option {
                    "hostname" | "username" | "password" => {
                        line.secrets.push(position);
                        let value = c_string(value);
                        match option {
                            "hostname" => o.connection.hostname = Some(value),
                            "username" => o.connection.username = value,
                            _ => o.connection.password = value,
                        }
                    }
                    "driver-type" => {
                        let name = value.to_string_lossy();
                        if !set_driver(&mut o.connection, &name) {
                            line.complaints
                                .push(format!("unknown driver type '{name}'"));
                        }
                    }
                    "sdr-cache-dir" => o.sdr_cache_dir = Some(value.into()),
                    "sensor-config-file" => o.sensor_config = Some(c_string(value)),
                    "sel-config-file" => o.sel_config = Some(c_string(value)),
                    "ignore" => o.ignore.extend(record_ids(&value.to_string_lossy())),
                    _ => o.ignore_status.extend(record_ids(&value.to_string_lossy())),
                }
            }
            _ => line.complaints.push(format!("ignoring parameter '{text}'")),
        }
    }

    let o = &mut line.options;
    if let Some(n) = every {
        if n < MIN_SENSORS_EVERY {
            line.complaints.push(format!(
                "update frequency {n} seconds is too small for IPMI. Using {MIN_SENSORS_EVERY}."
            ));
        }
        o.sensors_every = n.max(MIN_SENSORS_EVERY);
    }
    o.events_every = o.sensors_every.max(MIN_EVENTS_EVERY);
    // only the IPMI 1.5 protocol over the network has the check that this switches off
    let remote = o
        .connection
        .hostname
        .as_ref()
        .is_some_and(|host| !is_localhost(host.as_bytes()));
    if no_auth_code_check && remote && o.connection.protocol_version != Some(PROTOCOL_2_0) {
        o.connection.workaround_flags |= NO_AUTH_CODE_CHECK;
    }
    line
}

/// The lines of the usage about the arguments of this program.
pub const USAGE: &str = "
  sel
  no-sel                  enable/disable SEL collection
                          default: enabled

  no-restart              do not exit every 4 hours to be started again

  reread-sdr-cache        re-read SDR cache on every iteration
                          default: disabled

  interpret-oem-data      attempt to parse OEM data
                          default: disabled

  assume-system-event-record
                          treat illegal SEL events records as normal
                          default: disabled

  ignore-non-interpretable-sensors
                          do not read sensors that cannot be interpreted
                          default: disabled

  bridge-sensors          bridge sensors not owned by the BMC
                          default: disabled

  shared-sensors          enable shared sensors, if found
                          default: disabled

  no-discrete-reading     do not read sensors that their event/reading type code is invalid
                          default: enabled

  ignore-scanning-disabled
                          ignore the scanning bit and read sensors no matter what
                          default: disabled

  assume-bmc-owner        assume the BMC is the sensor owner no matter what
                          (usually bridging is required too)
                          default: disabled

  hostname HOST
  username USER
  password PASS           connect to remote IPMI host
                          default: local IPMI processor

  no-auth-code-check
  noauthcodecheck         don't check the authentication codes returned

  driver-type IPMIDRIVER
                          Specify the driver type to use instead of doing an auto selection.
                          The currently available outofband drivers are LAN and LAN_2_0,
                          which  perform  IPMI  1.5  and  IPMI  2.0 respectively.
                          The currently available inband drivers are KCS, SSIF, OPENIPMI and SUNBMC.

  sdr-cache-dir PATH      directory for SDR cache files
                          default: the cache directory of Netdata, else /tmp

  sensor-config-file FILE filename to read sensor configuration
                          default: system default

  sel-config-file FILE    filename to read sel configuration
                          default: system default

  ignore N1,N2,N3,...     sensor IDs to ignore
                          default: none

  ignore-status N1,N2,N3,... sensor IDs to ignore status (nominal/warning/critical)
                          default: none

 Linux kernel module for IPMI is CPU hungry.
 On Linux run this to lower kipmiN CPU utilization:
 # echo 10 > /sys/module/ipmi_si/parameters/kipmid_max_busy_us

 or create: /etc/modprobe.d/ipmi.conf with these contents:
 options ipmi_si kipmid_max_busy_us=10

 For more information:
 https://github.com/netdata/netdata/tree/master/src/collectors/freeipmi.plugin
";

/// Whether the word after this one belongs to it.
pub fn takes_value(word: &str) -> bool {
    matches!(
        word,
        "hostname"
            | "username"
            | "password"
            | "driver-type"
            | "sdr-cache-dir"
            | "sensor-config-file"
            | "sel-config-file"
            | "ignore"
            | "ignore-status"
    )
}

#[cfg(test)]
mod tests;
