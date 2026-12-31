// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of what users changed, which the C daemon reads and writes too, and the schema files.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use nd_functions::Access;
use nd_plugin_proto::LINE_MAX;
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType};
use uuid::Uuid;

use crate::node::{Node, Protocol, Saved, template_of};

const VERSION: u32 = 1;
const SUFFIX: &str = ".dyncfg";
/// The most a saved payload or a schema may be, as in C.
const PAYLOAD_MAX: u64 = 20 * 1024 * 1024;
const FILE_MAX: u64 = PAYLOAD_MAX + 64 * 1024;

/// The id as a file name: `%XX` for what a file name should not have.
pub(crate) fn escape_id(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for c in id.bytes() {
        if !c.is_ascii_graphic() || b"`$/:|".contains(&c) {
            out.push_str(&format!("%{c:02X}"));
        } else {
            out.push(char::from(c));
        }
    }
    out
}

fn file_name(id: &str) -> String {
    escape_id(id) + SUFFIX
}

/// Who owns a file name.
#[derive(Default)]
struct Claim {
    id: String,
    /// The file is kept under this older name.
    alias: Option<String>,
    /// Damaged or claimed twice: it is neither written nor deleted.
    unsafe_: bool,
}

/// One change of the directory, for the thread that writes: nothing else waits for the disk.
pub(crate) enum FileOp {
    Write {
        path: PathBuf,
        data: Vec<u8>,
        /// No file of this name is known: one that is there is not ours.
        new: bool,
    },
    Delete(PathBuf),
    /// Nothing is known under this name, and nothing may be there.
    Absent(PathBuf),
}

impl FileOp {
    pub(crate) fn run(self) -> bool {
        match self {
            Self::Write { path, data, new } => {
                // never over a file that no scan has seen
                if new && fs::symlink_metadata(&path).is_ok() {
                    tracing::error!("DYNCFG: '{}' exists already", path.display());
                    return false;
                }
                write_atomically(&path, &data)
                    .inspect_err(|e| {
                        tracing::error!("DYNCFG: cannot write '{}': {e}", path.display());
                    })
                    .is_ok()
            }
            Self::Delete(path) => match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    tracing::error!("DYNCFG: cannot delete '{}': {e}", path.display());
                    false
                }
                _ => true,
            },
            Self::Absent(path) => {
                fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            }
        }
    }
}

/// The directory of the saved configurations.
pub(crate) struct Store {
    dir: PathBuf,
    names: BTreeMap<String, Claim>,
    /// The directory could not be read, so nothing is known to be absent.
    incomplete: bool,
}

/// A file as it was read.
#[derive(Default)]
struct Record {
    id: Option<String>,
    host: Uuid,
    path: String,
    kind: ConfigType,
    cmds: Cmds,
    sync: bool,
    template: Option<String>,
    saved: Saved,
    unsafe_: bool,
    /// The ids that a later `id=` line replaced.
    replaced_ids: Vec<String>,
    /// The id may be known, but the file cannot be used.
    unreadable: bool,
}

impl Store {
    /// Creates the directory and reads every saved configuration.
    pub(crate) fn load(varlib: &Path) -> (Self, Vec<(String, Node)>) {
        let mut store = Self {
            dir: varlib.join("config"),
            names: BTreeMap::new(),
            incomplete: true,
        };
        if let Err(e) = fs::DirBuilder::new().mode(0o755).create(&store.dir)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            tracing::error!(dir = %store.dir.display(), "DYNCFG: cannot create the directory: {e}");
        }
        let mut nodes = Vec::new();
        let names = fs::read_dir(&store.dir).and_then(|entries| {
            entries
                .map(|e| Ok(e?.file_name()))
                .collect::<io::Result<Vec<_>>>()
        });
        match names {
            Ok(mut names) => {
                names.sort();
                for name in names.iter().filter_map(|n| n.to_str()) {
                    if name.ends_with(SUFFIX) {
                        nodes.extend(store.load_one(name));
                    }
                }
                store.incomplete = false;
            }
            Err(e) => tracing::error!(
                dir = %store.dir.display(),
                "DYNCFG: cannot read the directory: {e}. Dynamic configurations cannot be saved or deleted until \
                 it is readable and the agent is restarted."
            ),
        }
        (store, nodes)
    }

    fn claim(&mut self, name: String, id: &str, alias: Option<String>, unsafe_: bool) {
        match self.names.get_mut(&name) {
            Some(claim) => {
                claim.unsafe_ = true;
                tracing::error!("DYNCFG: conflicting saved configurations for '{name}'");
            }
            None => {
                let id = id.to_string();
                self.names.insert(name, Claim { id, alias, unsafe_ });
            }
        }
    }

    /// Every file claims its names, also one that tells nothing: what users saved in it is unknown, not absent.
    fn load_one(&mut self, name: &str) -> Option<(String, Node)> {
        let mut record = match read(&self.dir.join(name)) {
            Ok(bytes) => parse(&bytes),
            Err(e) => {
                tracing::error!("DYNCFG: cannot read the saved configuration '{name}': {e}");
                Record::default()
            }
        };
        for id in &record.replaced_ids {
            self.claim(file_name(id), "", None, true);
        }
        let Some(id) = record.id.take() else {
            tracing::error!("DYNCFG: the saved configuration '{name}' cannot be used");
            self.claim(name.to_string(), "", None, true);
            // an older agent may have used the id itself as the file name
            let escaped = file_name(name.strip_suffix(SUFFIX).unwrap_or(name));
            if escaped != name {
                self.claim(escaped, "", None, true);
            }
            return None;
        };

        let unsafe_ = record.unsafe_ || record.unreadable;
        let canonical = file_name(&id);
        let alias = (canonical != name).then(|| name.to_string());
        self.claim(canonical, &id, alias.clone(), unsafe_);
        if alias.is_some() {
            self.claim(name.to_string(), &id, None, unsafe_);
        }
        if record.unreadable {
            tracing::error!("DYNCFG: the saved configuration '{name}' cannot be used");
            return None;
        }
        if record.unsafe_ || record.saved.invalid_payload {
            tracing::warn!("DYNCFG: invalid saved data in '{name}'");
        }
        Some((id, record.into_node()))
    }

    fn claimed(&self, id: &str) -> Option<&Claim> {
        self.names.get(&file_name(id))
    }

    /// The file that this id may write or delete.
    fn target(&self, id: &str) -> Option<String> {
        if self.incomplete {
            return None;
        }
        let canonical = file_name(id);
        let Some(claim) = self.names.get(&canonical) else {
            return Some(canonical);
        };
        if claim.unsafe_ || claim.id != id {
            return None;
        }
        match &claim.alias {
            None => Some(canonical),
            Some(alias) => {
                let other = self.names.get(alias)?;
                (!other.unsafe_ && other.id == id).then(|| alias.clone())
            }
        }
    }

    pub(crate) fn is_unsafe(&self, id: &str) -> bool {
        self.target(id).is_none()
    }

    pub(crate) fn is_present(&self, id: &str) -> bool {
        self.claimed(id).is_some_and(|c| c.id == id)
    }

    /// Whether the id is short enough to have a file.
    pub(crate) fn can_name(id: &str) -> bool {
        file_name(id).len() <= 255
    }

    /// What removes the file of `id`; `None` when it may not be touched. [`Self::forget`] follows.
    pub(crate) fn delete(&mut self, id: &str) -> Option<FileOp> {
        let path = self.dir.join(self.target(id)?);
        // a file that no scan has seen is not ours to remove
        Some(match self.is_present(id) {
            true => FileOp::Delete(path),
            false => FileOp::Absent(path),
        })
    }

    /// The file of `id` is not there.
    pub(crate) fn forget(&mut self, id: &str) {
        if let Some(name) = self.target(id).filter(|_| self.is_present(id)) {
            self.names.remove(&name);
            self.names.remove(&file_name(id));
        }
    }

    /// What writes the saved state of a node; counts the save and takes the name at once, so that what follows
    /// sees it. `None` when it cannot be saved.
    pub(crate) fn save(&mut self, id: &str, node: &mut Node) -> Option<FileOp> {
        if node.saved.invalid_payload {
            return None;
        }
        let name = self.target(id)?;
        let new = !self.is_present(id);
        let path = self.dir.join(&name);

        let modified_ut = nd_base::now_us();
        let created_ut = match node.saved.created_ut {
            0 => modified_ut,
            t => t,
        };
        let saves = node.saved.saves.saturating_add(1);
        let data = render(id, node, created_ut, modified_ut, saves);
        if new {
            self.claim(name, id, None, false);
        }
        node.saved.created_ut = created_ut;
        node.saved.modified_ut = modified_ut;
        node.saved.saves = saves;
        Some(FileOp::Write { path, data, new })
    }
}

/// A value that stays on its line.
fn line(value: &str) -> String {
    value.replace(|c: char| c.is_control(), " ")
}

fn render(id: &str, node: &Node, created_ut: u64, modified_ut: u64, saves: u32) -> Vec<u8> {
    let template = match node.kind {
        ConfigType::Job => template_of(id).map(|t| format!("template={t}\n")),
        _ => None,
    };
    let cmds: String = node.cmds.names().map(|c| format!("{c} ")).collect();
    let mut data = format!(
        "version={VERSION}\nid={id}\n{template}host={host}\npath={path}\ntype={kind}\nsource_type={source_type}\n\
         source={source}\ncreated={created_ut}\nmodified={modified_ut}\nsync={sync}\n\
         user_disabled={disabled}\nsaves={saves}\ncmds={cmds}\n",
        template = template.unwrap_or_default(),
        host = node.host.simple(),
        path = line(&node.path),
        kind = node.kind.name(),
        source_type = node.saved.source_type.name(),
        source = line(&node.saved.source),
        sync = node.sync,
        disabled = node.saved.user_disabled,
    )
    .into_bytes();
    if let Some(payload) = node.saved.payload.as_deref().filter(|p| !p.is_empty()) {
        let header = format!(
            "content_type={}\ncontent_length={}\n---\n",
            line(&node.saved.content_type),
            payload.len()
        );
        data.extend_from_slice(header.as_bytes());
        data.extend_from_slice(payload);
    }
    data
}

fn write_atomically(path: &Path, data: &[u8]) -> io::Result<()> {
    // a link that somebody made is kept
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // next to the target: a rename does not cross file systems
    let temporary = path.with_file_name(format!(".dyncfg-{}", Uuid::new_v4().simple()));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o666)
            .open(&temporary)?;
        if let Ok(old) = fs::metadata(&path) {
            file.set_permissions(fs::Permissions::from_mode(old.permissions().mode()))?;
        }
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(&temporary, &path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// A regular file of a bounded size.
fn read(path: &Path) -> io::Result<Vec<u8>> {
    // a pipe must not block the start
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut data = Vec::new();
    File::open(path)?
        .take(FILE_MAX + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > FILE_MAX {
        return Err(io::Error::other("too big"));
    }
    Ok(data)
}

fn parse(data: &[u8]) -> Record {
    let mut r = Record::default();
    let (mut seen_disabled, mut seen_source, mut seen_type, mut seen_length) =
        (false, false, false, false);
    let mut length = 0;
    let mut payload = None;
    let mut rest = data;

    while !rest.is_empty() {
        let end = rest.iter().position(|&c| c == b'\n');
        let (text, after) = rest.split_at(end.map_or(rest.len(), |e| e + 1));
        rest = after;
        if text == b"---\n" {
            payload = Some(rest);
            break;
        }
        // a cut line can hide a second key
        if end.is_none() || text.len() > LINE_MAX || text.contains(&0) {
            r.unsafe_ = true;
        }
        let text = String::from_utf8_lossy(text);
        let Some((key, value)) = text.split_once('=') else {
            r.unsafe_ |= !text.trim().is_empty();
            continue;
        };
        let value = Some(value.trim()).filter(|v| !v.is_empty());

        match (key.trim(), value) {
            ("id", value) => {
                r.unsafe_ |= value.is_none() || r.id.is_some();
                r.replaced_ids.extend(r.id.clone());
                if let Some(value) = value {
                    r.id = Some(value.to_string());
                }
            }
            ("user_disabled", value) => {
                r.unsafe_ |= seen_disabled || !matches!(value, Some("true" | "false"));
                seen_disabled = true;
                r.saved.user_disabled = value == Some("true");
            }
            ("source_type", value) => {
                let kind = value.map(|v| SourceType::from_name(v.as_bytes()));
                r.unsafe_ |= seen_source
                    || value.is_none_or(|v| v != "none" && kind.is_none_or(|k| k.name() != v));
                seen_source = true;
                r.saved.source_type = kind.unwrap_or_default();
            }
            ("content_type", value) => {
                r.saved.invalid_payload |= seen_type || value.is_none();
                seen_type = true;
                r.saved.content_type = value.unwrap_or_default().to_string();
            }
            ("content_length", value) => {
                r.saved.invalid_payload |= seen_length;
                seen_length = true;
                let number = value
                    .filter(|v| v.bytes().all(|c| c.is_ascii_digit()))
                    .and_then(|v| v.parse::<u64>().ok())
                    .filter(|&n| n <= PAYLOAD_MAX);
                r.saved.invalid_payload |= number.is_none();
                length = number.unwrap_or(0);
            }
            (_, None) => {}
            ("version", Some(v)) => {
                if v.parse::<u32>().is_ok_and(|v| v > VERSION) {
                    tracing::info!("DYNCFG: a saved configuration has the newer version {v}");
                }
            }
            ("template", Some(v)) => r.template = Some(v.to_string()),
            ("host", Some(v)) => {
                r.host = nd_text::uuid::parse(v.as_bytes()).map_or(r.host, Uuid::from_bytes);
            }
            ("path", Some(v)) => r.path = v.to_string(),
            ("type", Some(v)) => r.kind = ConfigType::from_name(v.as_bytes()),
            ("source", Some(v)) => r.saved.source = v.to_string(),
            ("created", Some(v)) => r.saved.created_ut = v.parse().unwrap_or(0),
            ("modified", Some(v)) => r.saved.modified_ut = v.parse().unwrap_or(0),
            ("sync", Some(v)) => r.sync = v == "true",
            ("saves", Some(v)) => r.saved.saves = v.parse().unwrap_or(0),
            ("cmds", Some(v)) => r.cmds = Cmds::from_list(v.as_bytes()),
            _ => {}
        }
    }
    r.unsafe_ |= !seen_disabled;

    if let Some(template) = &r.template
        && (r.kind != ConfigType::Job
            || r.id.as_deref().and_then(template_of) != Some(template.as_str()))
    {
        r.unsafe_ = true;
    }

    let replacement = r.saved.source_type == SourceType::Dyncfg;
    match payload {
        None => r.saved.invalid_payload |= replacement || seen_type || seen_length,
        Some(payload) => {
            let actual = payload.len() as u64;
            if actual > PAYLOAD_MAX {
                r.unreadable = true;
                return r;
            }
            r.saved.invalid_payload |=
                !replacement || !seen_type || !seen_length || actual == 0 || length != actual;
            r.saved.payload = Some(payload.into());
        }
    }
    r
}

impl Record {
    /// The node of a configuration that no owner has registered.
    fn into_node(mut self) -> Node {
        self.saved.status = nd_plugin_proto::dyncfg::Status::Orphan;
        let mut node = Node {
            serial: 0,
            host: self.host,
            path: self.path,
            cmds: crate::node::sanitize_cmds(self.kind, self.saved.source_type, self.cmds),
            kind: self.kind,
            view_access: Access(0),
            edit_access: Access(0),
            current: Default::default(),
            saved: self.saved,
            restart_required: false,
            plugin_rejected: false,
            sync: self.sync,
            listed: false,
            owner: None,
            registrations: 0,
            replays: 0,
            reports: 0,
            let_go: false,
            protocol: Protocol::Plain,
        };
        let now = nd_base::now_us();
        node.current.created_ut = match node.saved.created_ut {
            0 => now,
            t => t,
        };
        node.adopted(0);
        if node.current.modified_ut == 0 {
            node.current.modified_ut = now;
        }
        node
    }
}

/// The schema file of an id, from the user's configuration directory or else the stock one.
pub(crate) fn schema(dirs: [&Path; 2], id: &str) -> Option<Vec<u8>> {
    let escaped = escape_id(id);
    // the plain id must not leave the directory
    let names = [
        Some(escaped.as_str()),
        Some(id).filter(|i| !i.contains('/')),
    ];
    dirs.iter().find_map(|dir| {
        names.into_iter().flatten().find_map(|name| {
            let data = read(&dir.join("schema.d").join(format!("{name}.json"))).ok()?;
            (data.len() as u64 <= PAYLOAD_MAX).then_some(data)
        })
    })
}
