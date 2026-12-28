// SPDX-License-Identifier: GPL-3.0-or-later
//! Rust in the Agent calls C in one place: `src/sys` of this crate. This test finds the declarations elsewhere.
use std::{collections::BTreeSet, fs, path::Path};

/// The files of other crates that still declare functions of C, and how many. They move here: the list MUST NOT grow.
const LEFT: &[(&str, usize)] = &[
    ("netdata-alerts/src/db.rs", 1),
    ("netdata-alerts/src/interface.rs", 4),
    ("netdata-health/src/interface.rs", 64),
    ("netdata-health/src/messages.rs", 1),
    ("netdata-health/src/scripts.rs", 4),
    ("netdata-health/src/trace.rs", 1),
];

/// The lines of one table of a `Cargo.toml`.
fn table<'a>(manifest: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let header = format!("[{name}]");
    manifest
        .lines()
        .skip_while(move |line| *line != header)
        .skip(1)
        .take_while(|line| !line.starts_with('['))
}

/// The directories of the crates that are linked into the Agent.
fn linked(crates: &Path) -> BTreeSet<String> {
    let read = |path: &Path| fs::read_to_string(path).expect("a manifest");
    let workspace = read(&crates.join("Cargo.toml"));
    let directory = |name: &str| {
        let start = format!("{name} = {{ path = \"");
        let line =
            table(&workspace, "workspace.dependencies").find_map(|line| line.strip_prefix(&*start));
        line.and_then(|rest| rest.split('"').next())
            .map(str::to_owned)
    };

    let mut found = BTreeSet::new();
    let mut left = vec!["netdata-rust".to_owned()];
    while let Some(next) = left.pop() {
        let manifest = read(&crates.join(&next).join("Cargo.toml"));
        let names =
            table(&manifest, "dependencies").filter_map(|line| line.split([' ', '.']).next());
        left.extend(names.filter_map(directory));
        found.insert(next);
    }
    found
}

fn count_declarations(text: &str) -> usize {
    let blocks = text.split("extern \"C\" {").skip(1);
    let functions = blocks.map(|block| {
        let end = block
            .find("\n}")
            .unwrap_or(block.len())
            .min(block.find("\n    }").unwrap_or(block.len()));
        block[..end].lines().filter(|line| {
            let line = line.trim_start();
            line.starts_with("fn ")
                || line.starts_with("pub fn ")
                || line.starts_with("safe fn ")
                || line.starts_with("static ")
        })
    });
    functions.map(Iterator::count).sum()
}

fn search(crates: &Path, directory: &Path, found: &mut Vec<(String, usize)>) {
    for entry in fs::read_dir(directory).expect("the source of a crate") {
        let path = entry.expect("a file").path();
        if path.is_dir() {
            search(crates, &path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let count = count_declarations(&fs::read_to_string(&path).expect("a file"));
            if count > 0 {
                let name = path.strip_prefix(crates).expect("a file of a crate");
                found.push((name.to_str().expect("a plain name").to_owned(), count));
            }
        }
    }
}

#[test]
fn only_this_crate_declares_functions_of_c() {
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = own.parent().expect("the workspace");
    let linked = linked(crates);
    assert!(
        linked.contains("netdata-agent") && linked.contains("netdata-health"),
        "{linked:?}"
    );

    let mut found = Vec::new();
    for name in linked.iter().filter(|name| *name != "netdata-agent") {
        search(crates, &crates.join(name).join("src"), &mut found);
    }
    found.sort();
    let left: Vec<_> = LEFT
        .iter()
        .map(|(file, count)| ((*file).to_owned(), *count))
        .collect();
    assert_eq!(
        found, left,
        "declare functions of C in src/sys of netdata-agent, see its AGENTS.md"
    );
}
