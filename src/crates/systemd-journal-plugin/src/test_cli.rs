//! `--test`: runs one Function request over the journals of a directory, without an Agent.

use crate::function::DEFAULT_TIMEOUT_SECONDS;
use anyhow::{Context, Result, bail};
use journal::netdata::{NetdataFunctionRunOptions, NetdataJournalFunction};
use std::ffi::OsString;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

pub(crate) const FUNCTION_NAME: &str = "systemd-journal";
pub(crate) const USAGE: &str = "usage: systemd-journal.plugin --test systemd-journal --dir <journal-dir> [--timeout <seconds>] < payload.json";
const MAX_REQUEST_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TestCommand {
    directory: PathBuf,
    /// Zero means no limit.
    timeout_seconds: u64,
}

impl TestCommand {
    /// Returns `None` when the arguments do not ask for the test mode.
    pub(crate) fn parse(
        args: impl IntoIterator<Item = OsString>,
    ) -> std::result::Result<Option<Self>, String> {
        let args: Vec<OsString> = args.into_iter().collect();
        if !args
            .iter()
            .filter_map(|arg| arg.to_str())
            .any(|arg| arg == "--test" || arg.starts_with("--test="))
        {
            return Ok(None);
        }

        let (mut function, mut directory, mut timeout) = (None, None, None);
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            // Only the value of `--dir` may be something other than UTF-8, and then as its own
            // argument.
            let (name, inline_value) = match arg.to_str() {
                Some(arg) => match arg.split_once('=') {
                    Some((name, value)) => (name.to_string(), Some(OsString::from(value))),
                    None => (arg.to_string(), None),
                },
                None => return Err(format!("unknown argument '{}'", arg.display())),
            };
            let slot = match name.as_str() {
                "--test" => &mut function,
                "--dir" => &mut directory,
                "--timeout" => &mut timeout,
                _ => return Err(format!("unknown argument '{name}'")),
            };
            let value = inline_value
                .or_else(|| args.next())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("missing value for {name}"))?;
            if slot.replace(value).is_some() {
                return Err(format!("duplicate {name}"));
            }
        }

        let function = function.ok_or("missing value for --test")?;
        if function != FUNCTION_NAME {
            return Err(format!(
                "unsupported test function '{}'",
                function.display()
            ));
        }
        Ok(Some(Self {
            directory: directory.ok_or("missing --dir")?.into(),
            timeout_seconds: match timeout {
                Some(timeout) => parse_seconds(&timeout)?,
                None => u64::from(DEFAULT_TIMEOUT_SECONDS),
            },
        }))
    }
}

fn parse_seconds(value: &OsString) -> std::result::Result<u64, String> {
    value
        .to_str()
        .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| format!("invalid value '{}' for --timeout", value.display()))
}

/// Prints the response. Fails when its status is not a success, after printing it.
pub(crate) fn run(command: &TestCommand) -> Result<()> {
    require_plain_directory(&command.directory)?;
    let request = read_request(std::io::stdin().lock())?;
    let response = NetdataJournalFunction::systemd_journal_plugin_compatible()
        .run_directory_request_bytes_with_options(
            &command.directory,
            &request,
            NetdataFunctionRunOptions::from_timeout_seconds(command.timeout_seconds),
        )?;

    // Standard output alone looks for a line end in every piece of the response.
    let mut stdout = BufWriter::new(std::io::stdout().lock());
    serde_json::to_writer(&mut stdout, &response).context("failed to write the response")?;
    stdout
        .write_all(b"\n")
        .and_then(|()| stdout.flush())
        .context("failed to write the response")?;

    match response.status() {
        200..=299 => Ok(()),
        status => bail!("the function returned status {status}"),
    }
}

fn require_plain_directory(path: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("cannot open directory '{}'", path.display()))?;
    if !metadata.is_dir() {
        bail!("'{}' is not a directory", path.display());
    }
    Ok(())
}

fn read_request(reader: impl Read) -> Result<Vec<u8>> {
    let mut request = Vec::new();
    reader
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut request)
        .context("failed to read the request payload from stdin")?;
    if request.is_empty() {
        bail!("the request payload on stdin is empty");
    }
    if request.len() as u64 > MAX_REQUEST_BYTES {
        bail!("the request payload on stdin is larger than {MAX_REQUEST_BYTES} bytes");
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> std::result::Result<Option<TestCommand>, String> {
        TestCommand::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn accepts_both_argument_forms() {
        let want = TestCommand {
            directory: "/journals".into(),
            timeout_seconds: 5,
        };
        for args in [
            &[
                "--test",
                "systemd-journal",
                "--dir",
                "/journals",
                "--timeout",
                "5",
            ][..],
            &["--timeout=5", "--dir=/journals", "--test=systemd-journal"][..],
        ] {
            assert_eq!(parse(args).unwrap().as_ref(), Some(&want));
        }
        let default = parse(&["--test", "systemd-journal", "--dir", "/journals"]);
        assert_eq!(default.unwrap().unwrap().timeout_seconds, 60);
    }

    #[test]
    fn ignores_command_lines_without_test() {
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(parse(&["1"]), Ok(None));
        assert_eq!(parse(&["debug"]), Ok(None));
    }

    #[test]
    fn rejects_wrong_command_lines() {
        for args in [
            &["--test"][..],
            &["--test="][..],
            &["--test", "other", "--dir", "/journals"][..],
            &["--test", "systemd-journal"][..],
            &["--test", "systemd-journal", "--dir"][..],
            &["--test", "systemd-journal", "--dir", "/a", "--dir", "/b"][..],
            &[
                "--test",
                "systemd-journal",
                "--dir",
                "/a",
                "--timeout",
                "-1",
            ][..],
            &[
                "--test",
                "systemd-journal",
                "--dir",
                "/a",
                "--timeout",
                "1s",
            ][..],
            &["--test", "systemd-journal", "--dir", "/a", "--unknown"][..],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn requires_a_directory_that_is_not_a_symlink() {
        let root = tempfile::tempdir().unwrap();
        let (directory, link, file) = (
            root.path().join("journals"),
            root.path().join("link"),
            root.path().join("file"),
        );
        std::fs::create_dir(&directory).unwrap();
        std::os::unix::fs::symlink(&directory, &link).unwrap();
        std::fs::write(&file, b"").unwrap();
        assert!(require_plain_directory(&directory).is_ok());
        for path in [link, file, root.path().join("missing")] {
            assert!(require_plain_directory(&path).is_err(), "{path:?}");
        }
    }
}
