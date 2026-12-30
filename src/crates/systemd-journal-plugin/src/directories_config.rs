//! The dynamic configuration of the directories where the plugin looks for journals.

use crate::files::JournalFiles;
use crate::watcher::WatcherHandle;
use async_trait::async_trait;
use netdata_plugin_protocol::{
    ConfigDeclaration, DynCfgCmds, DynCfgSourceType, DynCfgStatus, DynCfgType, FunctionCall,
    FunctionResult, HttpAccess,
};
use netdata_plugin_rt::{FunctionCallContext, ResultHandler};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const ID: &str = "systemd-journal:monitored-directories";
const MEMBER: &str = "journalDirectories";
const MAX_DIRECTORIES: usize = 100;
const CHECK_FOR: Duration = Duration::from_secs(3);
/// `PATH_MAX`, with the end of the string.
const MAX_PATH_BYTES: usize = 4096;

pub(crate) fn declaration() -> ConfigDeclaration {
    ConfigDeclaration {
        id: ID.to_string(),
        status: DynCfgStatus::Running,
        type_: DynCfgType::Single,
        path: "/logs/systemd-journal".to_string(),
        source_type: DynCfgSourceType::Internal,
        source: "internal".to_string(),
        cmds: DynCfgCmds::SCHEMA | DynCfgCmds::GET | DynCfgCmds::UPDATE,
        view_access: HttpAccess::empty(),
        edit_access: HttpAccess::empty(),
    }
}

/// Serves the `config` calls of the Agent.
pub(crate) struct DirectoriesConfig {
    pub(crate) files: Arc<JournalFiles>,
    pub(crate) watcher: WatcherHandle,
}

#[async_trait]
impl ResultHandler for DirectoriesConfig {
    async fn on_call(&self, _ctx: FunctionCallContext, call: &FunctionCall) -> FunctionResult {
        let (status, body) = self.respond(&call.args, call.payload.as_deref()).await;
        FunctionResult {
            transaction: call.transaction.clone(),
            status,
            format: "application/json".to_string(),
            expires: 0,
            payload: body.to_string().into_bytes(),
        }
    }
}

impl DirectoriesConfig {
    async fn respond(&self, args: &[String], payload: Option<&[u8]>) -> (u32, Value) {
        let message =
            |status, message: &str| (status, json!({"status": status, "message": message}));
        match args {
            [id, ..] if id != ID => message(404, "dyncfg node: id is not found"),
            [_, command, ..] => match command.as_str() {
                "get" => {
                    let directories = self.files.directories();
                    let directories: Vec<_> = directories
                        .iter()
                        .map(|path| path.to_string_lossy())
                        .collect();
                    (200, json!({ MEMBER: directories }))
                }
                "update" => match parse_directories(payload.unwrap_or_default()) {
                    Ok(directories) => {
                        self.files.set_directories(directories.clone());
                        self.watcher.directories_changed();
                        let are_found = are_found(directories).await;
                        message(
                            200,
                            match are_found {
                                true => "",
                                false => {
                                    "added, but some directories are not found in the filesystem"
                                }
                            },
                        )
                    }
                    Err(err) => message(400, &err),
                },
                _ => message(400, "the command is not handled by this plugin"),
            },
            _ => message(400, "dyncfg node: action is missing from the request"),
        }
    }
}

/// Whether all of these are directories. Those of a remote file system that does not answer are not.
async fn are_found(directories: Vec<PathBuf>) -> bool {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // Not a thread of the runtime: it may never end, and the queries need those.
    let thread = std::thread::Builder::new().spawn(move || {
        let _ = sender.send(directories.iter().all(|path| path.is_dir()));
    });
    thread.is_ok()
        && matches!(
            tokio::time::timeout(CHECK_FOR, receiver).await,
            Ok(Ok(true))
        )
}

fn parse_directories(payload: &[u8]) -> Result<Vec<PathBuf>, String> {
    if payload.is_empty() {
        return Err("empty payload received".to_string());
    }
    let payload: Value =
        serde_json::from_slice(payload).map_err(|_| "cannot parse json payload")?;
    let directories = payload[MEMBER]
        .as_array()
        .ok_or_else(|| format!("member {MEMBER} is not an array"))?;
    if directories.len() > MAX_DIRECTORIES {
        return Err("too many directories configured".to_string());
    }
    let mut paths = Vec::new();
    for directory in directories {
        match directory {
            Value::Null => {}
            Value::String(directory) if directory.is_empty() => {}
            Value::String(directory) => {
                verify_directory(directory)?;
                paths.push(PathBuf::from(directory));
            }
            other => return Err(format!("{other} is not a directory name")),
        }
    }
    if paths.is_empty() {
        return Err("no directories in the payload".to_string());
    }
    Ok(paths)
}

/// Refuses the directories of the system that cannot have journals, and paths that hide them.
fn verify_directory(directory: &str) -> Result<(), String> {
    if directory.len() >= MAX_PATH_BYTES {
        return Err("directory path is too long".to_string());
    }
    if !directory.starts_with('/') {
        return Err("only directories starting with / are accepted".to_string());
    }
    if directory.bytes().all(|byte| byte == b'/') {
        return Err("/ is not acceptable".to_string());
    }
    for part in directory.split('/') {
        if part == "." || part == ".." {
            return Err(format!("directory contains /{part}/"));
        }
    }
    let path = Path::new(directory);
    for refused in ["/dev", "/proc", "/sys", "/etc", "/lib", "/lib32", "/lib64"] {
        if path.starts_with(refused) {
            return Err(format!("directory contains {refused}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_are_verified() {
        let parse = |directories: Value| {
            parse_directories(json!({ MEMBER: directories }).to_string().as_bytes())
        };
        assert_eq!(
            parse(json!(["/var/log/journal", "", null, "/library/x"])).unwrap(),
            [Path::new("/var/log/journal"), Path::new("/library/x")]
        );
        for (directory, message) in [
            ("/", "/ is not acceptable"),
            ("//", "/ is not acceptable"),
            ("var/log", "only directories starting with / are accepted"),
            ("/var/./log", "directory contains /./"),
            ("/var/../etc", "directory contains /../"),
            ("/var/..", "directory contains /../"),
            ("/dev", "directory contains /dev"),
            ("//proc/1", "directory contains /proc"),
            ("/sys/x", "directory contains /sys"),
            ("/etc/x", "directory contains /etc"),
            ("/lib64/x", "directory contains /lib64"),
        ] {
            assert_eq!(
                parse(json!([directory])).unwrap_err(),
                message,
                "{directory}"
            );
        }
        let path = |bytes: usize| format!("/{}", "a".repeat(bytes - 1));
        assert!(parse(json!([path(4095)])).is_ok());
        assert_eq!(
            parse(json!([path(4096)])).unwrap_err(),
            "directory path is too long"
        );
        assert!(parse(json!([])).is_err());
        assert!(parse(json!([5])).is_err());
        assert!(parse(json!(vec!["/a"; 101])).is_err());
        assert!(parse_directories(b"").is_err());
        assert!(parse_directories(b"{").is_err());
        assert!(parse_directories(b"{}").is_err());
    }

    #[tokio::test]
    async fn the_agent_can_read_and_change_the_directories() {
        let directory = tempfile::tempdir().unwrap();
        let files = Arc::new(JournalFiles::new(None));
        files.set_directories(vec![directory.path().to_path_buf()]);
        let config = DirectoriesConfig {
            watcher: crate::watcher::start(Arc::clone(&files)).unwrap(),
            files,
        };
        let call = async |args: &[&str], payload: Option<&[u8]>| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            config.respond(&args, payload).await
        };
        let update = |path: &Path| json!({ MEMBER: [path] }).to_string();

        let missing = directory.path().join("missing");
        let (status, body) = call(&[ID, "update"], Some(update(&missing).as_bytes())).await;
        assert_eq!(status, 200);
        assert_eq!(
            body["message"],
            "added, but some directories are not found in the filesystem"
        );
        assert_eq!(
            call(&[ID, "get"], None).await,
            (200, json!({ MEMBER: [missing] }))
        );
        let found = update(directory.path());
        let (_, body) = call(&[ID, "update"], Some(found.as_bytes())).await;
        assert_eq!(body["message"], "");
        assert_eq!(call(&[ID, "update"], None).await.0, 400);
        assert_eq!(
            call(&[ID, "get"], None).await.1,
            json!({ MEMBER: [directory.path()] })
        );
        assert_eq!(call(&[ID, "restart"], None).await.0, 400);
        assert_eq!(call(&[ID], None).await.0, 400);
        assert_eq!(call(&["other", "get"], None).await.0, 404);
    }
}
