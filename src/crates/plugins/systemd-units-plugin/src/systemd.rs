// SPDX-License-Identifier: GPL-3.0-or-later
//! Asks the manager of systemd for its units, over D-Bus.
//!
//! `ListUnits` gives most of a unit. The rest is asked property by property: `GetAll` would make
//! systemd write every property of every unit, about 11 KiB and 2 ms of its processor time for
//! each, where the few properties used here cost it a twentieth of that. The questions are
//! sent without waiting for one another.

use crate::unit::{Kind, Properties, Unit, unescape};
use futures::stream::{self, StreamExt, TryStreamExt};
use zbus::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const SERVICE: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";

/// Questions that wait for their answers at one time. The system bus allows a connection 128.
const IN_FLIGHT: usize = 32;

/// The socket that libsystemd uses. zbus would look under `/var/run`.
const DEFAULT_BUS_ADDRESS: &str = "unix:path=/run/dbus/system_bus_socket";

/// A unit in the reply of `ListUnits`: name, description, load, active and sub state, followed
/// unit, object path, job id, job type and job path.
type Listed = (
    String,
    String,
    String,
    String,
    String,
    String,
    OwnedObjectPath,
    u32,
    String,
    OwnedObjectPath,
);

#[derive(Debug, Clone, Copy)]
enum Property {
    Type,
    Result,
    UnitFileState,
    UnitFilePreset,
    FreezerState,
}

impl Property {
    fn name(self) -> &'static str {
        match self {
            Self::Type => "Type",
            Self::Result => "Result",
            Self::UnitFileState => "UnitFileState",
            Self::UnitFilePreset => "UnitFilePreset",
            Self::FreezerState => "FreezerState",
        }
    }

    fn slot(self, properties: &mut Properties) -> &mut Option<String> {
        match self {
            Self::Type => &mut properties.service_type,
            Self::Result => &mut properties.result,
            Self::UnitFileState => &mut properties.unit_file_state,
            Self::UnitFilePreset => &mut properties.unit_file_preset,
            Self::FreezerState => &mut properties.freezer_state,
        }
    }
}

/// The properties to ask of a unit, each with the interface that has it.
fn questions(kind: Option<Kind>) -> impl Iterator<Item = (&'static str, Property)> {
    use Property::*;
    let (interface, of_kind): (&str, &[Property]) = match kind {
        Some(Kind::Service) => ("org.freedesktop.systemd1.Service", &[Type, Result]),
        Some(Kind::Mount) => ("org.freedesktop.systemd1.Mount", &[Type, Result]),
        Some(Kind::Swap) => ("org.freedesktop.systemd1.Swap", &[Result]),
        Some(Kind::Socket) => ("org.freedesktop.systemd1.Socket", &[Result]),
        Some(Kind::Automount) => ("org.freedesktop.systemd1.Automount", &[Result]),
        Some(Kind::Timer) => ("org.freedesktop.systemd1.Timer", &[Result]),
        Some(Kind::Path) => ("org.freedesktop.systemd1.Path", &[Result]),
        Some(Kind::Scope) => ("org.freedesktop.systemd1.Scope", &[Result]),
        Some(Kind::Target | Kind::Device | Kind::Slice) | None => ("", &[]),
    };
    [UnitFileState, UnitFilePreset, FreezerState]
        .into_iter()
        .map(|property| (UNIT, property))
        .chain(of_kind.iter().map(move |&property| (interface, property)))
}

/// A connection to the system bus, or to the one that `DBUS_SYSTEM_BUS_ADDRESS` names.
pub(crate) async fn connect() -> zbus::Result<Connection> {
    let address = std::env::var("DBUS_SYSTEM_BUS_ADDRESS")
        .unwrap_or_else(|_| DEFAULT_BUS_ADDRESS.to_string());
    zbus::connection::Builder::address(address.as_str())?
        .build()
        .await
}

/// The units that systemd has loaded, in its order.
pub(crate) async fn units(bus: &Connection) -> zbus::Result<Vec<Unit>> {
    let reply = bus
        .call_method(Some(SERVICE), MANAGER_PATH, Some(MANAGER), "ListUnits", &())
        .await?;
    let listed: Vec<Listed> = reply.body().deserialize()?;

    let mut units = Vec::with_capacity(listed.len());
    let mut asked = Vec::new();
    for (i, row) in listed.into_iter().enumerate() {
        let (
            id,
            description,
            load_state,
            active_state,
            sub_state,
            following,
            path,
            job_id,
            job_type,
            job_path,
        ) = row;
        let unit = Unit {
            id: unescape(&id),
            description: unescape(&description),
            load_state,
            active_state,
            sub_state,
            following,
            path: path.to_string(),
            job_id,
            job_type,
            job_path: job_path.to_string(),
            properties: Properties::default(),
        };
        asked.extend(
            questions(unit.kind()).map(|(interface, property)| Question {
                unit: i,
                path: path.clone(),
                interface,
                property,
            }),
        );
        units.push(unit);
    }

    let asked = asked.into_iter().map(|question| ask(bus, question));
    let mut answers = stream::iter(asked).buffer_unordered(IN_FLIGHT);
    let mut refused = Refused::default();
    while let Some((question, answer)) = answers.try_next().await? {
        match answer {
            Answer::Value(value) => {
                if let Some(unit) = units.get_mut(question.unit) {
                    *question.property.slot(&mut unit.properties) = Some(value);
                }
            }
            Answer::Absent => {}
            Answer::Refused(error) => refused.add(error),
        }
    }
    refused.log();
    Ok(units)
}

/// One property of one unit.
struct Question {
    /// The position of the unit in the list.
    unit: usize,
    path: OwnedObjectPath,
    interface: &'static str,
    property: Property,
}

enum Answer {
    Value(String),
    /// This version of systemd does not have the property, or the unit has gone since the list.
    Absent,
    /// The bus or systemd would not say.
    Refused(String),
}

/// Fails only when the connection does: a refused question leaves one value unknown.
async fn ask(bus: &Connection, question: Question) -> zbus::Result<(Question, Answer)> {
    let property = question.property;
    let reply = bus
        .call_method(
            Some(SERVICE),
            &question.path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(question.interface, property.name()),
        )
        .await;
    let answer = match reply {
        Ok(reply) => {
            let value: OwnedValue = reply.body().deserialize()?;
            match String::try_from(value) {
                Ok(value) => Answer::Value(value),
                Err(err) => Answer::Refused(format!("{}: {err}", property.name())),
            }
        }
        Err(zbus::Error::MethodError(name, detail, _)) => match name.as_str() {
            "org.freedesktop.DBus.Error.UnknownProperty"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownObject" => Answer::Absent,
            _ => Answer::Refused(format!(
                "{}: {} {}",
                property.name(),
                name.as_str(),
                detail.unwrap_or_default()
            )),
        },
        Err(err) => return Err(err),
    };
    Ok((question, answer))
}

/// Refusals tend to come by the thousand, so one line tells of all.
#[derive(Default)]
struct Refused {
    count: usize,
    first: String,
}

impl Refused {
    fn add(&mut self, error: String) {
        if self.count == 0 {
            self.first = error;
        }
        self.count += 1;
    }

    fn log(&self) {
        if self.count > 0 {
            tracing::warn!(
                "{} properties of units could not be read, the first: {}",
                self.count,
                self.first
            );
        }
    }
}

#[cfg(test)]
mod tests;
