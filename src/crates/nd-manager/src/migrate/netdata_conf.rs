// SPDX-License-Identifier: GPL-3.0-or-later

//! What of `netdata.conf` matters for the change to nd-manager.
//!
//! Lines are read as the Agent reads them: see `src/libnetdata/inicfg/inicfg_conf_file.c`.

use std::collections::BTreeMap;

/// Where the earlier installation had its programs and files.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Origin {
    /// Packages, also those of distributions.
    Package,
    /// In /opt/netdata, where the state was too.
    Static,
}

const STATIC: &str = "/opt/netdata";

const STOCK_CONFIG: &[&str] = &["/usr/lib/netdata/conf.d", "/usr/lib64/netdata/conf.d"];
const STOCK_HEALTH: &[&str] = &[
    "/usr/lib/netdata/conf.d/health.d",
    "/usr/lib64/netdata/conf.d/health.d",
];
const STOCK_DATA: &[&str] = &["/usr/share/netdata"];
const WEB: &[&str] = &["/usr/share/netdata/web"];

/// The options for directories of stock files, each with the defaults of earlier packages. All of these directories are gone.
/// Most options have two names.
const STOCK: [(&str, &str, &[&str]); 8] = [
    ("directories", "stock config", STOCK_CONFIG),
    ("global", "stock config directory", STOCK_CONFIG),
    ("directories", "stock data", STOCK_DATA),
    ("global", "stock data directory", STOCK_DATA),
    ("directories", "web", WEB),
    ("global", "web files directory", WEB),
    ("directories", "stock health config", STOCK_HEALTH),
    (
        "health",
        "stock health configuration directory",
        STOCK_HEALTH,
    ),
];

/// Those of the state, which moved out of a static installation.
const STATE: [(&str, &str, &str); 14] = [
    ("directories", "config", "/etc/netdata"),
    ("global", "config directory", "/etc/netdata"),
    ("directories", "health config", "/etc/netdata/health.d"),
    (
        "health",
        "health configuration directory",
        "/etc/netdata/health.d",
    ),
    ("directories", "cache", "/var/cache/netdata"),
    ("global", "cache directory", "/var/cache/netdata"),
    ("directories", "lib", "/var/lib/netdata"),
    ("global", "lib directory", "/var/lib/netdata"),
    ("directories", "log", "/var/log/netdata"),
    ("global", "log directory", "/var/log/netdata"),
    ("directories", "registry", "/var/lib/netdata/registry"),
    (
        "registry",
        "registry db directory",
        "/var/lib/netdata/registry",
    ),
    ("directories", "home", "/var/lib/netdata"),
    ("global", "home directory", "/var/lib/netdata"),
];

/// The second one is that of Debian and Ubuntu.
const PLUGINS: [&str; 2] = [
    "/usr/libexec/netdata/plugins.d",
    "/usr/lib/netdata/plugins.d",
];
const CUSTOM_PLUGINS: &str = "/etc/netdata/custom-plugins.d";
const PLUGIN_OPTIONS: [(&str, &str); 2] =
    [("directories", "plugins"), ("global", "plugins directory")];
/// Options for single programs in the directory of the plugins.
const PROGRAMS: [(&str, &str, &[&str]); 4] = [
    ("health", "script to execute on alarm", &["alarm-notify.sh"]),
    (
        "plugin:tc",
        "script to run to get tc values",
        &["tc-qos-helper.sh"],
    ),
    (
        "plugin:cgroups",
        "script to get cgroup names",
        &["cgroup-name", "cgroup-name.sh"],
    ),
    (
        "plugin:cgroups",
        "script to get cgroup network interfaces",
        &["cgroup-network", "cgroup-network-helper.sh"],
    ),
];

struct Setting<'a> {
    /// The number of the line, from 0.
    line: usize,
    section: &'a [u8],
    name: &'a [u8],
    value: &'a [u8],
}

fn trim(text: &[u8]) -> &[u8] {
    // As isspace() in C.
    let is_text = |b: &u8| !matches!(b, b' ' | b'\t'..=b'\r');
    let start = text.iter().position(is_text).unwrap_or(text.len());
    let end = text.iter().rposition(is_text).map_or(start, |end| end + 1);
    &text[start..end]
}

fn settings(data: &[u8]) -> Vec<Setting<'_>> {
    let mut section: Option<&[u8]> = None;
    let mut settings = Vec::new();
    for (number, line) in data.split(|b| *b == b'\n').enumerate() {
        let line = trim(line);
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        if line.len() > 1 && line[0] == b'[' && line.ends_with(b"]") {
            section = Some(&line[1..line.len() - 1]);
            continue;
        }
        let equals = line.iter().position(|b| *b == b'=');
        if let (Some(section), Some(equals)) = (section, equals) {
            settings.push(Setting {
                line: number,
                section,
                name: trim(&line[..equals]),
                value: trim(&line[equals + 1..]),
            });
        }
    }
    settings
}

/// The value that counts, which is the last one. An empty one is none.
pub fn value(data: &[u8], section: &str, name: &str) -> Option<String> {
    let settings = settings(data);
    let mut settings = settings.iter().rev();
    let found = settings.find(|s| s.section == section.as_bytes() && s.name == name.as_bytes())?;
    let value = String::from_utf8_lossy(found.value).into_owned();
    Some(value).filter(|value| !value.is_empty())
}

/// How the Agent splits a list of directories.
fn words(value: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut rest = value.trim_start();
    while let Some(first) = rest.chars().next() {
        let (word, after) = if first == '"' || first == '\'' {
            rest[1..].split_once(first).unwrap_or((&rest[1..], ""))
        } else {
            rest.split_once(char::is_whitespace).unwrap_or((rest, ""))
        };
        words.push(word);
        rest = after.trim_start();
    }
    words
}

fn is_same_path(a: &str, b: &str) -> bool {
    fn parts(path: &str) -> impl Iterator<Item = &str> {
        path.split('/').filter(|p| !p.is_empty() && *p != ".")
    }
    a.starts_with('/') == b.starts_with('/') && parts(a).eq(parts(b))
}

/// Whether the value is what the earlier installation had without this option. None if the option names nothing that has
/// moved.
fn is_old_default(origin: Origin, section: &str, name: &str, value: &str) -> Option<bool> {
    let prefix = match origin {
        Origin::Package => "",
        Origin::Static => STATIC,
    };
    let is = |value: &str, default: &str| is_same_path(value, &format!("{prefix}{default}"));
    let option = (section, name);
    if PLUGIN_OPTIONS.contains(&option) {
        return Some(match words(value)[..] {
            [first, second] => {
                PLUGINS.iter().any(|dir| is(first, dir)) && is(second, CUSTOM_PLUGINS)
            }
            _ => false,
        });
    }
    if let Some((.., names)) = PROGRAMS.iter().find(|p| (p.0, p.1) == option) {
        let mut paths = PLUGINS
            .iter()
            .flat_map(|dir| names.iter().map(move |name| format!("{dir}/{name}")));
        return Some(paths.any(|path| is(value, &path)));
    }
    if let Some((.., defaults)) = STOCK.iter().find(|s| (s.0, s.1) == option) {
        return Some(defaults.iter().any(|dir| is(value, dir)));
    }
    let state = STATE.iter().filter(|_| origin == Origin::Static);
    let (.., default) = state.into_iter().find(|s| (s.0, s.1) == option)?;
    Some(is(value, default))
}

/// Whether a value names a place that no release has.
pub fn names_old_place(value: &[u8]) -> bool {
    let places = [
        "/usr/libexec/netdata/",
        "/usr/lib/netdata/",
        "/usr/lib64/netdata/",
        "/usr/share/netdata/",
        "/opt/netdata/",
    ];
    // With a slash at the end, because the value can be the directory itself.
    let value = [value, b"/"].concat();
    places.iter().any(|place| {
        let place = place.as_bytes();
        value.windows(place.len()).any(|window| window == place)
    })
}

/// Whether an option names such a place.
pub fn has_old_place(data: &[u8]) -> bool {
    settings(data).iter().any(|s| names_old_place(s.value))
}

pub struct Edited {
    pub data: Vec<u8>,
    /// The options that are comments now.
    pub removed: Vec<String>,
    /// Options that name a place of the earlier installation, but not its default.
    pub reported: Vec<String>,
}

/// Makes comments of the lines that set a directory to the default of the earlier installation, which has moved. So the
/// option has its default again, and means the same as before.
pub fn without_old_defaults(data: &[u8], origin: Origin) -> Edited {
    let mut edited = Edited {
        data: Vec::with_capacity(data.len()),
        removed: Vec::new(),
        reported: Vec::new(),
    };
    let settings = settings(data);
    let mut options: BTreeMap<_, Vec<&Setting>> = BTreeMap::new();
    for setting in &settings {
        let key = (setting.section, setting.name);
        options.entry(key).or_default().push(setting);
    }
    let mut lines = Vec::new();
    for ((section, name), found) in options {
        let (Ok(section), Ok(name)) = (str::from_utf8(section), str::from_utf8(name)) else {
            continue;
        };
        // The last one counts. If that goes, one before it must not count from now on.
        let value = found[found.len() - 1].value;
        let text = String::from_utf8_lossy(value);
        match is_old_default(origin, section, name, &text) {
            Some(true) => {
                lines.extend(found.iter().map(|setting| setting.line));
                edited.removed.push(format!("[{section}] {name}"));
            }
            Some(false) if names_old_place(value) => {
                edited.reported.push(format!("[{section}] {name}"));
            }
            _ => {}
        }
    }
    for (number, line) in data.split_inclusive(|b| *b == b'\n').enumerate() {
        if lines.contains(&number) {
            edited.data.extend(
                b"# nd-manager migrate: this was the default before, and the directory has moved\n#",
            );
        }
        edited.data.extend(line);
    }
    edited
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_as_the_agent_reads_them() {
        let data = b"run as user = outside\n[global]\n  run as user = first\r\n# run as user = comment\n\
            [web]\nrun as user = other\n[global]\n\trun as user\t=\tnd = x \nweb = \n[ global ]\nrun as user = spaces\n\
            [broken\nx y\nrun as user = still spaces";
        let user = value(data, "global", "run as user");
        assert_eq!(user.as_deref(), Some("nd = x"));
        assert_eq!(value(data, "global", "web"), None);
        assert_eq!(value(data, "nothing", "web"), None);
        let odd = value(b"[]\n[\n]\n=\n[a]\n=\xff\0", "a", "");
        assert_eq!(odd.as_deref(), Some("\u{fffd}\0"));
    }

    fn edit(text: &str, origin: Origin) -> (String, Edited) {
        let edited = without_old_defaults(text.as_bytes(), origin);
        let lines = String::from_utf8(edited.data.clone()).unwrap();
        let lines = lines.lines().filter(|l| !l.starts_with("# nd-manager"));
        (lines.collect::<Vec<_>>().join("\n"), edited)
    }

    #[test]
    fn old_defaults_become_comments() {
        let plugins = r#""/usr/libexec/netdata/plugins.d" "/etc/netdata/custom-plugins.d""#;
        for (section, option) in [
            ("directories", format!("    plugins = {plugins}")),
            ("global", format!("plugins directory={plugins}")),
            (
                "directories",
                "plugins = /usr/lib/netdata/plugins.d '/etc/netdata//custom-plugins.d/'".into(),
            ),
            ("directories", "web = /usr/share/netdata/web/".into()),
            (
                "global",
                " stock config directory = /usr/lib/netdata/conf.d".into(),
            ),
            (
                "health",
                "stock health configuration directory = /usr/lib/netdata/conf.d/health.d".into(),
            ),
            (
                "health",
                "script to execute on alarm = /usr/libexec/netdata/plugins.d/alarm-notify.sh"
                    .into(),
            ),
            (
                "plugin:cgroups",
                "script to get cgroup names = /usr/libexec/netdata/plugins.d/cgroup-name.sh".into(),
            ),
        ] {
            let text = format!("[{section}]\nx = y\n{option}\nz = 1\r\n");
            let (new, edited) = edit(&text, Origin::Package);
            assert_eq!(new, format!("[{section}]\nx = y\n#{option}\nz = 1"));
            assert_eq!((edited.removed.len(), edited.reported.len()), (1, 0));
            // Everything else is the same, and a second time there is nothing to do.
            assert!(edited.data.ends_with(b"\nz = 1\r\n"));
            let again = without_old_defaults(&edited.data, Origin::Package);
            assert_eq!((again.data, again.removed.len()), (edited.data, 0));
        }
    }

    #[test]
    fn other_values_stay() {
        for (text, reported) in [
            (
                "[directories]\nplugins = \"/usr/libexec/netdata/plugins.d\" \"/etc/netdata/custom-plugins.d\" \"/mine\"",
                1,
            ),
            (
                "[directories]\nplugins = \"/usr/libexec/netdata/plugins.d\"",
                1,
            ),
            ("[directories]\nplugins = \"/mine\"", 0),
            ("[directories]\nweb = /srv/web", 0),
            ("[directories]\nweb = usr/share/netdata/web", 0),
            ("[directories]\nweb = /usr/share/netdata/www", 1),
            ("[directories]\ncache = /var/cache/netdata", 0),
            ("[web]\nweb = /usr/share/netdata/web", 0),
            (
                "[health]\nscript to execute on alarm = /etc/netdata/mine.sh",
                0,
            ),
            ("web = /usr/share/netdata/web", 0),
            // The one that counts is another one.
            (
                "[directories]\nweb = /usr/share/netdata/web\nweb = /srv/web",
                0,
            ),
            ("[directories]\nweb = \0\n\r\x0b", 0),
            ("", 0),
        ] {
            let edited = without_old_defaults(text.as_bytes(), Origin::Package);
            assert_eq!(edited.data, text.as_bytes());
            let found = (edited.removed.len(), edited.reported.len());
            assert_eq!(found, (0, reported), "{text}");
        }
        // The first one did not count before.
        let text = "[directories]\nweb = /srv\nweb = /usr/share/netdata/web";
        let (new, _) = edit(text, Origin::Package);
        assert_eq!(
            new,
            "[directories]\n#web = /srv\n#web = /usr/share/netdata/web"
        );
    }

    #[test]
    fn the_state_of_a_static_installation_moved_too() {
        let text = "[directories]\ncache = /opt/netdata/var/cache/netdata\nlib = /data\n\
            web = /opt/netdata/usr/share/netdata/web\n\
            plugins = \"/opt/netdata/usr/libexec/netdata/plugins.d\" \"/opt/netdata/etc/netdata/custom-plugins.d\"\n\
            log = /opt/netdata/var/log/elsewhere";
        let (new, edited) = edit(text, Origin::Static);
        let comments = new.lines().filter(|l| l.starts_with('#')).count();
        assert_eq!(comments, 3, "{new}");
        assert_eq!(edited.reported, ["[directories] log"]);
    }
}
