// SPDX-License-Identifier: GPL-3.0-or-later
//! The processor time of the threads and runtimes, by kind.

use nd_base::Algorithm;

use super::*;

#[test]
fn the_time_of_a_kind_of_thread_never_goes_back() {
    let mut daemon = daemon(false);
    daemon.collect(0, &Figures::default(), None);
    assert_eq!(daemon.value("netdata.thread_cpu_collectors", "user"), 10);
    assert_eq!(daemon.value("netdata.thread_cpu_main", "system"), 50);
    let label = daemon.chart("netdata.thread_cpu_main");
    assert_eq!(label.label("subsystem"), Some("main"));
    assert_eq!(
        label.dimension("user").unwrap().algorithm,
        Algorithm::Incremental
    );

    // the collector ended, and another thread of its kind started with its number
    *daemon.process.0.lock().unwrap() = vec![(1, "netdata", 101, 50), (2, "P[tc]", 3, 0)];
    daemon.collect(1, &Figures::default(), None);
    assert_eq!(daemon.value("netdata.thread_cpu_collectors", "user"), 13);
    assert_eq!(daemon.value("netdata.thread_cpu_main", "user"), 101);

    // the system does not answer once: nothing is lost, and nothing counts twice
    let threads = std::mem::take(&mut *daemon.process.0.lock().unwrap());
    daemon.collect(2, &Figures::default(), None);
    *daemon.process.0.lock().unwrap() = threads;
    daemon.collect(3, &Figures::default(), None);
    assert_eq!(daemon.value("netdata.thread_cpu_main", "user"), 101);
}

#[test]
fn a_thread_belongs_to_the_subsystem_of_its_name() {
    let expected = [
        ("DBENGINE", "storage"),
        ("METASYNC", "metadata"),
        ("TRAIN[0]", "ml"),
        ("STREAM[1]", "streaming"),
        ("P[proc netdev]", "collectors"),
        ("WORKER", "runtime"),
        ("tokio-rt-worker", "runtime"),
        ("netdata", "main"),
        ("strange", "other"),
        ("WEB[3]", "web"),
        ("WEBLIGHT[0]", "web"),
        ("ACLKQRY", "cloud"),
        ("ACLKSYNC", "cloud"),
        ("STATSD_FLUSH", "collectors"),
        ("LOG[files]", "logging"),
    ];
    for (name, subsystem) in expected {
        assert_eq!(subsystem_of(name), subsystem, "{name}");
    }
}

/// The names that the sources of the daemon give to threads: the literals next to the calls that make threads, up to
/// their closures. Names start with two capitals, which parts and options do not. A name that only a variable holds
/// at the call is not found.
#[cfg(unix)]
fn names_in_sources() -> Vec<String> {
    const CALLS: [&str; 6] = [
        "thread_name(",
        "thread::Builder::new()",
        "parts.thread(",
        "parts.ticking(",
        "Workers::new(",
        "Pool::new(",
    ];
    fn sources(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_dir() && name != "tests" && name != "target" {
                sources(&path, found);
            } else if name != "tests.rs" && path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                // the tests of a file come last
                let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap_or("");
                let is_name = |l: &&str| {
                    l.starts_with("P[")
                        || l.chars().take_while(char::is_ascii_uppercase).count() > 1
                };
                for call in CALLS {
                    for after in code.split(call).skip(1) {
                        let window = after.split(['|', ';']).next().unwrap_or("");
                        let literals = window.split('"').skip(1).step_by(2);
                        let names = literals.map(|l| l.strip_prefix('&').unwrap_or(l));
                        found.extend(names.filter(is_name).map(str::to_owned));
                    }
                }
                // the member of a collector's description
                for after in code.split("thread: \"").skip(1) {
                    let name = after.split('"').next();
                    found.extend(name.filter(is_name).map(str::to_owned));
                }
            }
        }
    }
    let mut found = Vec::new();
    sources(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".."),
        &mut found,
    );
    found.sort();
    found.dedup();
    found
}

// it reads the sources, which the machine of Windows does not have
#[cfg(unix)]
#[test]
fn every_thread_of_the_daemon_has_a_subsystem() {
    let names = names_in_sources();
    // the search still sees the calls
    for known in ["ACLKQRY", "DBENGINE", "METASYNC", "STATSD_FLUSH", "WEB"] {
        assert!(names.iter().any(|n| n == known), "{known} in {names:?}");
    }
    let unknown: Vec<&String> = names
        .iter()
        .filter(|n| subsystem_of(n) == "other")
        .collect();
    assert!(
        unknown.is_empty(),
        "threads without a subsystem: {unknown:?}"
    );
}

#[test]
fn a_runtime_tells_its_figures() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .build()
        .unwrap();
    let figures = Runtime::of("test", runtime.handle());
    assert_eq!((figures.name, figures.workers), ("test", 2));
}
