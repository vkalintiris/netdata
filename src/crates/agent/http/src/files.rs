//! The dashboard files, and the redirect that adds a trailing slash.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use nd_files::Links;

use crate::acl::Acl;
use crate::protocol::{ContentType, html_escape};
use crate::request::Request;
use crate::response::Response;
use crate::system::{is_busy, may_name, stays_inside};

const PATH_MAX: usize = 4096;

/// The web directory of the agent.
#[derive(Debug, Clone)]
pub struct StaticFiles {
    pub(crate) web_dir: PathBuf,
}

/// What the path of the request says about the wanted file.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PathHints {
    /// The dashboard version of a `/vN/` prefix.
    pub(crate) version: Option<u8>,
    pub(crate) trailing_slash: bool,
    pub(crate) extension: bool,
}

impl PathHints {
    pub fn of(path: &str) -> Self {
        let path = path.split('?').next().unwrap_or_default();
        let trailing_slash = path.is_empty() || path.ends_with('/');
        // the first byte is not looked at
        let name = path.get(1..).unwrap_or_default();
        let extension = name.rsplit('/').next().is_some_and(|n| n.contains('.'));
        Self {
            version: None,
            trailing_slash,
            extension,
        }
    }
}

/// Redirects to the last component of the URL as received, with a slash.
pub(crate) fn redirect_to_slash(req: &Request, resp: &mut Response) {
    const SCRIPT: &str = "window.location.href = window.location.origin + \
        window.location.pathname + '/' + window.location.search + window.location.hash";
    let url = &req.url_as_received;
    let query = match url.iter().position(|&c| c == b'?') {
        Some(q) if q > 0 => q,
        _ => url.len(),
    };
    let mut start = query.saturating_sub(1);
    while start > 0 && url[start] != b'/' {
        start -= 1;
    }
    if url.get(start) == Some(&b'/') {
        start += 1;
    }
    if start >= query {
        resp.text(400, "Cannot redirect this path to a trailing slash.");
        return;
    }
    // the target of a parsed request holds no CR or LF
    resp.headers.push_str(&format!(
        "Location: ./{}/{}\r\n",
        String::from_utf8_lossy(&url[start..query]),
        String::from_utf8_lossy(&url[query..])
    ));
    resp.html(
        301,
        format!(
            "<!DOCTYPE html><html><body onload=\"{SCRIPT}\">Redirecting. In case your browser \
             does not support redirection, please click <a onclick=\"{SCRIPT}\">here</a>.</body></html>"
        ),
    );
}

impl StaticFiles {
    pub fn new(web_dir: impl Into<PathBuf>) -> Self {
        Self {
            web_dir: web_dir.into(),
        }
    }

    fn path(&self, parts: &[&str]) -> String {
        let mut path = self.web_dir.to_string_lossy().into_owned();
        for part in parts {
            path.push('/');
            path.push_str(part);
        }
        truncate(&mut path, PATH_MAX - 1);
        path
    }

    /// The file for `name`, whether it is a directory index, and the updated trailing slash hint.
    fn find(&self, name: &str, hints: &mut PathHints) -> Option<(String, std::fs::Metadata, bool)> {
        if !may_name(name) {
            return None;
        }
        let version = hints.version.map(|v| format!("v{v}"));
        let (mut path, fallback) = match &version {
            Some(v) if hints.extension => (self.path(&[v, name]), Some(self.path(&[name]))),
            None if hints.extension => (self.path(&[name]), None),
            Some(v) if !name.is_empty() => (self.path(&[name]), Some(self.path(&[v]))),
            Some(v) => (self.path(&[v]), None),
            None => (self.path(&[name]), Some(self.path(&[]))),
        };
        let mut meta = std::fs::metadata(&path);
        if meta.is_err() {
            path = fallback?;
            // falling back to an index keeps the URL as it is
            hints.trailing_slash |= !hints.extension && !name.is_empty();
            meta = std::fs::metadata(&path);
        }
        let mut meta = meta.ok()?;
        let is_dir = meta.is_dir();
        if is_dir {
            if path.len() > PATH_MAX - 11 {
                return None;
            }
            path.push_str("/index.html");
            meta = std::fs::metadata(&path).ok()?;
        }
        stays_inside(&self.web_dir, &path).then_some((path, meta, is_dir))
    }

    /// `web_server_static_file()`. `name` is the decoded path, version prefix removed.
    pub(crate) fn serve(
        &self,
        name: &str,
        mut hints: PathHints,
        req: &Request,
        resp: &mut Response,
    ) {
        if !req.acl.contains(Acl::DASHBOARD) {
            resp.denied_by_acl();
            return;
        }
        let name = name.trim_start_matches('/');
        let allowed = |c: u8| c.is_ascii_alphanumeric() || b"/.-_".contains(&c);
        if !name.bytes().all(allowed) {
            let message = format!(
                "Filename contains invalid characters: {}",
                html_escape(name)
            );
            resp.html(400, message);
            return;
        }
        if name.contains("..") {
            let message = format!(
                "Relative filenames are not supported: {}",
                html_escape(name)
            );
            resp.html(400, message);
            return;
        }
        let Some((path, meta, is_dir)) = self.find(name, &mut hints) else {
            let message = format!(
                "File does not exist, or is not accessible: {}",
                html_escape(name)
            );
            resp.html(404, message);
            return;
        };
        if is_dir && !hints.trailing_slash {
            redirect_to_slash(req, resp);
            return;
        }
        if !req.room().grow(meta.len() as usize) {
            // the server answers
            return;
        }
        match read_regular(&path, &meta) {
            Ok((body, modified)) => {
                resp.body = body;
                resp.content_type = ContentType::for_filename(&path);
                resp.date = modified;
                resp.expires = nd_base::now_s() + 86_400;
                resp.cacheable = true;
                resp.code = 200;
            }
            Err(e) if is_busy(&e) => {
                tracing::error!("file '{path}' is busy");
                resp.headers.push_str(&format!("Location: /{name}\r\n"));
                let message = format!(
                    "File is currently busy, please try again later: {}",
                    html_escape(name)
                );
                resp.html(307, message);
            }
            Err(e) => {
                tracing::error!("cannot open file '{path}': {e}");
                resp.html(404, format!("Cannot open file: {}", html_escape(name)));
            }
        }
    }
}

fn truncate(s: &mut String, mut max: usize) {
    if s.len() > max {
        while !s.is_char_boundary(max) {
            max -= 1;
        }
        s.truncate(max);
    }
}

/// The contents and modification time of a regular file. Special files are never opened.
fn read_regular(path: &str, meta: &std::fs::Metadata) -> std::io::Result<(Vec<u8>, i64)> {
    let invalid = || std::io::Error::new(ErrorKind::InvalidInput, "not a regular file");
    if !meta.is_file() {
        return Err(invalid());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    let mut file: File = nd_files::open_regular(Path::new(path), &options, Links::Followed)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid());
    }
    let size = meta.len();
    if size > u64::from(u32::MAX - 2) {
        return Err(ErrorKind::FileTooLarge.into());
    }
    let mut body = vec![0; size as usize];
    file.read_exact(&mut body)?;
    let modified = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    Ok((body, modified))
}
