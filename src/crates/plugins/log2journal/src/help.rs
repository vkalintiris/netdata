// SPDX-License-Identifier: GPL-3.0-or-later
//! `--help`

use crate::config::{MAX_RULES, file};
use crate::input::MAX_LINE;
use std::io::Write;

const VERSION: &str = match option_env!("NETDATA_BUILD_VERSION") {
    Some(version) => version,
    None => concat!("v", env!("CARGO_PKG_VERSION")),
};

/// The names that `--config` takes.
fn stock_configs() -> String {
    let dir = file::stock_configs_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return format!(">>> Cannot open directory:\n       {}", dir.display());
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.strip_suffix(".yaml").map(str::to_owned)
        })
        .collect();
    names.sort();
    names.join(" ")
}

pub fn print(program: &str) {
    let configs = stock_configs();
    let text = format!(
        r#"
Netdata log2journal {VERSION}

Convert logs to systemd Journal Export Format.

 - JSON logs: extracts all JSON fields.
 - logfmt logs: extracts all logfmt fields.
 - free-form logs: uses PCRE2 patterns to extracts fields.

Usage: {program} [OPTIONS] PATTERN|json|logfmt|none

Every option takes its value as --option=value or --option value.

  -f, --file /path/to/file.yaml
       Read a YAML configuration file.

  -c, --config CONFIG_NAME
       Read one of the configurations that come with the program:
       {configs}

  PATTERN
       A PCRE2 pattern; the names of its groups are the names of the fields.
       json    every value of a JSON object is a field, named by its path
       logfmt  every key=value pair is a field
       none    the line gives no fields, only injections do
       Names are turned into what journald takes: A-Z, 0-9 and underscore.

  --prefix PREFIX
       Put PREFIX before the name of every field that is read from the log.

  --filename-key KEY
       Add a field KEY with the name of the file, as 'tail -F' says it when it
       follows more than one.

  --rename NEW=OLD
       Give a field of the log another name.

  --inject KEY=VALUE
       Add a field to every entry. VALUE can use ${{OTHER_KEY}}, and ${{LINE}} for
       the whole line.

  --rewrite KEY=/MATCH/REPLACE[/OPTIONS]
       Replace the value of KEY when it matches the PCRE2 pattern MATCH (always,
       when MATCH is empty). REPLACE can use the named groups of MATCH, and the
       other fields, as ${{NAME}}. Any punctuation can take the place of '/'.
       OPTIONS, separated by commas:
         dont-stop  go on to the next rules of this key
         inject     apply also when the entry has no KEY
         non-empty  MATCH is not a pattern but text with variables, and the
                    rule applies when it is not empty

  --unmatched-key KEY
       Send lines that cannot be parsed too, in the field KEY.

  --inject-unmatched KEY=VALUE
       Add a field to the entries of those lines. It overrides --inject.

  --include PATTERN, --exclude PATTERN
       Send only the fields whose names match, or do not match.

  --show-config
       Print the configuration as YAML on standard error, then run.

  -h, --help
       Show this and exit.

The same in a YAML file:

  pattern: 'PCRE2 pattern | json | logfmt | none'
  prefix: 'PREFIX_'
  filename:
    key: KEY
  filter:
    include: 'PATTERN'
    exclude: 'PATTERN'
  rename:
    - new_key: NEW
      old_key: OLD
  inject:
    - key: KEY
      value: 'VALUE'
  rewrite:
    - key: KEY
      match: 'PATTERN'        # or: not_empty: '${{A}}${{B}}'
      value: 'REPLACE'
      inject: no
      stop: yes
  unmatched:
    key: MESSAGE
    inject:
      - key: PRIORITY
        value: 3

A field goes through: extraction, rename, injection, rewrite, filter.
Lines longer than {MAX_LINE} bytes are cut into pieces.
Up to {MAX_RULES} rules of each kind are allowed.

"#
    );
    // the reader of the help may be gone, as with `| head`
    let _ = std::io::stdout().write_all(text.as_bytes());
}
