// SPDX-License-Identifier: GPL-3.0-or-later
//! Paths, and what the name of a file says.

/// The one form of an absolute path: backslashes, a large letter for the drive, no separator at the end and none twice, no
/// `\\?\`. Case is kept otherwise.
pub(crate) fn native(path: &str) -> String {
    let path = path.replace('/', "\\");
    let path = match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned(),
    };
    let (start, rest) = if let Some(share) = path.strip_prefix(r"\\") {
        (r"\\".to_owned(), share)
    } else if let Some((drive, rest)) = path.split_once(r":\") {
        (format!(r"{}:\", drive.to_ascii_uppercase()), rest)
    } else if let Some(rest) = path.strip_prefix('\\') {
        ("\\".to_owned(), rest)
    } else {
        (String::new(), &*path)
    };
    let names: Vec<&str> = rest.split('\\').filter(|name| !name.is_empty()).collect();
    start + &names.join("\\")
}

/// How a file is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Program,
    PowerShell,
    Batch,
}

pub(crate) fn by_extension(name: &str) -> Option<Kind> {
    let (_, extension) = name.rsplit_once('.')?;
    let kind = match extension.to_ascii_lowercase().as_str() {
        "exe" | "com" => Kind::Program,
        "ps1" => Kind::PowerShell,
        "bat" | "cmd" => Kind::Batch,
        _ => return None,
    };
    Some(kind)
}

/// By its extension, else by how it starts. None for a script of Unix, which nothing here can run.
pub(crate) fn kind(name: &str, starts_with: impl FnOnce(&[u8]) -> bool) -> Option<Kind> {
    by_extension(name).or_else(|| {
        let is_script = name.to_ascii_lowercase().ends_with(".sh") || starts_with(b"#!");
        (!is_script).then_some(Kind::Program)
    })
}
