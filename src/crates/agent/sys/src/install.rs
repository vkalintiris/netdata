// SPDX-License-Identifier: GPL-3.0-or-later
//! The directory of an installation on Windows, whose tree is that of Unix: `ROOT\etc`, `ROOT\usr`, `ROOT\var`.

/// The root for a program at `program`:
/// - of `ROOT\usr\bin\netdata.exe` and `ROOT\usr\libexec\netdata\plugins.d\x.plugin.exe`, from the place;
/// - of one that lies elsewhere, such as a plugin in a directory of the user, what the daemon `told` it;
/// - else the directory of the program, as in a tree of a build.
///
/// It has backslashes and none at the end, except for the root of a drive.
pub(crate) fn root_of(program: &str, told: Option<&str>) -> Option<String> {
    let program = native(program);
    let parts: Vec<&str> = program.split('\\').collect();
    let (_, directory) = parts.split_last()?;
    let is = |part: Option<&&str>, name: &str| part.is_some_and(|p| p.eq_ignore_ascii_case(name));
    let root = (1..directory.len()).rev().find_map(|at| {
        let (root, rest) = directory.split_at_checked(at)?;
        let bin = rest.len() == 2 && is(rest.get(1), "bin");
        let libexec = is(rest.get(1), "libexec") && is(rest.get(2), "netdata");
        (is(rest.first(), "usr") && (bin || libexec)).then(|| root.join("\\"))
    });
    let told = || told.map(native).filter(|told| is_absolute(told));
    let root = root
        .or_else(told)
        .or_else(|| Some(directory.join("\\")).filter(|directory| !directory.is_empty()))?;
    // `C:` alone is the current directory of the drive
    Some(if root.ends_with(':') {
        root + "\\"
    } else {
        root
    })
}

/// With backslashes, and without one at the end or the prefix for long paths.
fn native(path: &str) -> String {
    let path = path.replace('/', "\\");
    let path = match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned(),
    };
    path.trim_end_matches('\\').to_owned()
}

fn is_absolute(path: &str) -> bool {
    path.starts_with(r"\\") || path.get(1..2) == Some(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_root_of_the_installation() {
        const ROOT: &str = r"C:\Program Files\Netdata";
        for (program, told, root) in [
            // the place counts more than what was told
            (
                r"C:\Program Files\Netdata\usr\bin\netdata.exe",
                Some(r"D:\x"),
                ROOT,
            ),
            (
                r"\\?\C:\Program Files\Netdata\usr\bin\netdata.exe",
                None,
                ROOT,
            ),
            (
                r"C:\Program Files\Netdata\usr\libexec\netdata\plugins.d\go.d.plugin.exe",
                None,
                ROOT,
            ),
            (r"D:\N\Usr\LibExec\Netdata\plugins.d\x.exe", None, r"D:\N"),
            (r"C:\usr\nd\usr\bin\netdata.exe", None, r"C:\usr\nd"),
            (r"C:\usr\bin\netdata.exe", None, r"C:\"),
            (
                r"\\host\share\nd\usr\bin\netdata.exe",
                None,
                r"\\host\share\nd",
            ),
            // elsewhere
            (r"D:\my\x.plugin.exe", Some(ROOT), ROOT),
            (
                r"D:\my\x.plugin.exe",
                Some("C:/Program Files/Netdata/"),
                ROOT,
            ),
            (r"D:\usr\local\tools\x.exe", Some(ROOT), ROOT),
            (r"D:\my\x.plugin.exe", Some(r"E:\"), r"E:\"),
            (r"D:\build\debug\netdata.exe", None, r"D:\build\debug"),
            (r"D:\build\debug\netdata.exe", Some(""), r"D:\build\debug"),
            (
                r"D:\build\debug\netdata.exe",
                Some("usr"),
                r"D:\build\debug",
            ),
            (r"D:\netdata.exe", None, r"D:\"),
        ] {
            assert_eq!(
                root_of(program, told).as_deref(),
                Some(root),
                "{program} {told:?}"
            );
        }
        assert_eq!(root_of("netdata.exe", None), None);
    }
}
