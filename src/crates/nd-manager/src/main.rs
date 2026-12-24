// SPDX-License-Identifier: GPL-3.0-or-later

//! The main process of the Netdata service on Linux.

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    // The part that reads what a registry sends. It must be all that its process does.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == linux::DOWNLOADER)
    {
        return nd_fetch::child::main();
    }
    std::process::exit(linux::main());
}

#[cfg(target_os = "linux")]
mod linux {
    use nd_manager::cli;
    use nd_manager::launcher::Launcher;
    pub use nd_manager::package::DOWNLOADER;
    use nd_manager::package::Package;
    use nd_manager::proto::Request;
    use nd_manager::service::Service;
    use nd_manager::setup::{become_user, configure, exit_code, is_root, prepare_process};
    use nd_manager::{settings, state};
    use std::collections::BTreeMap;
    use std::os::fd::AsFd;
    use std::path::PathBuf;

    const USAGE: &str = "usage: nd-manager --release DIR [--user NAME] [ARGUMENT OF THE AGENT]...";
    const AGENT: &str = "netdata";

    pub fn main() -> i32 {
        let args = || std::env::args().skip(1);
        // Without a store and its updates: one release, which stays until the service stops.
        let has_command = args().next().is_none_or(|arg| !arg.starts_with("--"));
        if !has_command && args().any(|arg| arg == "--release") {
            return run(args()).unwrap_or_else(|e| {
                nd_manager::log(&e);
                1
            });
        }
        cli::main(Package::this(), args())
    }

    fn run(args: impl Iterator<Item = String>) -> Result<i32, String> {
        let options = Options::parse(args)?;
        let config = configure(&options.release, &options.user)?;
        prepare_process().map_err(|e| e.to_string())?;
        state::prepare(&config.env, &config.netdata);
        let named = settings::directories(&options.agent, &config.netdata);
        state::prepare(&named, &config.netdata);
        let settled = settings::settle(&options.agent, &config.netdata);
        if let Some(lacks) = config.own_user {
            if is_root() {
                become_user(&config.netdata, lacks)?;
            }
            state::check_access(&config.env);
        }
        // Not before, because a user that nd-manager cannot become is the first problem to solve.
        settled?;
        let mut service = Service::from_env(|name| std::env::var_os(name))
            .map_err(|e| format!("cannot reach the service manager: {e}"))?;
        let stdio = [
            std::io::stdin().as_fd().try_clone_to_owned(),
            std::io::stdout().as_fd().try_clone_to_owned(),
            std::io::stderr().as_fd().try_clone_to_owned(),
        ];
        let [Ok(stdin), Ok(stdout), Ok(stderr)] = stdio else {
            return Err("standard input, output and error must be open".into());
        };
        let mut launcher = Launcher::new(config)?;
        if launcher.is_stopped() {
            return Ok(0);
        }
        let request = Request {
            program: AGENT.into(),
            args: options.agent,
            env: BTreeMap::new(),
        };
        let agent = launcher.start(&request, [stdin, stdout, stderr])?;
        let status = launcher
            .run(agent, &mut service)
            .map_err(|e| format!("cannot watch the Agent: {e}"))?;
        Ok(exit_code(status))
    }

    struct Options {
        release: PathBuf,
        user: String,
        agent: Vec<String>,
    }

    impl Options {
        fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
            let (mut release, mut user) = (None, "netdata".to_string());
            let mut agent = Vec::new();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--release" => release = Some(args.next().ok_or(USAGE)?),
                    "--user" => user = args.next().ok_or(USAGE)?,
                    _ => {
                        agent = [arg].into_iter().chain(args.by_ref()).collect();
                    }
                }
            }
            Ok(Self {
                release: release.ok_or(USAGE)?.into(),
                user,
                agent,
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn parse(line: &str) -> Result<Options, String> {
            Options::parse(line.split(' ').map(String::from))
        }

        #[test]
        fn arguments_after_the_first_unknown_one_are_the_agents() {
            let options = parse("--user nd --release /r -D --user x").unwrap();
            assert_eq!(options.release, PathBuf::from("/r"));
            assert_eq!(options.user, "nd");
            assert_eq!(options.agent, ["-D", "--user", "x"]);
            assert!(parse("-D").is_err() && parse("--release").is_err());
        }
    }
}
