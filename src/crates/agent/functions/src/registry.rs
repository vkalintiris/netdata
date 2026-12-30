// SPDX-License-Identifier: GPL-3.0-or-later
//! The functions of one host.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use nd_plugin_proto::LINE_MAX;
use nd_plugin_proto::command::Access;
use nd_text::sanitize::function_name;

use crate::access;
use crate::provider::Provider;
use crate::reply::{Reply, status};
use crate::sync::lock;

/// The longest command: a longer one does not fit the line that carries it to a plugin.
const COMMAND_MAX: usize = LINE_MAX - 1024;
/// The longest source. With the longest command and the rest of the line it stays within a protocol line.
const SOURCE_MAX: usize = 800;
/// The priority of a registration that gives none.
const PRIORITY_DEFAULT: i32 = 100;

/// What the owner of a host's functions wants to know. Calls arrive outside every lock of this crate.
pub trait HostHooks: Send + Sync + 'static {
    /// The listed functions changed; `manifest` when what Cloud is told may have changed too.
    fn changed(&self, _manifest: bool) {}

    /// A parent is being streamed to, so removals have to be kept for it.
    fn wants_removals(&self) -> bool {
        false
    }
}

impl HostHooks for () {}

/// Who registers a function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Plugin,
    Child,
    Daemon,
}

/// Who removes a function.
#[derive(Clone, Copy)]
pub enum Remover<'a> {
    /// A plugin removes only what its own connection registered.
    Plugin(&'a Arc<dyn Provider>),
    Child,
    Daemon,
}

/// A registration as it arrives.
#[derive(Clone, Copy, Debug, Default)]
pub struct Definition<'a> {
    pub name: &'a [u8],
    pub help: &'a [u8],
    /// Empty means `top`. `hidden` keeps the function out of lists and refuses it to the public APIs.
    pub tags: &'a [u8],
    pub timeout_s: i32,
    /// Zero means the default, 100.
    pub priority: i32,
    pub version: u32,
    pub access: Access,
}

/// A registered function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Function {
    pub name: String,
    pub(crate) help: String,
    pub(crate) tags: String,
    pub(crate) timeout_s: i32,
    pub(crate) priority: i32,
    pub(crate) version: u32,
    pub(crate) access: Access,
    /// Not listed, and refused unless the caller may call restricted functions.
    pub(crate) restricted: bool,
    /// Part of dynamic configuration (`config`, `config <id>`): not listed and not streamed one by one.
    pub(crate) dyncfg: bool,
}

#[derive(Clone)]
pub(crate) struct Method {
    pub(crate) function: Arc<Function>,
    pub(crate) provider: Arc<dyn Provider>,
    generation: u64,
}

#[derive(Default)]
struct Inner {
    methods: BTreeMap<String, Method>,
    /// Names to send to the parent as `FUNCTION_DEL`.
    removed: BTreeSet<String>,
    generation: u64,
    closed: bool,
}

/// The functions of one host, made by [`crate::Functions::host`].
pub struct HostFunctions {
    hooks: Box<dyn HostHooks>,
    limit: usize,
    inner: Mutex<Inner>,
}

/// A name or a source, made safe to log and to put in a protocol line.
pub(crate) fn sanitize(text: &[u8]) -> String {
    let size = text.len().min(SOURCE_MAX) + 1;
    cut(
        String::from_utf8_lossy(&function_name(text, size)),
        SOURCE_MAX,
    )
}

/// Bytes that are not UTF-8 grow when they are replaced, so the limit counts afterwards.
fn cut(text: Cow<'_, str>, limit: usize) -> String {
    let mut text = text.into_owned();
    text.truncate(text.floor_char_boundary(limit));
    text
}

/// A caller's command. Too long a command is cut, not refused: it still names its function.
pub(crate) fn sanitize_command(command: &[u8]) -> String {
    // invalid UTF-8 is written in hex, so the result can be twice as long as the input
    let size = command.len().saturating_mul(2).min(COMMAND_MAX) + 1;
    cut(
        String::from_utf8_lossy(&function_name(command, size)),
        COMMAND_MAX,
    )
}

fn is_dyncfg_name(name: &str) -> bool {
    name == "config" || name.starts_with("config ")
}

/// Whether a command, as a caller sent it, is one of dynamic configuration.
pub fn is_dyncfg_command(command: &[u8]) -> bool {
    is_dyncfg_name(&sanitize_command(command))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.get(..LINE_MAX).unwrap_or(bytes)).into_owned()
}

impl HostFunctions {
    pub(crate) fn new(hooks: Box<dyn HostHooks>, limit: usize) -> Self {
        Self {
            hooks,
            limit,
            inner: Mutex::default(),
        }
    }

    /// Adds a function, or replaces the one of the same name. `false` when it is refused.
    pub fn register(
        &self,
        origin: Origin,
        definition: Definition<'_>,
        provider: Arc<dyn Provider>,
    ) -> bool {
        let name = sanitize(definition.name);
        if name.is_empty() {
            tracing::warn!("FUNCTION: refusing a registration: the name is empty after sanitizing");
            return false;
        }
        let dyncfg = is_dyncfg_name(&name);
        if dyncfg && origin == Origin::Plugin {
            tracing::warn!(
                "FUNCTION: a plugin attempted to register the reserved dynamic configuration function \
                 '{name}'. Ignoring it."
            );
            return false;
        }
        let mut tags = text(definition.tags);
        if tags.is_empty() {
            tags = "top".into();
        }
        let restricted = !dyncfg && (name.starts_with("__") || tags.contains("hidden"));
        let function = Arc::new(Function {
            name: name.clone(),
            help: text(definition.help),
            tags,
            timeout_s: definition.timeout_s,
            priority: match definition.priority {
                0 => PRIORITY_DEFAULT,
                p => p,
            },
            version: definition.version,
            access: definition.access,
            restricted,
            dyncfg,
        });

        let replaced = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return false;
            }
            if inner.methods.len() >= self.limit && !inner.methods.contains_key(&name) {
                tracing::warn!("FUNCTION: too many functions on a host, not registering '{name}'");
                return false;
            }
            let generation = inner.generation;
            let method = Method {
                function,
                provider,
                generation,
            };
            inner.methods.insert(name, method)
        };
        // a provider may run code when it is dropped, so not under the lock
        drop(replaced);
        self.hooks.changed(!dyncfg);
        true
    }

    /// Removes a function. `false` when there is none or this remover may not remove it.
    pub fn unregister(&self, name: &[u8], by: Remover<'_>) -> bool {
        let name = sanitize(name);
        let wants_removals = self.hooks.wants_removals();
        let (removed, manifest) = {
            let mut inner = lock(&self.inner);
            let Some(method) = inner.methods.get(&name) else {
                return false;
            };
            let dyncfg = method.function.dyncfg;
            match by {
                Remover::Daemon => {}
                _ if dyncfg => {
                    tracing::warn!(
                        "FUNCTION: refusing to remove the dynamic configuration function '{name}'"
                    );
                    return false;
                }
                Remover::Plugin(provider) => {
                    if !std::ptr::addr_eq(Arc::as_ptr(provider), Arc::as_ptr(&method.provider)) {
                        tracing::warn!(
                            "FUNCTION: refusing to remove '{name}': another connection registered it"
                        );
                        return false;
                    }
                }
                Remover::Child => {}
            }
            let manifest = !(dyncfg || method.function.restricted);
            let removed = inner.methods.remove(&name);
            if !dyncfg && wants_removals && inner.removed.len() < self.limit {
                inner.removed.insert(name);
            }
            (removed, manifest)
        };
        drop(removed);
        self.hooks.changed(manifest);
        true
    }

    /// The host was lost: what is registered now stays unavailable until it is registered again.
    pub fn retire_all(&self) {
        lock(&self.inner).generation += 1;
    }

    /// The host is being destroyed. Calls in progress go on.
    pub fn close(&self) {
        let mut inner = lock(&self.inner);
        inner.closed = true;
        let methods = std::mem::take(&mut inner.methods);
        inner.removed.clear();
        drop(inner);
        // a provider may run code when it is dropped
        drop(methods);
    }

    /// Whether this exact function can be called.
    pub fn available(&self, name: &str) -> bool {
        let inner = lock(&self.inner);
        let method = inner.methods.get(name);
        method.is_some_and(|m| m.generation == inner.generation && m.provider.is_available())
    }

    /// Whether a caller may run `command`, without running it: the function it names, or the answer to give.
    pub fn authorize(
        &self,
        command: &[u8],
        user: Access,
        allow_restricted: bool,
    ) -> Result<Arc<Function>, Reply> {
        let command = sanitize_command(command);
        Ok(self.resolve(&command, user, allow_restricted)?.function)
    }

    /// `command` is sanitized.
    pub(crate) fn resolve(
        &self,
        command: &str,
        user: Access,
        allow_restricted: bool,
    ) -> Result<Method, Reply> {
        let method = self.find(command)?;
        if method.function.restricted && !allow_restricted {
            return Err(Reply::error(
                access::denial_status(user),
                "This feature is not available via this API.",
            ));
        }
        access::check(user, method.function.access)?;
        Ok(method)
    }

    /// Words are dropped from the end of the command until it names a function: the rest are its arguments.
    fn find(&self, command: &str) -> Result<Method, Reply> {
        let inner = lock(&self.inner);
        let mut name = command;
        let mut unavailable = false;
        while !name.is_empty() {
            if let Some(method) = inner.methods.get(name) {
                if method.generation == inner.generation && method.provider.is_available() {
                    return Ok(method.clone());
                }
                unavailable = true;
            }
            name = name.trim_end_matches(|c| c != ' ').trim_end_matches(' ');
        }
        drop(inner);

        Err(if unavailable {
            Reply::error(
                status::SERVICE_UNAVAILABLE,
                "The plugin that registered this feature, is not currently running.",
            )
        } else {
            Reply::error(
                status::NOT_FOUND,
                "This feature is not available on this host at this time.",
            )
        })
    }

    /// The available functions, by name; `None` once closed.
    pub(crate) fn snapshot(&self) -> Option<Vec<Arc<Function>>> {
        let inner = lock(&self.inner);
        if inner.closed {
            return None;
        }
        Some(
            inner
                .methods
                .values()
                .filter(|m| m.generation == inner.generation && m.provider.is_available())
                .map(|m| m.function.clone())
                .collect(),
        )
    }

    pub(crate) fn take_removed(&self) -> BTreeSet<String> {
        std::mem::take(&mut lock(&self.inner).removed)
    }
}
