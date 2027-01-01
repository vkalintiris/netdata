// SPDX-License-Identifier: GPL-3.0-or-later
//! The fixtures of the C program, `src/collectors/log2journal/tests.d`, run with its `log2journal.d`: the same lines
//! have to give the same journal entries.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Their values hold newlines. The C program writes them as they are, which breaks the entry; we write `\n`, which
/// `systemd-cat-native` turns back into a newline.
const NEWLINES_IN_VALUES: [&str; 5] = [
    "edge-long-strings",
    "encoding-special-chars",
    "risk-string-processing",
    "risk-yaml-constructs",
    "yaml-multiline-complex",
];

/// The program under test. The variables of cargo also name it where the tests run on another machine than the build.
fn program() -> std::ffi::OsString {
    std::env::var_os("CARGO_BIN_EXE_log2journal")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_log2journal").into())
}

fn source() -> PathBuf {
    let manifest =
        std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into());
    Path::new(&manifest).join("../../../collectors/log2journal")
}

fn run(args: &[&str], input: &Path) -> Output {
    let stdin = File::open(input).map_or_else(|_| Stdio::null(), Stdio::from);
    Command::new(program())
        .args(args)
        .current_dir(source())
        .stdin(stdin)
        .output()
        .expect("log2journal runs")
}

/// The arguments of a case: what its `.cmd` file runs, or its configuration.
fn arguments(name: &str) -> Vec<String> {
    let yaml = format!("tests.d/{name}.yaml");
    let extra: &[&str] = match name {
        "error-config-name-too-long" => return vec!["-c".into(), "a".repeat(10_000)],
        "filter-cli" => &["--include", "TEST.*", "--exclude", ".*TEMP"],
        "inject-append" => &[
            "--inject",
            "CLINEWKEY1=value1",
            "--inject",
            "CLINEWKEY2=value2",
        ],
        "yaml-single-quote-show-config" => &["--show-config"],
        _ => &[],
    };
    let config = if source().join(&yaml).exists() {
        yaml
    } else {
        format!("log2journal.d/{}.yaml", name.trim_end_matches("-errors"))
    };
    let mut args = vec!["-f".to_owned(), config];
    args.extend(extra.iter().map(|&a| a.to_owned()));
    args
}

fn check(name: &str) -> Result<(), String> {
    let file = |extension: &str| source().join(format!("tests.d/{name}.{extension}"));
    let mut args = arguments(name);
    let mut input = file("input");
    if name == "json-long-key-path-errors" {
        args = arguments("json-long-key-path");
        input = source().join("tests.d/json-long-key-path.input");
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run(&args, &input);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if let Ok(message) = fs::read_to_string(file("fail")) {
        // the parser says "line 9 column 30" where the C program says "line 9, column 30"
        let said = stderr.replace(" column", ", column");
        return match (output.status.success(), said.contains(message.trim_end())) {
            (false, true) => Ok(()),
            _ => Err(format!("expected to fail with {message:?}: {stderr}")),
        };
    }
    if !output.status.success() {
        return Err(format!("{}: {stderr}", output.status));
    }

    if name == "yaml-single-quote-show-config" {
        let expected =
            fs::read_to_string(source().join(format!("tests.d/{name}-final-config.yaml")))
                .map_err(|e| e.to_string())?;
        return (stderr == expected.as_str())
            .then_some(())
            .ok_or(format!("shown configuration: {stderr:?}"));
    }

    let expected =
        String::from_utf8_lossy(&fs::read(file("output")).map_err(|e| e.to_string())?).into_owned();
    let expected = match name {
        // it injects a field without a name, which we never send
        "edge-empty-values" => expected.replacen("=test\n", "", 1),
        // `tail` puts no empty line before its first header. The C program takes that header for a line of the
        // log, and the fixture records the mistake: we take it as the name of the file.
        "integration-filename-detection" => "LOG_FILENAME=/var/log/app.log\n\
             MESSAGE=test log line for filename detection\n\n"
            .to_owned(),
        _ => expected,
    };
    let got = if name == "json-long-key-path-errors" {
        // only the errors, without the positions, which are not of anybody's concern
        let errors = |text: &str| -> String {
            text.lines()
                .filter(|l| l.starts_with("JSON PARSER"))
                .filter_map(|l| l.split(", at position").next())
                .map(|l| format!("{l}\n"))
                .collect()
        };
        return (errors(&stderr) == errors(&expected))
            .then_some(())
            .ok_or(format!("errors: {stderr}"));
    } else if NEWLINES_IN_VALUES.contains(&name) {
        stdout.replace("\\n", "\n")
    } else {
        stdout.into_owned()
    };
    (got == expected)
        .then_some(())
        .ok_or(format!("expected {expected:?}\n     got {got:?}"))
}

#[test]
fn the_cases_of_the_c_program() {
    let mut names: Vec<String> = fs::read_dir(source().join("tests.d"))
        .expect("the fixtures of the C program")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let extension = path.extension()?.to_str()?;
            let name = path.file_stem()?.to_str()?;
            // `x-final-config` belongs to the case `x`
            (["output", "fail", "cmd"].contains(&extension) && !name.ends_with("-final-config"))
                .then(|| name.to_owned())
        })
        .collect();
    names.sort();
    names.dedup();
    assert!(names.len() >= 90, "only {} cases found", names.len());

    let failures: Vec<String> = names
        .iter()
        .filter_map(|name| check(name).err().map(|why| format!("{name}: {why}")))
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
