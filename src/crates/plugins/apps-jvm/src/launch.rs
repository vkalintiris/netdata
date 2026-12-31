// SPDX-License-Identifier: GPL-3.0-or-later
//! A short name of an application, from the launch target on a `java` command line.
//!
//! The name becomes a chart label, so only the target itself can give it: a JAR file name, a
//! class or a module. Command lines carry secrets; whenever an option is not known well enough to
//! tell where its value ends, there is no name rather than a guess.

const MAX_NAME: usize = 63;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchName {
    pub name: String,
    /// The launcher that reads the line this way has at least this Java version, 0 for any. An
    /// older one may ignore an option and run its value as the main class, so the name is shown
    /// only once the version is known.
    pub min_java: u32,
}

/// `command_line` is `/proc/PID/cmdline` as it is, with its NUL separators.
pub fn launch_name(command_line: &[u8]) -> Option<LaunchName> {
    let text = std::str::from_utf8(command_line.strip_suffix(&[0])?).ok()?;
    let mut args = text.split('\0');
    if args.next()?.rsplit('/').next()? != "java" {
        return None;
    }
    let mut min_java = 0;
    let named = |name: Option<String>, min_java| name.map(|name| LaunchName { name, min_java });
    while let Some(arg) = args.next() {
        if arg == "-jar" {
            let file = args.next().filter(|v| !v.starts_with(['@', '-']))?;
            let base = file.rsplit('/').next()?;
            let (stem, extension) = base.rsplit_once('.')?;
            let jar = extension.eq_ignore_ascii_case("jar").then_some(stem);
            return named(jar.and_then(display_name), min_java);
        }
        let module = match arg {
            "-m" | "--module" => Some(args.next()?),
            _ => arg.strip_prefix("--module="),
        };
        if let Some(module) = module {
            return named(module_name(module), min_java.max(9));
        }
        if !arg.starts_with('-') {
            let class = arg.rsplit('.').next().filter(|_| is_identifier(arg))?;
            return named(display_name(class), min_java);
        }
        if takes_value(arg)? {
            args.next().filter(|v| !v.starts_with(['@', '-']))?;
            if arg == "--enable-native-access" {
                min_java = 17;
            } else if arg != "-cp" && arg != "-classpath" {
                min_java = min_java.max(9);
            }
        }
    }
    None
}

/// Whether the next argument belongs to this option; `None` for an option that is not known.
fn takes_value(option: &str) -> Option<bool> {
    const WITH_VALUE: [&str; 13] = [
        "-cp",
        "-classpath",
        "-p",
        "--class-path",
        "--module-path",
        "--upgrade-module-path",
        "--add-modules",
        "--limit-modules",
        "--add-reads",
        "--add-exports",
        "--add-opens",
        "--patch-module",
        "--enable-native-access",
    ];
    const ALONE: [&str; 20] = [
        "-server",
        "-client",
        "-ea",
        "-da",
        "-esa",
        "-dsa",
        "-enableassertions",
        "-disableassertions",
        "-Xint",
        "-Xcomp",
        "-Xmixed",
        "-Xrs",
        "-Xbatch",
        "-Xnoclassgc",
        "-Xverify:none",
        "-noverify",
        "-verbose",
        "--enable-preview",
        "--show-module-resolution",
        "-showversion",
    ];
    const PREFIXES: [&str; 18] = [
        "-D",
        "-XX:",
        "-Xms",
        "-Xmx",
        "-Xss",
        "-Xmn",
        "-Xlog:",
        "-Xloggc:",
        "-Xbootclasspath/a:",
        "-Xshare:",
        "-javaagent:",
        "-agentlib:",
        "-agentpath:",
        "-verbose:",
        "-ea:",
        "-da:",
        "--illegal-access=",
        "--show-version",
    ];
    if WITH_VALUE.contains(&option) {
        return Some(true);
    }
    let joined = option.split_once('=').is_some_and(|(name, value)| {
        name.starts_with("--") && WITH_VALUE.contains(&name) && !value.is_empty()
    });
    let alone = ALONE.contains(&option) || PREFIXES.iter().any(|p| option.starts_with(p));
    (joined || alone).then_some(false)
}

/// A dotted Java name.
fn is_identifier(text: &str) -> bool {
    text.split('.').all(|part| {
        let mut chars = part.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The module of `module` or `module/main.Class`.
fn module_name(target: &str) -> Option<String> {
    let (module, class) = match target.split_once('/') {
        Some((module, class)) => (module, Some(class)),
        None => (target, None),
    };
    if !is_identifier(module) || class.is_some_and(|c| !is_identifier(c)) {
        return None;
    }
    display_name(module)
}

/// Names that say nothing about the application are left out.
fn display_name(name: &str) -> Option<String> {
    const GENERIC: [&str; 8] = [
        "app",
        "application",
        "main",
        "launcher",
        "jarlauncher",
        "warlauncher",
        "propertieslauncher",
        "java",
    ];
    let safe = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    let usable = !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with(['.', '-', '_'])
        && safe
        && !GENERIC.iter().any(|g| name.eq_ignore_ascii_case(g));
    usable.then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(args: &[&str]) -> Option<(String, u32)> {
        let line: String = args.iter().map(|a| format!("{a}\0")).collect();
        launch_name(line.as_bytes()).map(|l| (l.name, l.min_java))
    }

    #[test]
    fn jar_class_and_module() {
        let found = |n: &str, v| Some((n.to_owned(), v));
        assert_eq!(
            name(&[
                "/opt/jdk/bin/java",
                "-Xms32m",
                "-Dx=-jar fake.jar",
                "--add-opens",
                "java.base/java.lang=ALL-UNNAMED",
                "-cp",
                "dir with space:other",
                "com.shop.OrdersServer",
                "-jar",
                "argument.jar"
            ]),
            found("OrdersServer", 9)
        );
        assert_eq!(
            name(&[
                "java",
                "-javaagent:a.jar",
                "-jar",
                "/p/orders-api-2.1.jar",
                "x.jar"
            ]),
            found("orders-api-2.1", 0)
        );
        assert_eq!(
            name(&["java", "--class-path=lib", "com.shop.Runner", "@f"]),
            found("Runner", 0)
        );
        assert_eq!(
            name(&["java", "-p", "mods", "-m", "shop.orders/shop.Main"]),
            found("shop.orders", 9)
        );
        assert_eq!(
            name(&["java", "--module=shop.orders"]),
            found("shop.orders", 9)
        );
        assert_eq!(
            name(&[
                "java",
                "--enable-native-access",
                "ALL-UNNAMED",
                "-m",
                "shop.orders"
            ]),
            found("shop.orders", 17)
        );
        assert_eq!(
            name(&["java", "-jar", &format!("{}.jar", "a".repeat(63))]).map(|n| n.0.len()),
            Some(63)
        );
    }

    #[test]
    fn no_name_rather_than_a_secret() {
        let long = format!("{}.jar", "a".repeat(64));
        for args in [
            &["java", "-jar", long.as_str()][..],
            &["java", "-jar", "app.jar", "secret"],
            &["java", "-jar", "-Dc=/p/Secret.jar", "orders.jar"],
            &["java", "org.example.Main", "secret"],
            &["java", "org.springframework.boot.loader.launch.JarLauncher"],
            &["java", "@launch.args", "-jar", "x.jar"],
            &["java", "-classpath", "@options", "secret"],
            &["java", "-jar", "@folder/name.jar"],
            &["java", "-jar", "bad'\nvalue.jar"],
            &["java", "--unknown", "secret", "org.example.Real"],
            &["java", "--module=bad/path/Name"],
            &["java", "src/Example.java", "secret"],
            &["java", "Example.java", "secret"],
            &["java", "-cp", "secret"],
            &["java", "-jar"],
            &["java"],
            &["notjava", "Secret"],
        ] {
            assert_eq!(name(args), None, "{args:?}");
        }
        assert_eq!(launch_name(b"java\0MyClass"), None);
        assert_eq!(launch_name(b""), None);
    }
}
