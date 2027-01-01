// SPDX-License-Identifier: GPL-3.0-or-later
//! Which group a program is in by its path.
//!
//! `launchd` starts nearly all processes of a Mac, hundreds of them helpers that nobody knows by name. So a group for each
//! name would say little. Their paths do: an app is a directory `X.app` with all that belongs to it, and what Apple
//! delivers is in places where nobody else can write.

/// What Apple delivers, besides its apps.
const OF_APPLE: [&[u8]; 7] = [
    b"/System/",
    b"/usr/libexec/",
    b"/usr/sbin/",
    b"/usr/bin/",
    b"/sbin/",
    b"/bin/",
    b"/Library/Apple/",
];

/// An app has its own group, also with helpers that are apps themselves. An app within a framework is a helper of that. What
/// is in no bundle and not of Apple has none, and is shown by its name.
pub fn group_of(path: &[u8]) -> Option<&[u8]> {
    let mut framework = None;
    let mut is_driver = false;
    for part in path.split(|byte| *byte == b'/') {
        if let Some(name) = bundle(part, b".framework") {
            // the last one is the one that the program is of
            framework = Some(name);
        } else if let Some(name) = bundle(part, b".app").or_else(|| bundle(part, b".appex"))
            && framework.is_none()
        {
            return Some(name);
        }
        is_driver |= bundle(part, b".dext").is_some();
    }
    let is_of_apple = OF_APPLE.iter().any(|place| path.starts_with(place));
    match framework {
        _ if is_driver => Some(b"driver-extensions"),
        Some(_) if is_of_apple => Some(b"system-frameworks"),
        Some(name) => Some(name),
        None if is_of_apple => Some(b"system-daemons"),
        None => None,
    }
}

fn bundle<'a>(part: &'a [u8], extension: &[u8]) -> Option<&'a [u8]> {
    part.strip_suffix(extension).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_tells_the_group() {
        let contents = "Contents/MacOS/x";
        let cases = [
            (
                "/Applications/My Maker.app/Contents/MacOS/Maker",
                "My Maker",
            ),
            // the outermost app, also around a framework
            (
                "/Applications/A.app/Contents/Frameworks/B.framework/Helpers/C.app/Contents/MacOS/C",
                "A",
            ),
            (
                "/System/Applications/Clock.app/Contents/PlugIns/W.appex/Contents/MacOS/W",
                "Clock",
            ),
            (
                "/System/Library/ExtensionKit/Extensions/Wall.appex/Contents/MacOS/Wall",
                "Wall",
            ),
            (
                "/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder",
                "Finder",
            ),
            // an app of a framework
            (
                "/System/Library/Frameworks/A.framework/Support/B.app/Contents/MacOS/B",
                "system-frameworks",
            ),
            (
                "/Library/Developer/Out.framework/In.framework/Versions/A/B.app/b",
                "In",
            ),
            (
                "/System/Library/DriverExtensions/a.dext/a",
                "driver-extensions",
            ),
            ("/Library/SystemExtensions/1/a.dext/a", "driver-extensions"),
            ("/usr/libexec/logd", "system-daemons"),
            ("/Library/Apple/System/a", "system-daemons"),
            ("/System/Cryptexes/App/usr/libexec/a", "system-daemons"),
        ];
        for (path, group) in cases {
            let found = group_of(path.as_bytes()).map(String::from_utf8_lossy);
            assert_eq!(found.as_deref(), Some(group), "{path}");
        }
        for path in [
            "/usr/local/bin/a",
            "/opt/sbin/a",
            "/a/.app/b",
            "/Applications/apps/x",
            contents,
        ] {
            assert_eq!(group_of(path.as_bytes()), None, "{path}");
        }
    }
}
