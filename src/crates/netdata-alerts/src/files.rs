// SPDX-License-Identifier: GPL-3.0-or-later
//! The rule files of the user and of the package.
use netdata_alert_rules::file::{self, File, Group};
use netdata_promql_engine::EngineOptions;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

/// The rules in use, by the path of their file in the directory.
#[derive(Default)]
pub(crate) struct Files(BTreeMap<String, Loaded>);

struct Loaded {
    path: PathBuf,
    /// The last text without a problem.
    text: String,
    content: File,
}

/// As deep as the Agent looks for its other configuration.
const DEEPEST: usize = 4;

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
                    text,
                    content,
                },
            ))
        };
        Self(files.into_iter().filter_map(read).collect())
    }

    pub(crate) fn texts(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, loaded)| (&**name, &*loaded.text))
    }

    /// Reads all files again. A file of the user hides that of the package with the same path in the directory. One that
    /// cannot be used now stays as it was, and so do all of a directory that cannot be read. The problems tell which.
    pub(crate) fn load(
        &mut self,
        user: &Path,
        stock: Option<&Path>,
        options: EngineOptions,
    ) -> Vec<String> {
        let (mut found, mut problems) = (BTreeMap::new(), Vec::new());
        let mut is_complete = true;
        for directory in stock.into_iter().chain([user]) {
            if let Err((path, error)) = find(directory, directory, 1, &mut found)
                && !(path == directory && error.kind() == io::ErrorKind::NotFound)
            {
                problems.push(format!("cannot read {}: {error}", path.display()));
                is_complete = false;
            }
        }
        let mut before = std::mem::take(&mut self.0);
        for (name, path) in found {
            let content = fs::read(&path)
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
            let last = before.remove(&name);
            match content {
                Ok((text, content)) => {
                    let loaded = Loaded {
                        path,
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
                        self.0.insert(name, Loaded { path, ..last });
                    }
                }
            }
        }
        if !is_complete {
            self.0.extend(before);
        }
        problems
    }

    /// The content without the rules that `is_refused` names, for the engine.
    pub(crate) fn rules(&self, is_refused: impl Fn(&str) -> bool) -> Vec<(String, File)> {
        let content = |(name, loaded): (&String, &Loaded)| {
            let mut content = loaded.content.clone();
            for group in &mut content.groups {
                group.rules.retain(|rule| !is_refused(&rule.name));
            }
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
        let path = entry.map_err(failed)?.path();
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
        let kept = files.rules(|name| name == "first");
        assert_eq!(kept[0].1.groups[0].rules.len(), 0);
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
}
