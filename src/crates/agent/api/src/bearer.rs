// SPDX-License-Identifier: GPL-3.0-or-later
//! Bearer tokens: what Netdata Cloud gives to the browser of a signed in user, so that it can talk to the agent
//! directly. They are kept in `<varlib>/bearer_tokens`, one file each, which the C daemon reads and writes too.
//! C: `http_auth.c`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use nd_base::Seconds;
use nd_http::{Auth, AuthMethod, Bearer, Role};
use nd_text::{JsonOptions, JsonWriter};
use twox_hash::XxHash3_64;
use uuid::Uuid;

use crate::params::uuid;
use crate::{access, files};

const LIFETIME: Seconds = 86_400;
/// A token is given again to the same user while it lasts longer than this.
const REUSE_ABOVE: Seconds = 2 * 3600;
const MAX_FILE: u64 = 1024 * 1024;
/// Expired tokens are removed every so many new ones.
const SWEEP_EVERY: u32 = 1000;
/// The room for a name in C, with its NUL.
const NAME_SIZE: usize = 64;
/// The access in the hash of the C daemons that GCC made, see [`signature`].
const BUILT_BY_GCC: u32 = 0;

/// Whom a token stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    account_id: Uuid,
    client_name: String,
    access: u32,
    role: Role,
    created: Seconds,
    expires: Seconds,
}

/// A token that was given out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Issued {
    pub token: Uuid,
    pub expires: Seconds,
}

#[derive(serde::Deserialize)]
struct TokenFile {
    #[serde(rename = "version")]
    _version: i64,
    host_uuid: Option<Uuid>,
    token: Option<Uuid>,
    cloud_account_id: Option<Uuid>,
    client_name: String,
    access: Vec<String>,
    user_role: String,
    created_s: u64,
    expires_s: u64,
    signature: u64,
}

#[derive(Default)]
struct State {
    tokens: HashMap<Uuid, Token>,
    created: u32,
}

/// The tokens of this agent, and whether it is protected: then who has no token sees no data.
pub struct BearerTokens {
    dir: PathBuf,
    machine_guid: Uuid,
    protected: AtomicBool,
    state: Mutex<State>,
}

fn clock() -> Seconds {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as Seconds)
}

/// Cuts a name to what C keeps of it.
fn fit(name: &str) -> &str {
    let mut end = name.len().min(NAME_SIZE - 1);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name.get(..end).unwrap_or_default()
}

/// The hash of the C structure of `bearer_token_signature()`, padding included. It finds damage, not forgery: it has no
/// secret, and whoever can write the directory is trusted.
///
/// GCC 14 at `-O2` compiles that function without the copy of the access, so daemons made with it hash 0 there, and
/// those made with Clang hash the access. Both are accepted, and [`BUILT_BY_GCC`] is written.
fn signature(machine_guid: &Uuid, token: &Uuid, t: &Token, access: u32) -> u64 {
    let mut raw = Vec::with_capacity(136);
    raw.extend_from_slice(machine_guid.as_bytes());
    raw.extend_from_slice(token.as_bytes());
    raw.extend_from_slice(t.account_id.as_bytes());
    raw.extend_from_slice(t.client_name.as_bytes());
    raw.resize(48 + NAME_SIZE, 0);
    // C packs its enumerations: two bytes, one byte, and then five of padding
    raw.extend_from_slice(&(access as u16).to_ne_bytes());
    raw.push(t.role as u8);
    raw.resize(120, 0);
    raw.extend_from_slice(&t.created.to_ne_bytes());
    raw.extend_from_slice(&t.expires.to_ne_bytes());
    XxHash3_64::oneshot(&raw)
}

impl BearerTokens {
    /// Loads the tokens of `<varlib>/bearer_tokens`. `protected` is `[web] bearer token protection`.
    pub fn open(varlib: &Path, machine_guid: Uuid, protected: bool) -> Self {
        let this = Self {
            dir: varlib.join("bearer_tokens"),
            machine_guid,
            protected: AtomicBool::new(protected),
            state: Mutex::default(),
        };
        if let Err(e) = files::ensure_dir(&this.dir) {
            tracing::error!("cannot create the directory {}: {e}", this.dir.display());
        }
        this.load_all(clock());
        this
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // every change is one insert or remove, so the state is good even after a panic
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn load_all(&self, now: Seconds) {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) => {
                tracing::error!(
                    "cannot read the bearer tokens of {}: {e}",
                    self.dir.display()
                );
                return;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(token) = name.to_str().and_then(uuid) {
                self.load(&token);
            }
        }
        self.sweep(now);
    }

    fn path(&self, token: &Uuid) -> PathBuf {
        self.dir.join(token.to_string())
    }

    /// Takes a token from its file. A file that is not a valid token is removed.
    fn load(&self, token: &Uuid) -> Option<Token> {
        let path = self.path(token);
        let data = files::read(&path, MAX_FILE).ok()?;
        let json: serde_json::Value = match serde_json::from_slice(&data) {
            Ok(json) => json,
            Err(e) => {
                tracing::error!("cannot parse the bearer token file {}: {e}", path.display());
                return None;
            }
        };
        match self.check(token, json) {
            Ok(loaded) => {
                self.lock()
                    .tokens
                    .entry(*token)
                    .or_insert_with(|| loaded.clone());
                Some(loaded)
            }
            Err(why) => {
                tracing::error!("invalid bearer token file {}: {why}", path.display());
                self.remove(token);
                None
            }
        }
    }

    fn check(&self, token: &Uuid, json: serde_json::Value) -> Result<Token, String> {
        let file: TokenFile = serde_json::from_value(json).map_err(|e| e.to_string())?;
        if file.token != Some(*token) {
            return Err("the token does not match the file name".into());
        }
        if file.host_uuid != Some(self.machine_guid) {
            return Err("the token is of another agent".into());
        }
        let time = |t: u64| Seconds::try_from(t).map_err(|_| "a date is invalid".to_string());
        let loaded = Token {
            account_id: file.cloud_account_id.unwrap_or_default(),
            client_name: fit(&file.client_name).to_string(),
            access: file
                .access
                .iter()
                .fold(0, |all, name| all | access::from_name(name)),
            role: Role::from_name(&file.user_role),
            created: time(file.created_s)?,
            expires: time(file.expires_s)?,
        };
        if loaded.created == 0 || loaded.created >= loaded.expires {
            return Err("the dates are invalid".into());
        }
        let valid = [BUILT_BY_GCC, loaded.access]
            .iter()
            .any(|access| signature(&self.machine_guid, token, &loaded, *access) == file.signature);
        if !valid {
            return Err("the signature is invalid".into());
        }
        Ok(loaded)
    }

    fn save(&self, token: &Uuid, t: &Token) -> io::Result<()> {
        let mut json = JsonWriter::new(JsonOptions::MINIFY);
        json.member_add_uint64("version", 1);
        json.member_add_uuid("host_uuid", Some(self.machine_guid.as_bytes()));
        json.member_add_uuid("token", Some(token.as_bytes()));
        json.member_add_uuid("cloud_account_id", Some(t.account_id.as_bytes()));
        json.member_add_string("client_name", &t.client_name);
        json.member_add_array("access");
        for name in access::names(t.access) {
            json.add_array_item_string(name);
        }
        json.array_close();
        json.member_add_string("user_role", t.role.name());
        json.member_add_int64("created_s", t.created);
        json.member_add_int64("expires_s", t.expires);
        json.member_add_uint64(
            "signature",
            signature(&self.machine_guid, token, t, BUILT_BY_GCC),
        );
        files::write(&self.path(token), &json.finalize(), 0o600)
    }

    fn remove(&self, token: &Uuid) {
        let path = self.path(token);
        if let Err(e) = fs::remove_file(&path) {
            tracing::error!("cannot remove {}: {e}", path.display());
        }
    }

    fn sweep(&self, now: Seconds) {
        let mut expired = Vec::new();
        self.lock().tokens.retain(|token, t| {
            let keep = t.expires >= now;
            if !keep {
                expired.push(*token);
            }
            keep
        });
        for token in &expired {
            self.remove(token);
        }
    }

    pub fn is_protected(&self) -> bool {
        self.protected.load(Ordering::Relaxed)
    }

    /// Until the agent stops: the configuration decides at its next start.
    pub fn set_protected(&self, protected: bool) {
        self.protected.store(protected, Ordering::Relaxed);
    }

    /// The identity behind the token of a header, for `nd_http::Handler::bearer`.
    pub fn lookup(&self, header: &str) -> Bearer {
        self.identity(header, clock())
            .map_or(Bearer::Unknown, Bearer::Identity)
    }

    fn identity(&self, header: &str, now: Seconds) -> Option<Auth> {
        // scripts send these when they have no token
        if matches!(header, "" | "null" | "undefined") {
            return None;
        }
        let Some(token) = uuid(header) else {
            tracing::info!("an invalid bearer token was received");
            return None;
        };
        let known = self.lock().tokens.get(&token).cloned();
        // another daemon on the same directory may have made it
        let t = known.or_else(|| self.load(&token))?;
        (t.expires > now).then_some(Auth {
            method: AuthMethod::Bearer,
            role: t.role,
            access: t.access,
            user_name: t.client_name,
            account_id: t.account_id,
        })
    }

    /// A token for a user, new or one that the same user already has.
    pub fn issue(&self, user: &Auth) -> Issued {
        self.issue_at(user, clock())
    }

    fn issue_at(&self, user: &Auth, now: Seconds) -> Issued {
        let name = fit(&user.user_name);
        let (token, t, sweep) = {
            let mut state = self.lock();
            let same = state.tokens.iter().find(|(_, t)| {
                t.expires > now + REUSE_ABOVE
                    && t.role == user.role
                    && t.access == user.access
                    && t.account_id == user.account_id
                    && t.client_name == name
            });
            if let Some((token, t)) = same {
                return Issued {
                    token: *token,
                    expires: t.expires,
                };
            }
            let token = Uuid::new_v4();
            let t = Token {
                account_id: user.account_id,
                client_name: name.to_string(),
                access: user.access,
                role: user.role,
                created: now,
                expires: now + LIFETIME,
            };
            state.tokens.insert(token, t.clone());
            state.created = state.created.wrapping_add(1);
            (token, t, state.created.is_multiple_of(SWEEP_EVERY))
        };
        // a token that is not saved works until the agent stops
        if let Err(e) = self.save(&token, &t) {
            tracing::error!(
                "cannot save the bearer token file {}: {e}",
                self.path(&token).display()
            );
        }
        if sweep {
            self.sweep(now);
        }
        Issued {
            token,
            expires: t.expires,
        }
    }
}

#[cfg(test)]
mod tests;
