// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/manage/health`: silencing alerts from scripts, with a key that is in a file of the server.

use std::path::Path;
use std::sync::Arc;

use uuid::Uuid;

use crate::{ApiError, Call, Handler, Params, Reply, files};

/// The commands of `manage/health`: `cmd`, `alarm`, `chart`, `context`, `host`. The answer is text, or the JSON list.
pub trait HealthCommands: Send + Sync + 'static {
    fn manage(&self, params: &Params) -> Reply;
}

/// The key of `[registry] netdata management api key file`.
pub struct ManagementKey(String);

impl ManagementKey {
    /// Reads the key, or makes one.
    pub fn open(path: &Path) -> Self {
        let regular = path.symlink_metadata().map(|m| m.is_file());
        if matches!(regular, Ok(true)) {
            let text = files::read(path, 1024).unwrap_or_default();
            let key = text.get(..36).and_then(|t| Uuid::try_parse_ascii(t).ok());
            if let Some(key) = key {
                return Self(key.to_string());
            }
            tracing::error!("the management API key of {} is not valid", path.display());
        }
        let key = Uuid::new_v4().to_string();
        let saved = match regular {
            // a link or a device that somebody put there is not for us to replace
            Ok(false) => Err(std::io::Error::other("it is not a regular file")),
            _ => nd_sys::write_private_file(path, key.as_bytes()),
        };
        if let Err(e) = saved {
            tracing::error!(
                "cannot save the management API key to {}: {e}",
                path.display()
            );
        }
        Self(key)
    }

    /// Takes the same time for every wrong key of the right length.
    fn is(&self, given: &str) -> bool {
        let (a, b) = (self.0.as_bytes(), given.as_bytes());
        let differences = a.iter().zip(b).fold(0, |all, (a, b)| all | (a ^ b));
        a.len() == b.len() && std::hint::black_box(differences) == 0
    }
}

pub struct Manage {
    pub key: ManagementKey,
    pub health: Arc<dyn HealthCommands>,
}

impl Handler for Manage {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        if call.subpath != "health" {
            return Err(ApiError::not_found(
                "Invalid management request. Currently only 'health' is supported.",
            ));
        }
        // X-Auth-Token
        if !call
            .request
            .auth_token
            .as_deref()
            .is_some_and(|token| self.key.is(token))
        {
            return Err(ApiError::new(403, "Auth Error\n"));
        }
        Ok(self.health.manage(&call.params))
    }
}
