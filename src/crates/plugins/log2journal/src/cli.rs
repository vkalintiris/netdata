// SPDX-License-Identifier: GPL-3.0-or-later
//! The command line. Every option takes its value as `--option=value` or `--option value`; the one argument that is
//! not an option is the pattern.

use crate::config::{Config, RewriteSpec, file};
use crate::report::report;
use std::ffi::OsString;

pub enum Command {
    Run(Box<Config>),
    /// With the name the program was called by.
    Help(String),
}

pub struct Failure {
    pub message: String,
    /// Print the help too, for this name of the program.
    pub help_for: Option<String>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure {
            message,
            help_for: None,
        }
    }
}

type Apply = fn(&mut Config, &str) -> Result<(), String>;

fn option(name: &str) -> Option<Apply> {
    let apply: Apply = match name {
        "-f" | "--file" => file::load,
        "-c" | "--config" => file::load_stock,
        "--prefix" => Config::set_prefix,
        "--filename-key" => Config::set_filename_key,
        "--unmatched-key" => |config, value| {
            config.set_unmatched_key(value);
            Ok(())
        },
        "--include" => Config::set_include,
        "--exclude" => Config::set_exclude,
        "--inject" => |config, value| inject(config, value, false),
        "--inject-unmatched" => |config, value| inject(config, value, true),
        "--rename" => rename,
        "--rewrite" => rewrite,
        _ => return None,
    };
    Some(apply)
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, Failure> {
    let mut args = args.into_iter().map(|arg| {
        arg.into_string().map_err(|arg| {
            format!(
                "Error: argument is not valid UTF-8: {}",
                arg.to_string_lossy()
            )
        })
    });
    let program = args
        .next()
        .transpose()?
        .unwrap_or_else(|| "log2journal".to_owned());
    let mut config = Config::default();

    while let Some(arg) = args.next().transpose()? {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help(program)),
            "--show-config" => config.show = true,
            _ => {
                let (name, value) = match arg.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (arg.as_str(), None),
                };
                if let Some(apply) = option(name) {
                    match value {
                        Some(value) => apply(&mut config, value)?,
                        None => {
                            let value = args
                                .next()
                                .transpose()?
                                .ok_or_else(|| format!("Error: {name} needs a value."))?;
                            apply(&mut config, &value)?;
                        }
                    }
                } else if let Some(first) = &config.pattern {
                    return Err(format!(
                        "Error: Multiple patterns detected. Specify only one pattern. The first is '{first}', the second is '{arg}'"
                    )
                    .into());
                } else {
                    config.set_pattern(&arg)?;
                }
            }
        }
    }

    if config.pattern.is_none() {
        return Err(Failure {
            message: "Warning: pattern not specified. Try the default config with: -c default"
                .to_owned(),
            help_for: Some(program),
        });
    }

    Ok(Command::Run(Box::new(config)))
}

/// `KEY=VALUE`
fn inject(config: &mut Config, param: &str, unmatched: bool) -> Result<(), String> {
    let (key, value) = param
        .split_once('=')
        .ok_or_else(|| format!("Error: injection '{param}' does not have an equal sign."))?;
    config.add_injection(key, value, unmatched)
}

/// `NEW=OLD`
fn rename(config: &mut Config, param: &str) -> Result<(), String> {
    match param.split_once('=') {
        Some((new_key, old_key)) if !new_key.is_empty() => config.add_rename(new_key, old_key),
        _ => Err(format!(
            "Error: Invalid rename format, '=' not found in {param}"
        )),
    }
}

/// `KEY=/MATCH/REPLACE[/OPTIONS]`, with any punctuation character in place of `/`.
fn rewrite(config: &mut Config, param: &str) -> Result<(), String> {
    let (key, rule) = match param.split_once('=') {
        Some((key, rule)) if !key.is_empty() => (key, rule),
        _ => {
            return Err(format!(
                "Error: Invalid rewrite format, '=' not found in {param}"
            ));
        }
    };

    let separator = rule
        .chars()
        .next()
        .filter(|c| !c.is_alphanumeric() && !c.is_control())
        .ok_or_else(|| {
            format!(
                "Error: rewrite separator not found after '=', or is not one of /\\|-# in: {param}"
            )
        })?;

    let mut pieces = rule.split(separator).skip(1);
    let search = pieces.next().unwrap_or_default();
    let replace = pieces
        .next()
        .ok_or_else(|| format!("Error: rewrite second separator not found in: {param}"))?;
    let options: Vec<&str> = pieces.collect();
    // an empty replacement is allowed only when options follow it
    if replace.is_empty() && options.is_empty() {
        return Err(format!(
            "Error: rewrite replacement pattern is empty in: {param}"
        ));
    }

    let mut non_empty = false;
    let mut inject = false;
    let mut stop = true;
    for word in options.join(&separator.to_string()).split(',') {
        match word {
            "" => {}
            "match" | "regex" | "pcre2" => non_empty = false,
            "non_empty" | "non-empty" | "not_empty" | "not-empty" => non_empty = true,
            "stop" => stop = true,
            "no-stop" | "no_stop" | "dont-stop" | "dont_stop" | "continue" => stop = false,
            "inject" => inject = true,
            "existing" => inject = false,
            _ => report(format_args!(
                "Warning: rewrite options '{word}' is not understood."
            )),
        }
    }

    // no search pattern at all means always
    let pattern = (!search.is_empty() && !non_empty).then_some(search);
    config.add_rewrite(RewriteSpec {
        key,
        matches: pattern,
        non_empty: non_empty.then_some(search),
        value: replace,
        inject,
        stop,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Condition;

    fn run(args: &[&str]) -> Result<Config, String> {
        let args = std::iter::once("log2journal").chain(args.iter().copied());
        match parse(args.map(OsString::from)) {
            Ok(Command::Run(config)) => Ok(*config),
            Ok(Command::Help(_)) => Err("help".to_owned()),
            Err(failure) => Err(failure.message),
        }
    }

    fn error(args: &[&str]) -> String {
        run(args).err().expect("the arguments have to be refused")
    }

    #[test]
    fn a_pattern_may_hold_equal_signs() {
        let pattern = r"(?<k>\w+)=(?<v>.*)";
        let config = run(&["--prefix", "X_", pattern, "--inject=A=b=c"]).unwrap();
        assert_eq!(config.pattern.as_deref(), Some(pattern));
        assert_eq!(config.prefix.as_deref(), Some("X_"));
        assert_eq!(config.injections[0].value.source(), "b=c");
    }

    #[test]
    fn one_pattern_and_complete_options() {
        assert!(error(&["a", "b"]).contains("Multiple patterns"));
        assert!(error(&[]).contains("pattern not specified"));
        assert!(error(&["json", "--prefix"]).contains("needs a value"));
        assert!(error(&["--prefix=", "json"]).contains("cannot be empty"));
        assert!(error(&["--include", "a", "--include", "b", "json"]).contains("already"));
        assert!(error(&["--inject", "A=${x", "json"]).contains("closing brace"));
        assert!(error(&["--rename", "=A", "json"]).contains("rename"));
        assert_eq!(error(&["-h"]), "help");
    }

    #[test]
    fn rewrite_rules() {
        let config = run(&[
            "--rewrite",
            "A=/x/y",
            "--rewrite=B=|${C}|z|non-empty,dont-stop,inject",
            "--rewrite",
            "C=//v",
            "--rewrite",
            "D=/x//inject",
            "json",
        ])
        .unwrap();
        let [a, b, c, d] = &config.rewrites[..] else {
            panic!("four rules");
        };
        assert!(matches!(&a.condition, Condition::Matches(p) if p.source() == "x"));
        assert!(a.stop && !a.inject);
        assert!(matches!(&b.condition, Condition::NonEmpty(t) if t.source() == "${C}"));
        assert!(!b.stop && b.inject);
        assert!(matches!(c.condition, Condition::Always));
        assert!(d.value.source().is_empty() && d.inject);
    }

    #[test]
    fn broken_rewrite_rules_are_refused() {
        for rule in [
            "A",
            "=/a/b",
            "A=xaxb",
            "A=/",
            "A=/a",
            "A=/a/",
            "A=//v/non-empty",
            "A=/(/v",
        ] {
            assert!(run(&["--rewrite", rule, "json"]).is_err(), "{rule}");
        }
    }

    #[test]
    fn there_is_a_limit_to_the_rules() {
        let mut args: Vec<&str> = std::iter::repeat_n("--inject=A=b", 513).collect();
        args.push("json");
        assert!(error(&args).contains("too many"));
    }
}
