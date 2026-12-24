// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line.

use crate::commands::{Accept, Commands, Failure, USAGE};
use crate::files::{self, Places};
use crate::installation::Installation;
use crate::migrate::systemd::{self, Unit};
use crate::migrate::{migrate, migrate_unattended};
use crate::package::Package;
use crate::run;
use crate::setup::account;
use crate::state::take_over_files;
use nd_release::Version;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const HELP: &str = "\
Installs, updates and runs the Netdata Agent.

usage: nd-manager COMMAND

  status [--json]                What runs, what is installed, and whether something needs attention
  check                          Looks for a newer release, and installs nothing
  update [--from PATH]           Installs the newest release
      --accept-major             ... also if it is a new major version
      --accept-held              ... also if this system left it before
  rollback [VERSION] [--from PATH]
                                 Returns to the release before, or to VERSION
  add NAME... [--from PATH]      Installs more components of the active release
  remove NAME... [--from PATH]   Removes components
  verify                         Finds files of the active release that were changed
  repair [--from PATH]           Makes a damaged installation usable again, and brings changed files back
  migrate                        Takes over an installation of the packages before version 3, or the static one in
                                 /opt/netdata. The package starts this by itself

  run [--user NAME] [ARGUMENT OF THE AGENT]...
                                 The service: runs the active release, as this user or that of the configuration
  --release DIR [--user NAME] [ARGUMENT OF THE AGENT]...
                                 Runs the release in DIR, without updates

Releases are downloaded, unless PATH is a copy of one: an OCI layout, as a directory or a tar file. The service updates by
itself. In /etc/netdata-manager/config.yaml, 'updates: false' forbids it. With 'updates: package', the service and all
commands stay with the release that has the version of the 'netdata' package.

Exit codes:
  0  Done, or there was nothing to do
  1  It failed, or 'verify' found changes
  2  The command line is wrong
  3  A rule forbids it. The message says which one, and what to do
  4  The new release failed, and the one before is active again
  5  The new release is active, but its Agent does not answer, or not yet
  6  Another process is changing the installation: try again later
'run' and '--release' end with the exit code of the Agent, or 128 and the number of the signal that ended it.
";

/// Next to the configuration, in a container image: it has one release, and no store.
const IMAGE: &str = "image";

const NOT_IN_AN_IMAGE: &str = "\
this is a container image, and it always runs the release that it was built with. To get another version or other components, \
create the container again from another image, such as after 'docker pull'. Volumes keep the metrics and the configuration";

#[derive(Debug, PartialEq)]
enum Command {
    Help,
    /// Only for the entry point of a container image.
    TakeOverFiles {
        user: String,
        /// Whose files are taken over too, besides those of root.
        former: Option<String>,
    },
    /// Only for the unit of the package: what a sandbox keeps the service from.
    Settle,
    /// Only for the updater of a system without packages: whether Netdata signed a file.
    VerifyFile {
        file: PathBuf,
        signature: PathBuf,
    },
    Check,
    Status {
        json: bool,
    },
    Update {
        from: Option<PathBuf>,
        accept: Accept,
        /// Only for the service: whatever needs an answer is left alone.
        unattended: bool,
    },
    Rollback {
        version: Option<Version>,
        from: Option<PathBuf>,
    },
    Add {
        names: Vec<String>,
        from: Option<PathBuf>,
    },
    Remove {
        names: Vec<String>,
        from: Option<PathBuf>,
    },
    Verify,
    Repair {
        from: Option<PathBuf>,
    },
    Migrate {
        /// Only for the unit of the package: it tries again until nothing is left to do.
        unattended: bool,
    },
    Run {
        user: Option<String>,
        agent: Vec<String>,
    },
}

/// Runs one command. Returns the exit code.
pub fn main(package: Result<Package, String>, args: impl Iterator<Item = String>) -> i32 {
    match parse(args).and_then(|command| execute(package, command)) {
        Ok(code) => code,
        Err(failure) => {
            crate::log(&failure.message);
            failure.code
        }
    }
}

fn execute(package: Result<Package, String>, command: Command) -> Result<i32, Failure> {
    if command == Command::Help {
        use std::io::Write;
        let _ = std::io::stdout().write_all(HELP.as_bytes());
        return Ok(0);
    }
    if let Command::TakeOverFiles { user, former } = &command {
        let (user, _) = account(user).map_err(Failure::failed)?;
        let former = former.as_deref().map(account).transpose();
        let former = former.map_err(Failure::failed)?;
        take_over_files(&user, former.map(|(former, _)| former.uid));
        return Ok(0);
    }
    let places = Places::of_this_system();
    refuse_in_image(&places)?;
    // Also for an installation from source, whose nd-manager has no package.
    if command == Command::Settle {
        // The unit can name another file for the settings.
        let unit = systemd::systemd_runs().then(Unit::loaded);
        let arguments = unit.and_then(|unit| unit.ok()).map(|unit| unit.arguments());
        let (user, agent) = of_service(arguments.unwrap_or_default());
        // The service says it, and waits until it is solved.
        let _ = run::settle(&places, user.as_deref(), &agent);
        return Ok(0);
    }
    let package = package.map_err(Failure::failed)?;
    if let Command::VerifyFile { file, signature } = &command {
        verify_file(&package, file, signature)?;
        return Ok(0);
    }
    let root = || Commands::as_root(&package, &places);
    match command {
        Command::Help
        | Command::Settle
        | Command::TakeOverFiles { .. }
        | Command::VerifyFile { .. } => {}
        Command::Check => root()?.check()?,
        Command::Status { json } => Commands::new(&package, places).status(json)?,
        Command::Update {
            unattended: true, ..
        } => root()?.update_unattended()?,
        Command::Update { from, accept, .. } => root()?.update(from.as_deref(), accept)?,
        Command::Rollback { version, from } => root()?.rollback(version, from.as_deref())?,
        Command::Add { names, from } => root()?.add(&names, from.as_deref())?,
        Command::Remove { names, from } => root()?.remove(&names, from.as_deref())?,
        Command::Verify => root()?.verify()?,
        Command::Repair { from } => root()?.repair(from.as_deref())?,
        Command::Migrate { unattended: false } => migrate(&root()?)?,
        Command::Migrate { unattended: true } => migrate_unattended(&root()?)?,
        Command::Run { user, agent } => {
            let installation = Installation {
                package: &package,
                places,
            };
            return run::run(installation, run::Options { user, agent }).map_err(Failure::failed);
        }
    }
    Ok(0)
}

/// The user and the arguments of the Agent, from those that the unit gives to this program.
fn of_service(arguments: Vec<String>) -> (Option<String>, Vec<String>) {
    let mut arguments = arguments.into_iter().peekable();
    let mut user = None;
    loop {
        match arguments.peek().map(String::as_str) {
            Some("run") => _ = arguments.next(),
            Some("--release") => _ = arguments.nth(1),
            Some("--user") => user = arguments.nth(1),
            _ => return (user, arguments.collect()),
        }
    }
}

/// With the keys and the rules for releases.
fn verify_file(package: &Package, file: &Path, signature: &Path) -> Result<(), Failure> {
    let read = |path: &Path| {
        let data = files::read(path).map_err(Failure::failed)?;
        data.ok_or_else(|| Failure::failed(format!("{} does not exist", path.display())))
    };
    let signed = package
        .keys
        .verify(&read(file)?, &read(signature)?, SystemTime::now());
    signed
        .map(drop)
        .map_err(|e| Failure::refused(format!("{}: {e}", file.display())))
}

fn refuse_in_image(places: &Places) -> Result<(), Failure> {
    if places.config.join(IMAGE).exists() {
        return Err(Failure::refused(NOT_IN_AN_IMAGE));
    }
    Ok(())
}

fn parse(args: impl Iterator<Item = String>) -> Result<Command, Failure> {
    let usage = |problem: String| Failure::new(USAGE, format!("{problem}: see 'nd-manager help'"));
    let mut args = args.peekable();
    let Some(name) = args.next() else {
        return Err(usage("no command".into()));
    };
    if name == "run" {
        let mut user = None;
        while args.peek().is_some_and(|arg| arg == "--user") {
            args.next();
            let name = args.next();
            user = Some(name.ok_or_else(|| usage("--user needs a name".into()))?);
        }
        return Ok(Command::Run {
            user,
            agent: args.collect(),
        });
    }

    let mut from = None;
    let mut flags = Vec::new();
    let mut names = Vec::new();
    let allowed: &[&str] = match name.as_str() {
        "status" => &["--json"],
        "update" => &["--from", "--accept-major", "--accept-held", "--unattended"],
        "migrate" => &["--unattended"],
        "rollback" | "add" | "remove" | "repair" => &["--from"],
        _ => &[],
    };
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            names.push(arg);
        } else if !allowed.contains(&arg.as_str()) {
            return Err(usage(format!("'{name}' does not know '{arg}'")));
        } else if arg == "--from" {
            let path = args.next().filter(|path| !path.is_empty());
            from = Some(PathBuf::from(
                path.ok_or_else(|| usage("--from needs a path".into()))?,
            ));
        } else {
            flags.push(arg);
        }
    }
    let has = |flag: &str| flags.iter().any(|f| f == flag);
    let most = match name.as_str() {
        "rollback" => 1,
        "take-over-files" | "verify-file" => 2,
        "add" | "remove" => usize::MAX,
        _ => 0,
    };
    if let Some(extra) = names.get(most) {
        return Err(usage(format!("'{name}' does not know '{extra}'")));
    }
    Ok(match name.as_str() {
        "help" | "--help" | "-h" => Command::Help,
        "check" => Command::Check,
        "settle" => Command::Settle,
        "status" => Command::Status {
            json: has("--json"),
        },
        "update" if has("--unattended") && (from.is_some() || flags.len() > 1) => {
            return Err(usage("--unattended allows nothing else".into()));
        }
        "update" => Command::Update {
            from,
            accept: Accept {
                major: has("--accept-major"),
                held: has("--accept-held"),
                ..Accept::default()
            },
            unattended: has("--unattended"),
        },
        "rollback" => {
            let version = names.first().map(|v| v.parse());
            Command::Rollback {
                version: version.transpose().map_err(|e| usage(format!("{e}")))?,
                from,
            }
        }
        "add" | "remove" if names.is_empty() => {
            return Err(usage(format!("'{name}' needs the name of a component")));
        }
        "add" => Command::Add { names, from },
        "remove" => Command::Remove { names, from },
        "verify" => Command::Verify,
        "repair" => Command::Repair { from },
        "take-over-files" => {
            let mut names = names.into_iter();
            Command::TakeOverFiles {
                user: names.next().ok_or_else(|| usage("no user".into()))?,
                former: names.next(),
            }
        }
        "verify-file" => match <[String; 2]>::try_from(names) {
            Ok([file, signature]) => Command::VerifyFile {
                file: file.into(),
                signature: signature.into(),
            },
            Err(_) => return Err(usage("'verify-file' needs a file and its signature".into())),
        },
        "migrate" => Command::Migrate {
            unattended: has("--unattended"),
        },
        _ => return Err(usage(format!("there is no command '{name}'"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Result<Command, String> {
        let args = line.split(' ').filter(|a| !a.is_empty()).map(String::from);
        parse(args).map_err(|failure| {
            assert_eq!(failure.code, USAGE);
            failure.message
        })
    }

    #[test]
    fn commands_are_understood() {
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        for (line, expected) in [
            ("status --json", Command::Status { json: true }),
            (
                "update --accept-major --from /x",
                Command::Update {
                    from: Some("/x".into()),
                    accept: Accept {
                        major: true,
                        ..Accept::default()
                    },
                    unattended: false,
                },
            ),
            (
                "update --unattended",
                Command::Update {
                    from: None,
                    accept: Accept::default(),
                    unattended: true,
                },
            ),
            (
                "rollback",
                Command::Rollback {
                    version: None,
                    from: None,
                },
            ),
            (
                "rollback v2.14.0 --from x.tar",
                Command::Rollback {
                    version: "v2.14.0".parse().ok(),
                    from: Some("x.tar".into()),
                },
            ),
            (
                "add go apps",
                Command::Add {
                    names: names(&["go", "apps"]),
                    from: None,
                },
            ),
            ("migrate", Command::Migrate { unattended: false }),
            ("settle", Command::Settle),
            (
                "verify-file a b",
                Command::VerifyFile {
                    file: "a".into(),
                    signature: "b".into(),
                },
            ),
            (
                "migrate --unattended",
                Command::Migrate { unattended: true },
            ),
            (
                "take-over-files nd",
                Command::TakeOverFiles {
                    user: "nd".into(),
                    former: None,
                },
            ),
            (
                "take-over-files nd old",
                Command::TakeOverFiles {
                    user: "nd".into(),
                    former: Some("old".into()),
                },
            ),
            (
                "run -D",
                Command::Run {
                    user: None,
                    agent: names(&["-D"]),
                },
            ),
            // All that follows is for the Agent, which has a --user of its own.
            (
                "run --user nd -D --user x status",
                Command::Run {
                    user: Some("nd".into()),
                    agent: names(&["-D", "--user", "x", "status"]),
                },
            ),
        ] {
            assert_eq!(parsed(line), Ok(expected), "{line}");
        }
    }

    #[test]
    fn the_unit_names_the_user_and_the_options_of_the_agent() {
        for (line, user, agent) in [
            ("", None, ""),
            ("run -D -c /x", None, "-D -c /x"),
            ("run --user nd -D", Some("nd"), "-D"),
            (
                "--release /opt/nd --user nd -P /p -D",
                Some("nd"),
                "-P /p -D",
            ),
            ("--release / -D --user x", None, "-D --user x"),
            // Of the command of the package, which adds 'run'.
            ("-D run", None, "-D run"),
        ] {
            let words = |line: &str| line.split_whitespace().map(String::from).collect();
            let expected = (user.map(String::from), words(agent));
            assert_eq!(of_service(words(line)), expected, "{line}");
        }
    }

    #[test]
    fn an_image_has_no_store() {
        let config = std::env::temp_dir().join(format!("nd-image-{}", std::process::id()));
        let places = Places {
            config: config.clone(),
            state: "/none".into(),
            run: "/none".into(),
        };
        assert!(refuse_in_image(&places).is_ok());
        std::fs::create_dir(&config).unwrap();
        assert!(refuse_in_image(&places).is_ok());
        std::fs::write(config.join(IMAGE), "").unwrap();
        let failure = refuse_in_image(&places).unwrap_err();
        assert_eq!(failure.code, crate::commands::REFUSED);
        assert!(failure.message.contains("docker pull"));
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn the_help_names_copies() {
        for name in ["update", "rollback", "add", "remove", "repair"] {
            let line = HELP.lines().find(|l| l.starts_with(&format!("  {name} ")));
            assert!(line.unwrap().contains("[--from PATH]"), "{name}");
        }
    }

    #[test]
    fn mistakes_are_named() {
        for (line, problem) in [
            ("", "no command"),
            ("upgrade", "no command 'upgrade'"),
            ("status --yaml", "does not know '--yaml'"),
            ("status now", "does not know 'now'"),
            ("update /x", "does not know '/x'"),
            ("update --from", "needs a path"),
            ("update --unattended --accept-major", "allows nothing else"),
            ("rollback 2.14.0", "is not a version"),
            ("rollback v2.14.0 v2.13.0", "does not know 'v2.13.0'"),
            ("remove --from x", "needs the name"),
            ("migrate --from x", "does not know '--from'"),
            ("verify --accept-major", "does not know '--accept-major'"),
            ("run --user", "needs a name"),
        ] {
            let error = parsed(line).unwrap_err();
            assert!(error.contains(problem), "{line}: {error}");
        }
    }
}
