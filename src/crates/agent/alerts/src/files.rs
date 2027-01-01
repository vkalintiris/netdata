// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/files.rs at 5e09cda807.
//! The rule files of the user and of the package.
use netdata_alert_rules::{
    file::{self, File, Group, Rule},
    settings::Override,
};
use netdata_promql_engine::EngineOptions;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf},
};

/// Stands for a file, for the rules that a person made on the dashboard. Rule files have other names.
pub(crate) const DASHBOARD: &str = "dashboard";

/// The rules in use, by the path of their file in the directory.
#[derive(Default)]
pub(crate) struct Files(BTreeMap<String, Loaded>);

#[derive(Clone)]
struct Loaded {
    path: PathBuf,
    /// Unknown for a file of an earlier Agent, and then false.
    is_stock: bool,
    /// The last text without a problem.
    text: String,
    content: File,
}

/// As deep as the Agent looks for its other configuration.
const DEEPEST: usize = 4;
/// All rules of the package together have some hundred KiB.
const LARGEST: u64 = 16 << 20;

/// The path of a file below its directory and as a whole, whether it is of the package, and its text with the content or
/// what is wrong with it.
type FoundFile = (String, PathBuf, bool, Result<(String, File), Vec<String>>);

/// What a look at the directories found. It waits for the disk, [`Files::take`] does not.
pub(crate) struct Found {
    files: Vec<FoundFile>,
    problems: Vec<String>,
    is_complete: bool,
    is_user_complete: bool,
}

impl Found {
    pub(crate) fn read(user: &Path, stock: Option<&Path>, options: EngineOptions) -> Self {
        let (mut found, mut problems) = (BTreeMap::new(), Vec::new());
        let (mut is_complete, mut is_user_complete) = (true, true);
        for directory in stock.into_iter().chain([user]) {
            if let Err((path, error)) = find(directory, directory, 1, &mut found)
                && !(path == directory && error.kind() == io::ErrorKind::NotFound)
            {
                problems.push(format!("cannot read {}: {error}", path.display()));
                is_complete = false;
                is_user_complete = directory != user;
            }
        }
        let files = found.into_iter().map(|(name, path)| {
            let content = read(&path)
                .map_err(|error| vec![error.to_string()])
                .and_then(|bytes| {
                    String::from_utf8(bytes).map_err(|_| vec!["the text is not UTF-8".into()])
                })
                .and_then(|text| {
                    let texts = |problems: Vec<netdata_alert_rules::Problem>| {
                        problems.iter().map(ToString::to_string).collect::<Vec<_>>()
                    };
                    let content = file::parse(&text, options).map_err(texts)?;
                    Ok((text, content))
                });
            let is_stock = !path.starts_with(user);
            (name, path, is_stock, content)
        });
        Self {
            files: files.collect(),
            problems,
            is_complete,
            is_user_complete,
        }
    }
}

impl Files {
    /// The files as an earlier Agent used them, by their names. Before the first [`Files::load`], which needs only those that are
    /// broken now.
    pub(crate) fn restore(files: Vec<(String, String)>, options: EngineOptions) -> Self {
        let read = |(name, text): (String, String)| {
            let content = file::parse(&text, options).ok()?;
            let path = PathBuf::from(&name);
            Some((
                name,
                Loaded {
                    path,
                    is_stock: false,
                    text,
                    content,
                },
            ))
        };
        Self(files.into_iter().filter_map(read).collect())
    }

    pub(crate) fn texts(&self) -> impl Iterator<Item = (&str, &str)> {
        self.of_files()
            .map(|(name, loaded)| (&**name, &*loaded.text))
    }

    fn of_files(&self) -> impl Iterator<Item = (&String, &Loaded)> {
        self.0.iter().filter(|(name, _)| *name != DASHBOARD)
    }

    /// The rules of the files, each with its file, whether that is of the package, and its group.
    pub(crate) fn all_rules(&self) -> impl Iterator<Item = (&Path, bool, &Group, &Rule)> {
        self.of_files().flat_map(|(_, loaded)| {
            let groups = loaded.content.groups.iter();
            let rules = groups.flat_map(|group| group.rules.iter().map(move |rule| (group, rule)));
            rules.map(|(group, rule)| (&*loaded.path, loaded.is_stock, group, rule))
        })
    }

    pub(crate) fn overrides(&self) -> impl Iterator<Item = &Override> {
        self.of_files()
            .flat_map(|(_, loaded)| &loaded.content.overrides)
    }

    pub(crate) fn set_dashboard(&mut self, content: Option<File>) {
        self.0.remove(DASHBOARD);
        self.0.extend(content.map(|content| {
            let loaded = Loaded {
                path: PathBuf::from(DASHBOARD),
                is_stock: false,
                text: String::new(),
                content,
            };
            (DASHBOARD.to_owned(), loaded)
        }));
    }

    /// Takes the files that were read in place of those before. A file of the user hides that of the package with the same path in the directory. One that
    /// cannot be used now stays as it was, and so do all of a directory that cannot be read. The problems tell which.
    pub(crate) fn take(&mut self, found: Found) -> Vec<String> {
        let Found {
            files,
            mut problems,
            is_complete,
            is_user_complete,
        } = found;
        let mut before = std::mem::take(&mut self.0);
        for (name, path, is_stock, content) in files {
            let last = before.remove(&name);
            // The user can have a file here that hides this one and cannot be seen now.
            if is_stock
                && !is_user_complete
                && let Some(last) = last.as_ref().filter(|last| !last.is_stock)
            {
                self.0.insert(name, last.clone());
                continue;
            }
            match content {
                Ok((text, content)) => {
                    let loaded = Loaded {
                        path,
                        is_stock,
                        text,
                        content,
                    };
                    self.0.insert(name, loaded);
                }
                Err(wrong) => {
                    let place = |problem| format!("{}:{problem}", path.display());
                    problems.extend(wrong.into_iter().map(place));
                    if let Some(last) = last {
                        let shown = path.display();
                        problems.push(format!("{shown}: its last correct version is still in use"));
                        let loaded = Loaded {
                            path,
                            is_stock,
                            ..last
                        };
                        self.0.insert(name, loaded);
                    }
                }
            }
        }
        if !is_complete {
            self.0.extend(before);
        }
        problems
    }

    /// The content for the engine: without the rules with a name in `refused`, and those in `off` are switched off, whatever an
    /// override says.
    pub(crate) fn rules(
        &self,
        refused: &BTreeSet<String>,
        off: &BTreeSet<String>,
    ) -> Vec<(String, File)> {
        let content = |(name, loaded): (&String, &Loaded)| {
            let mut content = loaded.content.clone();
            for group in &mut content.groups {
                group.rules.retain(|rule| !refused.contains(&rule.name));
                for rule in &mut group.rules {
                    rule.settings.enabled &= !off.contains(&rule.name);
                }
            }
            let overrides = &mut content.overrides;
            overrides.retain(|change| !off.contains(&change.alert));
            (name.clone(), content)
        };
        self.0.iter().map(content).collect()
    }

    /// All groups, each with its file, in the order of [`Files::rules`].
    pub(crate) fn groups(&self) -> impl Iterator<Item = (&Path, &Group)> {
        self.0.values().flat_map(|loaded| {
            let groups = loaded.content.groups.iter();
            groups.map(|group| (&*loaded.path, group))
        })
    }

    pub(crate) fn path(&self, name: &str) -> Option<&Path> {
        self.0.get(name).map(|loaded| &*loaded.path)
    }

    /// The names of all alerts, each with its file.
    pub(crate) fn alerts(&self) -> impl Iterator<Item = (&str, &Path)> {
        self.0.values().flat_map(|loaded| {
            let groups = loaded.content.groups.iter();
            groups
                .flat_map(|group| &group.rules)
                .map(|rule| (&*rule.name, &*loaded.path))
        })
    }
}

/// The bytes of a regular file, or of one that a link leads to. Anything else can block for ever, or has no end.
fn read(path: &Path) -> io::Result<Vec<u8>> {
    // before it is opened: that alone can block
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    let read = fs::File::open(path)?
        .take(LARGEST + 1)
        .read_to_end(&mut bytes)?;
    if read as u64 > LARGEST {
        let limit = LARGEST >> 20;
        return Err(io::Error::other(format!("larger than {limit} MiB")));
    }
    // without the mark that Notepad of Windows writes
    Ok(nd_files::users_text(&bytes)?.to_vec())
}

/// Adds the rule files below `directory`, by their path below `root`.
fn find(
    root: &Path,
    directory: &Path,
    depth: usize,
    found: &mut BTreeMap<String, PathBuf>,
) -> Result<(), (PathBuf, io::Error)> {
    let failed = |error| (directory.to_owned(), error);
    if depth > DEEPEST {
        return Err(failed(io::Error::other("the directories are too deep")));
    }
    for entry in fs::read_dir(directory).map_err(failed)? {
        let path = crate::system::in_one_form(entry.map_err(failed)?.path());
        if path.is_dir() {
            find(root, &path, depth + 1, found)?;
        } else if path
            .extension()
            .is_some_and(|end| end == "yaml" || end == "yml")
        {
            let name = path.strip_prefix(root).expect("a file below its directory");
            found.insert(name.to_string_lossy().into_owned(), path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Files {
        fn load(
            &mut self,
            user: &Path,
            stock: Option<&Path>,
            options: EngineOptions,
        ) -> Vec<String> {
            self.take(Found::read(user, stock, options))
        }
    }

    struct Directory(PathBuf);

    impl Directory {
        fn new(name: &str) -> Self {
            let name = format!("netdata-alerts-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).expect("a directory");
            Self(path)
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().expect("a directory")).expect("a directory");
            fs::write(path, text).expect("a file");
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    fn rule(name: &str) -> String {
        format!("groups: [{{name: g, rules: [{{alert: {name}, expr: up}}]}}]")
    }

    fn names(files: &Files) -> Vec<&str> {
        files.alerts().map(|(name, _)| name).collect()
    }

    #[test]
    fn a_file_of_the_user_hides_that_of_the_package() {
        let (user, stock) = (Directory::new("user"), Directory::new("stock"));
        stock.write("a.yaml", &rule("stock_a"));
        stock.write("sub/b.yml", &rule("stock_b"));
        stock.write("notes.txt", "none");
        user.write("sub/b.yml", &rule("user_b"));
        user.write("0.yaml", &rule("first"));
        let mut files = Files::default();
        let problems = files.load(&user.0, Some(&stock.0), Default::default());
        assert_eq!(problems, [""; 0]);
        assert_eq!(names(&files), ["first", "stock_a", "user_b"]);
        files.load(&user.0, None, Default::default());
        assert_eq!(names(&files), ["first", "user_b"]);
        let kept = files.rules(&["first".into()].into(), &["user_b".into()].into());
        assert_eq!(kept[0].1.groups[0].rules.len(), 0);
        assert!(!kept[1].1.groups[0].rules[0].settings.enabled);
    }

    #[test]
    fn a_broken_file_stays_as_it_was() {
        let user = Directory::new("broken");
        user.write("a.yaml", &rule("a"));
        user.write("b.yaml", &rule("b"));
        let mut files = Files::default();
        files.load(&user.0, None, Default::default());
        user.write(
            "a.yaml",
            "groups: [{name: g, rules: [{alert: a, expr: 'up +'}]}]",
        );
        user.write("b.yaml", &rule("c"));
        user.write("new.yaml", "groups: 1");
        let problems = files.load(&user.0, None, Default::default());
        assert_eq!(names(&files), ["a", "c"]);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("a.yaml:1:"), "{problems:?}");
        assert!(problems[1].contains("still in use"));
        // After a restart too.
        let texts = files.texts().map(|(name, text)| (name.into(), text.into()));
        let mut files = Files::restore(texts.collect(), Default::default());
        assert_eq!(files.load(&user.0, None, Default::default()).len(), 3);
        assert_eq!(names(&files), ["a", "c"]);
        // One that is deleted is no error.
        fs::remove_file(user.0.join("a.yaml")).expect("a file");
        fs::remove_file(user.0.join("new.yaml")).expect("a file");
        let problems = files.load(&user.0, None, Default::default());
        assert_eq!((names(&files), problems.len()), (vec!["c"], 0));
    }

    #[test]
    fn a_file_may_start_with_the_mark_of_notepad() {
        let user = Directory::new("marked");
        let text = rule("a").replace('\n', "\r\n");
        user.write("a.yaml", &format!("\u{feff}{text}"));
        let mut files = Files::default();
        let problems = files.load(&user.0, None, Default::default());
        assert_eq!(
            (names(&files), problems.len()),
            (vec!["a"], 0),
            "{problems:?}"
        );
    }

    /// The name goes into the command to edit it, and the path into the source that people and programs get.
    #[test]
    fn a_file_has_slashes_on_every_system() {
        let user = Directory::new("below");
        user.write("a/b/c.yaml", &rule("a"));
        let mut files = Files::default();
        files.load(&user.0, None, Default::default());
        let path = files.path("a/b/c.yaml").expect("the file");
        assert!(!path.to_string_lossy().contains('\\'), "{path:?}");
    }

    // links, pipes and devices of Unix
    #[cfg(unix)]
    #[test]
    fn only_regular_files_of_a_sensible_size_are_read() {
        let user = Directory::new("special");
        user.write("a.yaml", &rule("a"));
        user.write("b.text", &rule("b"));
        std::os::unix::fs::symlink("b.text", user.0.join("b.yaml")).expect("a link");
        std::os::unix::fs::symlink("/dev/zero", user.0.join("endless.yaml")).expect("a link");
        // to open it blocks until somebody writes
        let made = std::process::Command::new("mkfifo")
            .arg(user.0.join("pipe.yaml"))
            .status();
        assert!(made.expect("mkfifo").success());
        let large = fs::File::create(user.0.join("large.yaml")).expect("a file");
        large.set_len(LARGEST + 1).expect("a hole");
        let mut files = Files::default();
        let problems = files.load(&user.0, None, Default::default());
        assert_eq!(names(&files), ["a", "b"]);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("endless.yaml:not a regular file"));
        assert!(problems[1].contains("large.yaml:larger than 16 MiB"));
        assert!(problems[2].contains("pipe.yaml:not a regular file"));
    }

    #[test]
    fn a_directory_that_is_not_there_has_no_rules() {
        let mut files = Files::default();
        let problems = files.load(Path::new("/nonexistent/alerts.d"), None, Default::default());
        assert_eq!((names(&files).len(), problems.len()), (0, 0));
    }

    #[test]
    fn a_directory_that_cannot_be_read_deletes_nothing() {
        let user = Directory::new("unreadable");
        user.write("a.yaml", &rule("a"));
        let mut files = Files::default();
        files.load(&user.0, None, Default::default());
        fs::remove_file(user.0.join("a.yaml")).expect("a file");
        user.write("1/2/3/4/5.yaml", &rule("deep"));
        let problems = files.load(&user.0, None, Default::default());
        assert_eq!((names(&files), problems.len()), (vec!["a"], 1));
    }

    #[test]
    fn a_file_of_the_package_does_not_replace_one_that_cannot_be_seen() {
        let (user, stock) = (Directory::new("unseen"), Directory::new("unseen-stock"));
        user.write("sub/a.yaml", &rule("user_a"));
        stock.write("sub/a.yaml", &rule("stock_a"));
        stock.write("b.yaml", &rule("stock_b"));
        let mut files = Files::default();
        files.load(&user.0, Some(&stock.0), Default::default());
        assert_eq!(names(&files), ["stock_b", "user_a"]);
        // A file in place of the directory: an error that also root gets.
        fs::remove_dir_all(&user.0).expect("a directory");
        fs::write(&user.0, "").expect("a file");
        stock.write("b.yaml", &rule("stock_new"));
        let texts = files.texts().map(|(name, text)| (name.into(), text.into()));
        let mut restored = Files::restore(texts.collect(), Default::default());
        for (files, b) in [(&mut files, "stock_new"), (&mut restored, "stock_b")] {
            let problems = files.load(&user.0, Some(&stock.0), Default::default());
            assert_eq!((names(files), problems.len()), (vec![b, "user_a"], 1));
        }
        fs::remove_file(&user.0).expect("a file");
        files.load(&user.0, Some(&stock.0), Default::default());
        assert_eq!(names(&files), ["stock_new", "stock_a"]);
    }
}
