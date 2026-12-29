// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the alert files of the user and of the package. Paths are bytes, as the configuration shows them.

use std::borrow::Cow;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::Path;

/// Directories below the first ones.
const DEEPEST: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    File {
        path: Vec<u8>,
        is_stock: bool,
    },
    /// A message for the log.
    Problem(Vec<u8>),
}

/// The files in the order in which they are read: those of the user first, by name. A file of the user takes
/// the place of the one of the package with the same path in its directory.
pub fn find(user: &[u8], stock: Option<&[u8]>) -> Vec<Found> {
    let mut found = Vec::new();
    let user = without_end(user);
    walk(user, stock.map_or(user, without_end), 0, &mut found);
    found
}

pub fn read(path: &[u8]) -> io::Result<Vec<u8>> {
    fs::read(as_path(path))
}

/// `None` for a longer file, which may have no end at all.
pub fn read_short(path: &[u8], longest: usize) -> io::Result<Option<Vec<u8>>> {
    let mut text = Vec::new();
    let file = fs::File::open(as_path(path))?;
    file.take(longest as u64 + 1).read_to_end(&mut text)?;
    Ok((text.len() <= longest).then_some(text))
}

/// What the operating system says about an error, without its number.
pub fn reason(error: &io::Error) -> String {
    let text = error.to_string();
    let end = text.rfind(" (os error ").unwrap_or(text.len());
    text[..end].to_owned()
}

pub fn exists(path: &[u8]) -> bool {
    !matches!(fs::metadata(as_path(path)), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

/// Replaces the file at once, so that a crash leaves the old one or the new one. A link stays, and the file behind it is
/// replaced. In a directory where no file can be made, it is written in its place.
pub fn write(path: &[u8], text: &[u8]) -> io::Result<()> {
    let path = as_path(path);
    let path = fs::canonicalize(&path).unwrap_or_else(|_| path.into_owned());
    let mut new = path.clone().into_os_string();
    new.push(".new");
    let allowed = fs::metadata(&path).ok().map(|old| old.permissions());
    let replaced = write_all(new.as_ref(), text, allowed).and_then(|()| fs::rename(&new, &path));
    replaced.or_else(|_| {
        _ = fs::remove_file(&new);
        fs::write(&path, text)
    })
}

fn write_all(path: &Path, text: &[u8], allowed: Option<fs::Permissions>) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    if let Some(allowed) = allowed {
        file.set_permissions(allowed)?;
    }
    file.write_all(text)?;
    file.sync_all()
}

fn walk(user: &[u8], stock: &[u8], depth: usize, found: &mut Vec<Found>) {
    let names = names_in(user, "user-config", found);
    for name in names {
        let path = join(user, &name);
        if as_path(&path).is_dir() {
            enter(user, stock, &name, depth, found);
        } else if is_alert_file(&path, &name) {
            found.push(Found::File {
                path,
                is_stock: false,
            });
        }
    }

    let names = names_in(stock, "stock config", found);
    if user == stock {
        return;
    }
    for name in names {
        let (path, of_user) = (join(stock, &name), join(user, &name));
        if as_path(&path).is_dir() {
            if !as_path(&of_user).is_dir() {
                enter(user, stock, &name, depth, found);
            }
        } else if is_alert_file(&path, &name) && !as_path(&of_user).is_file() {
            found.push(Found::File {
                path,
                is_stock: true,
            });
        }
    }
}

fn enter(user: &[u8], stock: &[u8], name: &[u8], depth: usize, found: &mut Vec<Found>) {
    if depth == DEEPEST {
        let text = [
            b"CONFIG: Max directory depth reached while reading user path '",
            user,
            b"', stock path '",
            stock,
            b"', subpath '",
            name,
            b"'",
        ];
        found.push(Found::Problem(text.concat()));
        return;
    }
    walk(&join(user, name), &join(stock, name), depth + 1, found);
}

fn names_in(directory: &[u8], kind: &str, found: &mut Vec<Found>) -> Vec<Vec<u8>> {
    let Ok(entries) = fs::read_dir(as_path(directory)) else {
        let text = [
            b"CONFIG cannot open ",
            kind.as_bytes(),
            b" directory '",
            directory,
            b"'.",
        ];
        found.push(Found::Problem(text.concat()));
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .map_while(Result::ok)
        .map(|entry| entry.file_name().as_encoded_bytes().to_vec())
        .collect();
    // The order of the file system is another one on each machine, and it decides which rule of a name is the first.
    names.sort_unstable();
    names
}

fn is_alert_file(path: &[u8], name: &[u8]) -> bool {
    name.len() > 5 && name.ends_with(b".conf") && as_path(path).is_file()
}

fn join(directory: &[u8], name: &[u8]) -> Vec<u8> {
    let slash: &[u8] = if directory == b"/" { b"" } else { b"/" };
    [directory, slash, name].concat()
}

/// Without the slashes at the end.
fn without_end(mut path: &[u8]) -> &[u8] {
    while let [start @ .., _, b'/'] = path {
        path = &path[..=start.len()];
    }
    path
}

#[cfg(unix)]
#[must_use]
pub fn as_path(path: &[u8]) -> Cow<'_, Path> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    Cow::Borrowed(Path::new(OsStr::from_bytes(path)))
}

#[cfg(not(unix))]
#[must_use]
pub fn as_path(path: &[u8]) -> Cow<'_, Path> {
    Cow::Owned(String::from_utf8_lossy(path).into_owned().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Directory(PathBuf);

    impl Directory {
        fn new(name: &str, files: &[&str]) -> Self {
            let name = format!("health-files-{}-{name}", std::process::id());
            let directory = Self(std::env::temp_dir().join(name));
            for file in files {
                let path = directory.0.join(file);
                fs::create_dir_all(path.parent().expect("a directory")).expect("a directory");
                fs::write(path, "").expect("a file");
            }
            directory
        }

        fn find(&self, user: &str, stock: Option<&str>) -> Vec<String> {
            let path = |name| [self.0.as_os_str().as_encoded_bytes(), b"/", name].concat();
            let stock = stock.map(|stock| path(stock.as_bytes()));
            let found = find(&path(user.as_bytes()), stock.as_deref());
            found
                .iter()
                .map(|found| {
                    let (start, text) = match found {
                        Found::File { path, is_stock } => {
                            (if *is_stock { "stock " } else { "user " }, path)
                        }
                        Found::Problem(text) => ("", text),
                    };
                    let root = format!("{}/", self.0.display());
                    start.to_owned() + &String::from_utf8_lossy(text).replace(&root, "")
                })
                .collect()
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_file_of_the_user_takes_the_place_of_the_same_stock_file() {
        let files = [
            "u/a.conf",
            "u/x/b.conf",
            "u/.conf",
            "u/c.txt",
            "s/a.conf",
            "s/b.conf",
            "s/x/b.conf",
            "s/x/c.conf",
        ];
        let directory = Directory::new("same", &files);
        assert_eq!(
            directory.find("u//", Some("s/")),
            [
                "user u/a.conf",
                "user u/x/b.conf",
                "stock s/x/c.conf",
                "stock s/b.conf"
            ]
        );
        assert_eq!(
            directory.find("u", None),
            ["user u/a.conf", "user u/x/b.conf"]
        );
    }

    #[test]
    fn the_files_of_a_directory_come_by_name() {
        let directory =
            Directory::new("order", &["u/c.conf", "u/B.conf", "u/a.conf", "u/b/z.conf"]);
        assert_eq!(
            directory.find("u", None),
            [
                "user u/B.conf",
                "user u/a.conf",
                "user u/b/z.conf",
                "user u/c.conf"
            ]
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_file_is_replaced_at_once_and_a_link_stays() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = Directory::new("write", &["a/file", "b/other"]);
        let (file, link) = (directory.0.join("a/file"), directory.0.join("b/link"));
        std::os::unix::fs::symlink(&file, &link).expect("a link");
        let open = fs::File::open(&file).expect("the old file");
        let mode = || fs::metadata(&file).expect("the file").permissions().mode() & 0o777;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).expect("the permissions");
        for text in ["one", "two"] {
            write(link.as_os_str().as_encoded_bytes(), text.as_bytes()).expect("written");
            assert_eq!(fs::read_to_string(&file).expect("the file"), text);
        }
        assert!(link.is_symlink());
        assert_eq!(mode(), 0o640);
        assert_eq!(io::read_to_string(open).expect("the old file"), "");
        assert_eq!(
            fs::read_dir(directory.0.join("a"))
                .expect("the directory")
                .count(),
            1
        );
    }

    #[test]
    fn a_stock_directory_that_the_user_does_not_have_is_read() {
        let directory = Directory::new("stock", &["u/a.conf", "s/y/a.conf"]);
        assert_eq!(
            directory.find("u", Some("s")),
            [
                "user u/a.conf",
                "CONFIG cannot open user-config directory 'u/y'.",
                "stock s/y/a.conf"
            ]
        );
    }

    #[test]
    fn a_directory_that_is_missing_or_too_deep_is_told() {
        let directory = Directory::new("deep", &["u/1/2/3/a.conf", "u/1/2/3/4/b.conf"]);
        assert_eq!(
            directory.find("u", None),
            [
                "CONFIG: Max directory depth reached while reading user path 'u/1/2/3', stock path 'u/1/2/3', subpath '4'",
                "user u/1/2/3/a.conf"
            ]
        );
        assert_eq!(
            directory.find("none", None),
            [
                "CONFIG cannot open user-config directory 'none'.",
                "CONFIG cannot open stock config directory 'none'."
            ]
        );
    }
}
