// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v3/settings`: one JSON object that all dashboards of the agent share, with a version against lost updates.
//! Who writes it must know the version it replaces, and the agent increments it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{PoisonError, RwLock};

use nd_http::Method;
use nd_sys::{Access, NewFile};
use serde_json::Value;

use crate::error::status_message;
use crate::{ApiError, Call, Caller, Operation, Reply, files};

const MAX_SIZE: usize = 20 * 1024 * 1024;
/// What the JSON parser of C daemons reads. They would take a file that is deeper as damaged and start a new one.
const MAX_LEVELS: usize = 32;

fn levels(value: &Value) -> usize {
    1 + match value {
        Value::Array(items) => items.iter().map(levels).max().unwrap_or(0),
        Value::Object(items) => items.values().map(levels).max().unwrap_or(0),
        _ => 0,
    }
}
const FILE: &str = "default";
const INITIAL: &[u8] = b"{\"version\":1}";

pub struct Settings {
    dir: PathBuf,
    /// Keeps readers and other writers away from a change.
    lock: RwLock<()>,
}

pub enum SettingsAction {
    Get,
    Put(Value),
}

/// An integer from 1 that can still be incremented once.
fn version(object: &Value) -> Option<i64> {
    let version = object.get("version")?.as_i64()?;
    (1..i64::MAX).contains(&version).then_some(version)
}

fn bad(message: &str) -> ApiError {
    ApiError::json(400, message)
}

fn failed(message: &str, path: &Path, error: &std::io::Error) -> ApiError {
    tracing::error!("settings: {message} ({}): {error}", path.display());
    ApiError::json(500, message)
}

impl Settings {
    /// The settings are in `<varlib>/settings`.
    pub fn new(varlib: &Path) -> Self {
        Self {
            dir: varlib.join("settings"),
            lock: RwLock::new(()),
        }
    }

    /// The stored object and its version. Without a valid one, the initial object.
    fn stored(&self) -> (Vec<u8>, i64) {
        let path = self.dir.join(FILE);
        let Ok(data) = files::read(&path, MAX_SIZE as u64) else {
            return (INITIAL.to_vec(), 1);
        };
        match serde_json::from_slice(&data)
            .ok()
            .as_ref()
            .and_then(version)
        {
            Some(version) => (data, version),
            None => {
                tracing::error!("the settings file {} has no valid version", path.display());
                (INITIAL.to_vec(), 1)
            }
        }
    }

    fn put(&self, object: &Value) -> Result<Reply, ApiError> {
        // the lock guards files, not memory: a panic elsewhere left nothing half done here
        let _guard = self.lock.write().unwrap_or_else(PoisonError::into_inner);
        files::ensure_dir(&self.dir).map_err(|e| {
            failed(
                "Settings path cannot be created or accessed.",
                &self.dir,
                &e,
            )
        })?;
        let (_, stored) = self.stored();
        let mut object = object.clone();
        let Some(given) = object.get_mut("version") else {
            return Err(bad("Field version is not found in payload"));
        };
        let Some(new) = given.as_i64().filter(|v| (1..i64::MAX).contains(v)) else {
            return Err(bad("Field version must be a positive integer"));
        };
        if new != stored {
            let message = "Payload version does not match the version of the stored object";
            return Err(ApiError::json(409, message));
        }
        if new == i64::MAX - 1 {
            return Err(bad("Field version cannot be incremented any further"));
        }
        *given = Value::from(new + 1);

        let new_file = self.dir.join(format!("{FILE}.new"));
        let file = self.dir.join(FILE);
        let new = NewFile::create(new_file.clone(), file.clone(), Access::Usual)
            .and_then(|mut new| {
                new.write_all(object.to_string().as_bytes())?;
                Ok(new)
            })
            .map_err(|e| failed("Cannot save payload to file", &new_file, &e))?;
        new.replace().map_err(|e| {
            failed(
                "Failed to move the payload file to its final location",
                &file,
                &e,
            )
        })?;
        Ok(Reply::json(status_message(200, "OK")))
    }
}

impl Operation for Settings {
    type Request = SettingsAction;

    fn parse(&self, call: &Call<'_>) -> Result<SettingsAction, ApiError> {
        if call.params.all(&["file"]).any(|file| file != FILE) {
            return Err(bad("Only the 'default' settings file is supported."));
        }
        if !call.caller.host.local {
            return Err(bad("Settings API is only allowed for the agent node."));
        }
        let body = &call.request.body;
        match call.request.method {
            Method::Get => Ok(SettingsAction::Get),
            Method::Put if body.is_empty() => {
                Err(bad("Settings API PUT action requires a payload."))
            }
            Method::Put if body.len() > MAX_SIZE => Err(ApiError::json(
                413,
                "Settings API PUT payload exceeds the maximum allowed size.",
            )),
            Method::Put => match serde_json::from_slice(body) {
                Ok(Value::Null) | Err(_) => Err(bad("Payload cannot be parsed as a JSON object")),
                Ok(object) if levels(&object) > MAX_LEVELS => {
                    Err(bad("Payload cannot be parsed as a JSON object"))
                }
                Ok(object) => Ok(SettingsAction::Put(object)),
            },
            _ => Err(bad(
                "Invalid HTTP mode. HTTP modes GET and PUT are supported.",
            )),
        }
    }

    fn run(&self, _: &Caller<'_>, action: &SettingsAction) -> Result<Reply, ApiError> {
        match action {
            SettingsAction::Get => {
                let _guard = self.lock.read().unwrap_or_else(PoisonError::into_inner);
                Ok(Reply::json(self.stored().0))
            }
            SettingsAction::Put(object) => self.put(object),
        }
    }
}
