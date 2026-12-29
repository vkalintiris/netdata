// SPDX-License-Identifier: GPL-3.0-or-later
//! The texts of the command line.

const HEAD: &str = "
 ^
 |.-.   .-.   .-.   .-.   .  Netdata, full-stack observability               
 |   '-'   '-'   '-'   '-'   the AI SRE that learns your stack!              
 +----+-----+-----+-----+-----+-----+-----+-----+-----+-----+-----+-----+--->

 Copyright 2018-2025 Netdata Inc.
 Released under GNU General Public License v3 or later.

 Home Page  : https://netdata.cloud
 Source Code: https://github.com/netdata/netdata
 Docs       : https://learn.netdata.cloud
 Support    : https://github.com/netdata/netdata/issues
 License    : https://github.com/netdata/netdata/blob/master/LICENSE.md

 Twitter    : https://twitter.com/netdatahq
 LinkedIn   : https://linkedin.com/company/netdata-cloud/
 Facebook   : https://facebook.com/linuxnetdata/


 SYNOPSIS: netdata [options]

 Options:

";

const TAIL: &str = "
 Advanced options:

  -W sqlite-meta-recover   Run recovery on the metadata database and exit.

  -W sqlite-compact        Reclaim metadata database unused space and exit.

  -W sqlite-analyze        Run update statistics and exit.

  -W sqlite-alert-cleanup  Perform maintenance on the alerts table.

  -W set section option value
                           set netdata.conf option from the command line.

  -W get section option default
                           Print the value of a netdata.conf option and exit.

  -W buildinfo             Print the version, the configure options,
                           a list of optional features, and whether they
                           are enabled or not.

  -W buildinfojson         Print the version, the configure options,
                           a list of optional features, and whether they
                           are enabled or not, in JSON format.

  -W simple-pattern pattern string
                           Check if string matches pattern and exit.

  -W cmakecache            Print how this agent was configured when it was built.


 Signals netdata handles:

  - HUP                    Close and reopen log files.
  - USR2                   Reload health configuration.

";

pub fn help(config_file: &str) -> String {
    let options: [(&str, &str, &str, Option<&str>); 13] = [
        (
            "c",
            "filename",
            "Configuration file to load.",
            Some(config_file),
        ),
        (
            "D",
            "",
            "Do not fork. Run in the foreground.",
            Some("run in the background"),
        ),
        (
            "d",
            "",
            "Fork. Run in the background.",
            Some("run in the background"),
        ),
        ("h", "", "Display this help message.", None),
        (
            "P",
            "filename",
            "File to save a pid while running.",
            Some("do not save pid to a file"),
        ),
        (
            "i",
            "IP",
            "The IP address to listen to.",
            Some("all IP addresses IPv4 and IPv6"),
        ),
        ("p", "port", "API/Web port to use.", Some("19999")),
        (
            "s",
            "path",
            "Prefix for /proc and /sys (for containers).",
            Some("no prefix"),
        ),
        ("t", "seconds", "The internal clock of netdata.", Some("1")),
        ("u", "username", "Run as user.", Some("netdata")),
        ("v", "", "Print netdata version and exit.", None),
        ("V", "", "Print netdata version and exit.", None),
        ("W", "options", "See Advanced options below.", None),
    ];
    let mut text = HEAD.to_owned();
    for (letter, argument, description, default) in options {
        text.push_str(&format!("  -{letter} {argument:<20}  {description}\n"));
        if let Some(default) = default {
            text.push_str(&format!("     {:<20}  Default: {default}\n", ""));
        }
        text.push('\n');
    }
    text.push_str(TAIL);
    text
}

pub const GET: &str = "
USAGE: -W get 'section' 'key' 'value'

 Prints settings of netdata.conf.

 These options interact with: -c netdata.conf
 -c netdata.conf has to be given before -W get.

";

pub const SET: &str = "
USAGE: -W set 'section' 'key' 'value'

 Overwrites settings of netdata.conf.

 These options interact with: -c netdata.conf
 If -c netdata.conf is given on the command line,
 before -W set... the user may overwrite command
 line parameters at netdata.conf
 If -c netdata.conf is given after (or missing)
 -W set... the user cannot overwrite the command line
 parameters.
";

pub const GET2: &str = "
USAGE: -W get2 'conf_file' 'section' 'key' 'value'

 Prints settings of netdata.conf or cloud.conf

 These options interact with: -c netdata.conf
 -c netdata.conf has to be given before -W get2.
 conf_file can be \"cloud\" or \"netdata\".

";

pub const SET2: &str = "
USAGE: -W set2 'conf_file' 'section' 'key' 'value'

 Overwrites settings of netdata.conf or cloud.conf

 These options interact with: -c netdata.conf
 If -c netdata.conf is given on the command line,
 before -W set2... the user may overwrite command
 line parameters at netdata.conf
 If -c netdata.conf is given after (or missing)
 -W set2... the user cannot overwrite the command line
 parameters.
 conf_file can be \"cloud\" or \"netdata\".

";

pub const SIMPLE_PATTERN: &str = "
USAGE: -W simple-pattern 'pattern' 'string'

 Checks if 'pattern' matches the given 'string'.
 - 'pattern' can be one or more space separated words.
 - each 'word' can contain one or more asterisks.
 - words starting with '!' give negative matches.
 - words are processed left to right

Examples:

 > match all veth interfaces, except veth0:

   -W simple-pattern '!veth0 veth*' 'veth12'


 > match all *.ext files directly in /path/:
   (this will not match *.ext files in a subdir of /path/)

   -W simple-pattern '!/path/*/*.ext /path/*.ext' '/path/test.ext'

";
