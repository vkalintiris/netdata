// SPDX-License-Identifier: GPL-3.0-or-later
//! The table of all that `ndsudo` runs. The Go collectors know the names and the variables.
//! It is the same on all systems, and programs that a system does not have are not found there. Only the `powermetrics-*`
//! commands are for macOS alone: our daemon does not need them there, but the C daemon does, which can run with the Rust
//! plugins too.

use std::ops::RangeInclusive;

/// One command.
pub struct Command {
    /// What the caller asks for.
    pub name: &'static str,
    /// The names of the program; the first that is installed runs.
    pub programs: Programs,
    /// The arguments, separated by single spaces. `{{x}}` stands for the value that the caller gives as `--x VALUE`,
    /// and is always one argument, whatever the value contains.
    pub template: &'static str,
    /// The variables whose values follow another rule than [`Rule::NoLeadingDash`].
    pub rules: &'static [(&'static str, Rule)],
}

pub enum Programs {
    /// Looked up in the fixed directories.
    InPath(&'static [&'static str]),
    /// An absolute path, of which nobody but root may change any part.
    Trusted(&'static str),
}

/// What a value may be, beyond the characters that all values are limited to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// Not with a `-` at its start, so that the command cannot take it for an option.
    NoLeadingDash,
    /// Anything. Only where two things are true: the command never reads this place as an option, because it follows
    /// an option that takes a value or because the options ended before it, and values with a `-` at the start exist,
    /// such as names of interfaces.
    LeadingDashAllowed,
    /// A device as [`crate::device`] knows it for `smartctl`.
    SmartctlDevice,
    /// A type of devices as [`crate::device`] knows it for `smartctl`.
    SmartctlType,
    /// A controller or namespace of NVMe, by its usual name in `/dev`.
    NvmeDevice,
    /// The milliseconds between two samples; see [`IGT_INTERVAL`].
    IgtInterval,
    /// The name of a varnish instance, or its directory if the caller cannot change that; see [`crate::instance`].
    VarnishInstance,
}

/// From the least to the most that the Go collector asks for (`samplingInterval` in its `exec.go`).
pub const IGT_INTERVAL: RangeInclusive<u32> = 900..=2500;

impl Command {
    pub fn rule_of(&self, variable: &str) -> Rule {
        let own = self.rules.iter().find(|(name, _)| *name == variable);
        own.map_or(Rule::NoLeadingDash, |(_, rule)| *rule)
    }
}

/// The variable that a word of a template stands for, if it is one.
pub fn variable_in(word: &str) -> Option<&str> {
    word.strip_prefix("{{")?.strip_suffix("}}")
}

pub fn all() -> impl Iterator<Item = &'static Command> {
    let java: &[Command] = if JAVA_HELPER.is_empty() { &[] } else { &JAVA };
    COMMANDS.iter().chain(OF_MACOS).chain(java)
}

pub fn find(name: &str) -> Option<&'static Command> {
    all().find(|command| command.name == name)
}

#[cfg(target_os = "macos")]
const POWERMETRICS: Programs = Programs::Trusted("/usr/bin/powermetrics");

/// Thermal pressure for the C daemon. Those that end in `-loop` run until the daemon stops them.
#[cfg(target_os = "macos")]
const OF_MACOS: &[Command] = &[
    Command {
        name: "powermetrics-thermal-smc-gpu",
        programs: POWERMETRICS,
        template: "-n 1 -i {{sampleWindowMs}} -s thermal,smc,gpu_power -f plist",
        rules: &[],
    },
    Command {
        name: "powermetrics-thermal-gpu",
        programs: POWERMETRICS,
        template: "-n 1 -i {{sampleWindowMs}} -s thermal,gpu_power -f plist",
        rules: &[],
    },
    Command {
        name: "powermetrics-thermal-smc",
        programs: POWERMETRICS,
        template: "-n 1 -i {{sampleWindowMs}} -s thermal,smc -f plist",
        rules: &[],
    },
    Command {
        name: "powermetrics-thermal",
        programs: POWERMETRICS,
        template: "-n 1 -i {{sampleWindowMs}} -s thermal -f plist",
        rules: &[],
    },
    Command {
        name: "powermetrics-thermal-smc-gpu-loop",
        programs: POWERMETRICS,
        template: "-b 0 -i {{sampleIntervalMs}} -s thermal,smc,gpu_power -f plist",
        rules: &[],
    },
    Command {
        name: "powermetrics-thermal-gpu-loop",
        programs: POWERMETRICS,
        template: "-b 0 -i {{sampleIntervalMs}} -s thermal,gpu_power -f plist",
        rules: &[],
    },
    Command {
        name: "powermetrics-thermal-smc-loop",
        programs: POWERMETRICS,
        template: "-b 0 -i {{sampleIntervalMs}} -s thermal,smc -f plist",
        rules: &[],
    },
    Command {
        name: "powermetrics-thermal-loop",
        programs: POWERMETRICS,
        template: "-b 0 -i {{sampleIntervalMs}} -s thermal -f plist",
        rules: &[],
    },
];
#[cfg(not(target_os = "macos"))]
const OF_MACOS: &[Command] = &[];

/// The helper of `java.plugin`, set by a build that has this plugin.
const JAVA_HELPER: &str = match option_env!("NETDATA_BUILD_JAVA_HELPER") {
    Some(path) => path,
    None => "",
};

static JAVA: [Command; 2] = [
    Command {
        name: "java-attach-v2",
        programs: Programs::Trusted(JAVA_HELPER),
        template: "attach",
        rules: &[],
    },
    Command {
        name: "java-check-v2",
        programs: Programs::Trusted(JAVA_HELPER),
        template: "check",
        rules: &[],
    },
];

const fn command(
    name: &'static str,
    program: &'static [&'static str],
    template: &'static str,
) -> Command {
    with_rules(name, program, template, &[])
}

const fn with_rules(
    name: &'static str,
    programs: &'static [&'static str],
    template: &'static str,
    rules: &'static [(&'static str, Rule)],
) -> Command {
    Command {
        name,
        programs: Programs::InPath(programs),
        template,
        rules,
    }
}

const MEGACLI: &[&str] = &["megacli", "MegaCli", "MegaCli64"];
const JAIL: &[(&str, Rule)] = &[("jail", Rule::LeadingDashAllowed)];
const INTERVAL: &[(&str, Rule)] = &[("interval", Rule::IgtInterval)];

#[rustfmt::skip]
static COMMANDS: &[Command] = &[
    with_rules("ethtool-module-info", &["ethtool"], "-m {{devname}}",
        &[("devname", Rule::LeadingDashAllowed)]),

    command("chronyc-serverstats", &["chronyc"], "serverstats"),

    command("varnishadm-backend-list", &["varnishadm"], "backend.list"),
    with_rules("varnishstat-stats", &["varnishstat"], "-1 -t off -n {{instanceName}}",
        &[("instanceName", Rule::VarnishInstance)]),

    command("smbstatus-profile", &["smbstatus"], "-P"),

    command("exim-bpc", &["exim"], "-bpc"),

    command("nsd-control-stats", &["nsd-control"], "stats_noreset"),

    command("dmsetup-status-cache", &["dmsetup"], "status --target cache --noflush"),

    command("ssacli-controllers-info", &["ssacli"], "ctrl all show config detail"),

    command("smartctl-json-scan", &["smartctl"], "--json --scan"),
    command("smartctl-json-scan-open", &["smartctl"], "--json --scan-open"),
    with_rules("smartctl-json-sat-probe", &["smartctl"],
        "--json --all {{deviceName}} --device sat --nocheck {{powerMode}}",
        &[("deviceName", Rule::SmartctlDevice)]),
    with_rules("smartctl-json-device-info", &["smartctl"],
        "--json --all --log ssd {{deviceName}} --device {{deviceType}} --nocheck {{powerMode}}",
        &[("deviceName", Rule::SmartctlDevice), ("deviceType", Rule::SmartctlType)]),

    // The socket is that of the host, as the container of the Agent sees it.
    command("fail2ban-client-status", &["fail2ban-client"], "status"),
    command("fail2ban-client-status-socket", &["fail2ban-client"],
        "-s /host/var/run/fail2ban/fail2ban.sock status"),
    with_rules("fail2ban-client-status-jail", &["fail2ban-client"], "status {{jail}}", JAIL),
    with_rules("fail2ban-client-status-jail-socket", &["fail2ban-client"],
        "-s /host/var/run/fail2ban/fail2ban.sock status {{jail}}", JAIL),

    command("storcli-controllers-info", &["storcli"], "/cALL show all J nolog"),
    command("storcli-drives-info", &["storcli"], "/cALL/eALL/sALL show all J nolog"),

    with_rules("lvs-report-json", &["lvs"],
        "--reportformat json --units b --nosuffix -o {{options}}",
        &[("options", Rule::LeadingDashAllowed)]),

    command("igt-list-gpus", &["intel_gpu_top"], "-L"),
    with_rules("igt-device-json", &["intel_gpu_top"], "-d {{device}} -J -s {{interval}}", INTERVAL),
    with_rules("igt-json", &["intel_gpu_top"], "-J -s {{interval}}", INTERVAL),

    command("nvme-list", &["nvme"], "list --output-format=json"),
    with_rules("nvme-smart-log", &["nvme"], "smart-log {{device}} --output-format=json",
        &[("device", Rule::NvmeDevice)]),

    command("megacli-disk-info", MEGACLI, "-LDPDInfo -aAll -NoLog"),
    command("megacli-battery-info", MEGACLI, "-AdpBbuCmd -aAll -NoLog"),

    command("arcconf-ld-info", &["arcconf"], "GETCONFIG 1 LD"),
    command("arcconf-pd-info", &["arcconf"], "GETCONFIG 1 PD"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn names_are_unique_and_not_options() {
        let mut seen = HashSet::new();
        for command in COMMANDS.iter().chain(&JAVA) {
            assert!(!command.name.starts_with('-'), "{}", command.name);
            assert!(seen.insert(command.name), "{} is there twice", command.name);
        }
    }

    #[test]
    fn templates_are_words_and_variables() {
        for command in COMMANDS.iter().chain(&JAVA) {
            for word in command.template.split(' ') {
                assert!(!word.is_empty(), "{}: two spaces", command.name);
                let plain = variable_in(word).unwrap_or(word);
                assert!(!plain.contains(['{', '}']), "{}: {word}", command.name);
            }
        }
    }

    #[test]
    fn every_rule_belongs_to_a_variable() {
        for command in COMMANDS {
            for (name, _) in command.rules {
                let used = command
                    .template
                    .split(' ')
                    .any(|word| variable_in(word) == Some(name));
                assert!(used, "{}: {name}", command.name);
            }
        }
    }

    #[test]
    fn values_with_a_list_of_what_is_known_are_these() {
        let rules: Vec<_> = COMMANDS
            .iter()
            .flat_map(|command| command.rules.iter().map(|rule| (command.name, rule)))
            .filter(|(_, (_, rule))| {
                !matches!(rule, Rule::LeadingDashAllowed | Rule::VarnishInstance)
            })
            .map(|(command, (variable, rule))| (command, *variable, *rule))
            .collect();
        assert_eq!(
            rules,
            [
                (
                    "smartctl-json-sat-probe",
                    "deviceName",
                    Rule::SmartctlDevice
                ),
                (
                    "smartctl-json-device-info",
                    "deviceName",
                    Rule::SmartctlDevice
                ),
                (
                    "smartctl-json-device-info",
                    "deviceType",
                    Rule::SmartctlType
                ),
                ("igt-device-json", "interval", Rule::IgtInterval),
                ("igt-json", "interval", Rule::IgtInterval),
                ("nvme-smart-log", "device", Rule::NvmeDevice),
            ]
        );
    }

    #[test]
    fn values_that_may_look_like_options_are_these() {
        let allowed: Vec<_> = COMMANDS
            .iter()
            .flat_map(|command| command.rules.iter().map(|rule| (command.name, rule)))
            .filter(|(_, (_, rule))| {
                matches!(rule, Rule::LeadingDashAllowed | Rule::VarnishInstance)
            })
            .map(|(command, (variable, _))| (command, *variable))
            .collect();
        assert_eq!(
            allowed,
            [
                ("ethtool-module-info", "devname"),
                ("varnishstat-stats", "instanceName"),
                ("fail2ban-client-status-jail", "jail"),
                ("fail2ban-client-status-jail-socket", "jail"),
                ("lvs-report-json", "options"),
            ]
        );
    }
}
