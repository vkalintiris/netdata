// SPDX-License-Identifier: GPL-3.0-or-later
//! Asks the manager of systemd for its units, over D-Bus.
//!
//! `ListUnits` gives most of a unit. The rest is asked property by property: `GetAll` would make
//! systemd write every property of every unit, about 11 KiB and 2 ms of its processor time for
//! each, where the few properties used here cost it a twentieth of that. The questions are
//! sent without waiting for one another.

use crate::unit::{Holders, Kind, Property, Unit, unescape};
use futures::stream::{self, StreamExt, TryStreamExt};
use std::collections::BTreeMap;
use zbus::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const SERVICE: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";

/// Questions that wait for their answers at one time. The system bus allows a connection 128.
const IN_FLIGHT: usize = 32;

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

/// Where to ask a unit of the kind for the property; `None` when it does not have it.
fn interface_of(property: &Property, kind: Option<Kind>) -> Option<&'static str> {
    match property.of {
        Holders::EveryUnit => Some(UNIT),
        Holders::Only(kinds) => kind
            .filter(|kind| kinds.contains(kind))
            .map(Kind::interface),
    }
}

/// The units that systemd has loaded, in its order, each with those of the `properties` that it
/// has.
pub(crate) async fn units(bus: &Connection, properties: &[Property]) -> zbus::Result<Vec<Unit>> {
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
            properties: BTreeMap::new(),
        };
        let kind = unit.kind();
        asked.extend(properties.iter().filter_map(|property| {
            Some(Question {
                unit: i,
                path: path.clone(),
                interface: interface_of(property, kind)?,
                property: property.name,
            })
        }));
        units.push(unit);
    }

    let asked = asked.into_iter().map(|question| ask(bus, question));
    let mut answers = stream::iter(asked).buffer_unordered(IN_FLIGHT);
    let mut refused = Refused::default();
    while let Some((question, answer)) = answers.try_next().await? {
        match answer {
            Answer::Value(value) => {
                if let Some(unit) = units.get_mut(question.unit) {
                    unit.properties.insert(question.property, value);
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
    property: &'static str,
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
            &(question.interface, property),
        )
        .await;
    let answer = match reply {
        Ok(reply) => {
            let value: OwnedValue = reply.body().deserialize()?;
            match String::try_from(value) {
                Ok(value) => Answer::Value(value),
                Err(err) => Answer::Refused(format!("{property}: {err}")),
            }
        }
        Err(zbus::Error::MethodError(name, detail, _)) => match name.as_str() {
            "org.freedesktop.DBus.Error.UnknownProperty"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownObject" => Answer::Absent,
            _ => Answer::Refused(format!(
                "{property}: {} {}",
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
