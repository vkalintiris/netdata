// SPDX-License-Identifier: GPL-3.0-or-later
//! The name that a process is shown with.
//!
//! The kernel keeps 15 characters of the name of a program (macOS 31), and for a script only the name of its interpreter. The
//! command line has the rest: the whole name, or the path of the script.

use nd_text::sanitize::text_sanitize;
use nd_text::split::split;

use crate::{
    pattern::Patterns,
    system::{DELIMITERS, EXTENSIONS, IS_IN_BUNDLE, is_path, is_whole, separates},
};

/// Programs whose first argument that is a file is the name to show.
pub const INTERPRETERS: &[&str] = &[
    "python", "python2", "python3", "sh", "bash", "zsh", "dash", "csh", "tcsh", "ksh", "node",
    "perl",
];

/// The most bytes of a name. The ids of charts have it in them, and the daemon reads only so much of an id.
const NAME_MAX: usize = 100;
/// Arguments that are looked at to find a script.
const ARGUMENTS_MAX: usize = 100;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// As the kernel has it.
    pub command: Box<[u8]>,
    /// The one that is shown, which is part of the ids of charts.
    pub name: Box<str>,
    pub command_line: Box<[u8]>,
    /// What people call it, where the system knows that besides the name of the program.
    pub title: Option<Box<str>>,
}

impl Identity {
    /// `command_line` has a space between the arguments, and `exists` tells whether one of them is the path of a file.
    /// The name is never empty, and never longer than [`fit`] makes it.
    pub fn new(
        command: &[u8],
        command_line: &[u8],
        interpreters: &Patterns,
        exists: impl FnMut(&[u8]) -> bool,
    ) -> Self {
        let mut identity = Self {
            command: command.into(),
            name: clean(command),
            command_line: command_line.into(),
            title: None,
        };
        if identity.name.is_empty() {
            identity.name = program(command_line);
        } else if is_whole(command) {
            identity.name = clean(without_extension(command));
        } else if let Some(name) = whole_name(&identity.name, command_line) {
            identity.name = name;
        }
        if interpreters.any(&identity)
            && let Some(name) = script(command_line, exists)
        {
            identity.name = name;
        }
        identity.name = fit(&identity.name).into();
        identity
    }

    /// Adds what people call the process. One that has nothing to show is none.
    pub fn titled(mut self, title: Option<&str>) -> Self {
        self.title = title.and_then(|title| presentable(title.as_bytes()));
        self
    }

    /// What its group is called when nothing else names it.
    pub fn title_or_name(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }
}

/// A name as it can be shown, and be part of the ids of charts. None when nothing is left of it.
pub fn presentable(name: &[u8]) -> Option<Box<str>> {
    let name = clean(name);
    (!name.is_empty()).then(|| fit(&name).into())
}

/// The part of a name that is shown. Processes that differ only behind it are shown together.
pub fn fit(name: &str) -> &str {
    let ends = (0..=NAME_MAX.min(name.len())).rev();
    let end = ends.into_iter().find(|end| name.is_char_boundary(*end));
    let name = name.get(..end.unwrap_or(0)).unwrap_or_default();
    // the cut can leave a space at the end, which ids cannot have
    name.trim_end()
}

/// The arguments of a process, which have a zero byte at their ends, with a space between them.
pub fn line(mut arguments: Box<[u8]>) -> Box<[u8]> {
    for byte in &mut arguments {
        if *byte == 0 {
            *byte = b' ';
        }
    }
    let end = arguments.iter().rposition(|byte| *byte != b' ');
    let length = end.map_or(0, |end| end + 1);
    if length < arguments.len() {
        let mut arguments = arguments.into_vec();
        arguments.truncate(length);
        return arguments.into();
    }
    arguments
}

/// The file name of the first argument, for processes that have taken away their own name.
fn program(command_line: &[u8]) -> Box<str> {
    let path = command_line.split(|byte| *byte == b' ').next();
    let name = path.and_then(|path| path.rsplit(|byte| separates(*byte)).next());
    let name = clean(without_extension(name.unwrap_or_default()));
    if name.is_empty() {
        "unknown".into()
    } else {
        name
    }
}

/// What the plugins protocol can carry between quotes: quotes and the like become `_`, a backslash `/`, and
/// what is not to be printed a space.
#[expect(clippy::indexing_slicing, reason = "it is done by the compiler")]
fn clean(text: &[u8]) -> Box<str> {
    static MAP: [u8; 256] = {
        let mut map = [b' '; 256];
        let mut byte = 32;
        while byte < 127 {
            map[byte] = match byte as u8 {
                b'!' | b'"' | b'\'' | b'`' | b'=' | b'|' => b'_',
                b'\\' => b'/',
                other => other,
            };
            byte += 1;
        }
        map[0] = 0;
        map
    };
    let text = text_sanitize(text, text.len() + 1, &MAP, true, "").text;
    String::from_utf8_lossy(&text).into()
}

fn without_extension(name: &[u8]) -> &[u8] {
    EXTENSIONS
        .iter()
        .find_map(|extension| name.strip_suffix(*extension))
        .filter(|name| !name.is_empty())
        .unwrap_or(name)
}

/// The word of the command line that begins with the name, up to where a path or a title goes on.
fn whole_name(name: &str, command_line: &[u8]) -> Option<Box<str>> {
    let ends = |byte: &u8| byte.is_ascii_whitespace() || b"/\\\"'):\x0b".contains(byte);
    let word = memchr::memmem::find_iter(command_line, name.as_bytes()).find_map(|start| {
        let from = command_line.get(start..)?;
        let rest = from.get(name.len()..)?;
        let length = name.len() + rest.iter().position(ends).unwrap_or(rest.len());
        let is_directory = from.get(length).is_some_and(|byte| separates(*byte));
        from.get(..length)
            .filter(|_| !(IS_IN_BUNDLE && is_directory))
    })?;
    Some(clean(without_extension(word))).filter(|name| !name.is_empty())
}

/// The name of the first argument that is an existing file.
fn script(command_line: &[u8], mut exists: impl FnMut(&[u8]) -> bool) -> Option<Box<str>> {
    let mut line = command_line.to_vec();
    split(&mut line, DELIMITERS, ARGUMENTS_MAX)
        .into_iter()
        .skip(1)
        .map(executed)
        .filter(|word| is_path(word) && exists(word))
        .find_map(|path| path.rsplit(|byte| separates(*byte)).next())
        .map(|name| clean(without_extension(name)))
        .filter(|name| !name.is_empty())
}

/// For `sh -c "exec /path/to/command parameters"`: the path.
fn executed(word: &[u8]) -> &[u8] {
    let Some(command) = word.strip_prefix(b"exec ").filter(|rest| !rest.is_empty()) else {
        return word;
    };
    let (command, end) = match command {
        [quote @ (b'\'' | b'"'), rest @ ..] => (rest, *quote),
        _ => (command, b' '),
    };
    command.split(|byte| *byte == end).next().unwrap_or(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(command: &str, command_line: &str) -> String {
        let interpreters = Patterns::from_iter(INTERPRETERS.iter().copied());
        // all paths below /opt exist
        let exists = |path: &[u8]| path.starts_with(b"/opt/");
        Identity::new(
            command.as_bytes(),
            command_line.as_bytes(),
            &interpreters,
            exists,
        )
        .name
        .into()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_name_that_the_kernel_cut_is_made_whole() {
        let path = "/Applications/Maker of Things.app/Contents/MacOS/Maker of Things";
        assert_eq!(name("Maker of Things", path), "Maker of Things");
        assert_eq!(name("backup.sh", "/opt/backup.sh"), "backup");
        // 31 characters
        let long = "com.example.maker.of.long.names";
        let path = format!("/opt/{long}.and.more.xpc/Contents/MacOS/{long}.and.more --quick");
        assert_eq!(name(long, &path), format!("{long}.and.more"));
        assert_eq!(name(long, "/opt/other"), long);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_name_that_the_kernel_cut_is_made_whole() {
        assert_eq!(
            name("systemd-timesyn", "/usr/lib/systemd/systemd-timesyncd"),
            "systemd-timesyncd"
        );
        assert_eq!(
            name("containerd-shim", "/usr/bin/containerd-shim-runc-v2 -id 1"),
            "containerd-shim-runc-v2"
        );
        assert_eq!(name("nginx", "nginx: worker process"), "nginx");
        assert_eq!(name("backup.sh", "/opt/backup.sh"), "backup");
        // a kernel thread has no command line
        assert_eq!(name("kworker/0:1-eve", ""), "kworker/0:1-eve");
    }

    #[cfg(unix)]
    #[test]
    fn a_script_gives_its_name() {
        assert_eq!(
            name("python3", "/usr/bin/python3 -u /opt/tools/sync.py --all"),
            "sync"
        );
        assert_eq!(
            name("sh", "sh -c \"exec /opt/run/server --port 1\""),
            "server"
        );
        assert_eq!(name("sh", "sh -c \"exec '/opt/my server/run' x\""), "run");
        // the first that exists
        assert_eq!(name("bash", "bash /gone/a.sh /opt/b.sh"), "b");
        assert_eq!(name("bash", "bash"), "bash");
        let long = "x".repeat(1200);
        assert_eq!(name("bash", &format!("bash /opt/{long}y")), long[..100]);
        // no interpreter
        assert_eq!(name("cat", "cat /opt/b.sh"), "cat");
    }

    #[test]
    fn long_names_are_cut() {
        let long = "x".repeat(1200);
        assert_eq!(name(&long[..31], &long), long[..100]);
        // not in the middle of a character
        let text = format!("a{}", "\u{e9}".repeat(100));
        assert_eq!(fit(&text), &text[..99]);
        assert_eq!(fit(&format!("{} b", "a".repeat(99))), "a".repeat(99));
        assert_eq!(fit("short"), "short");
    }

    #[test]
    fn there_is_always_a_name() {
        assert_eq!(name("", "/usr/bin/server -d"), "server");
        assert_eq!(name(" ", "server"), "server");
        assert_eq!(name("", "/ /"), "unknown");
        assert_eq!(name("", ""), "unknown");
        // the path of a script can end with a slash
        assert_eq!(name("bash", "bash /opt/"), "bash");
    }

    #[test]
    fn a_title_is_made_fit() {
        let titled = |title| Identity::default().titled(Some(title)).title;
        assert_eq!(titled("DHCP \"Client\"\n"), Some("DHCP _Client_".into()));
        assert_eq!(titled(" "), None);
        assert_eq!(titled(&"x".repeat(200)), Some("x".repeat(100).into()));
    }

    #[test]
    fn arguments_become_a_line() {
        let line = |arguments: &[u8]| String::from_utf8(line(arguments.into()).into()).unwrap();
        assert_eq!(line(b"/bin/sh\0-c\0a b\0"), "/bin/sh -c a b");
        assert_eq!(line(b"title: worker\0\0\0"), "title: worker");
        assert_eq!(line(b"cut"), "cut");
        assert_eq!(line(b""), "");
    }

    #[test]
    fn names_fit_into_the_protocol() {
        assert_eq!(name("(sd-pam)", "(sd-pam)"), "(sd-pam)");
        assert_eq!(name("tmux: server", "tmux"), "tmux: server");
        assert_eq!(name("a'b\"c", ""), "a_b_c");
        assert_eq!(name("a\nb", ""), "a b");
        assert_eq!(name("caf\u{e9}", ""), "caf\u{e9}");
    }
}
