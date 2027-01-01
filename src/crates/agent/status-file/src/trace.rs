// SPDX-License-Identifier: GPL-3.0-or-later
//! Stack traces, as text in the form of the C daemon: `#0 function [netdata+1a2b] (file.rs:12)`.
//!
//! A dying process cannot look up names: that reads the debug information, with memory and locks. It writes
//! addresses, relative to their module, and the build id of each module ([`Tracer`]). The next start adds
//! the names where its modules are the same builds (`resolve`). Elsewhere, such as for a panic, the names are
//! looked up at once ([`here`]).
//!
//! On Windows the build id is that of the PDB file, as the directories of a symbol store have it, and the names need that
//! file beside the program. Without it a trace keeps its addresses, and whoever has the PDB of the release names them:
//! `llvm-symbolizer --relative-address --obj=netdata.exe 0x1a2b`, or `ln netdata+1a2b` in WinDbg.
//!
//! Addresses are written without `0x`: what has it does not count when reports are compared, and here they are what
//! tells two crashes of one build apart.

use std::fmt::{self, Write as _};

use crate::status::{TRACE_MAX, cut};
use crate::system::{modules, walk};

/// The most frames of a trace, as in C.
pub(crate) const FRAMES_MAX: usize = 50;
/// The longest function name kept: names of generic code can be longer than the whole trace.
const NAME_MAX: usize = 160;
const TRUNCATED: &str = "... (truncated)";
const BUILD_ID: &str = "build-id ";

/// Writes into a fixed buffer, dropping the line that does not fit.
struct Buffer<'a> {
    out: &'a mut [u8],
    used: usize,
}

impl fmt::Write for Buffer<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.used.checked_add(text.len()).ok_or(fmt::Error)?;
        self.out
            .get_mut(self.used..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.used = end;
        Ok(())
    }
}

impl<'a> Buffer<'a> {
    /// Adds what `write` writes, or nothing of it.
    fn line(&mut self, write: impl FnOnce(&mut Self) -> fmt::Result) -> bool {
        let before = self.used;
        let fits = write(self).is_ok();
        if !fits {
            self.used = before;
        }
        fits
    }

    fn text(self) -> &'a str {
        let out: &'a [u8] = self.out;
        out.get(..self.used)
            .and_then(|used| std::str::from_utf8(used).ok())
            .unwrap_or_default()
    }
}

/// A program or a shared library, as it is in memory.
pub(crate) struct Module {
    /// Without directories, which may tell who built or installed it. The program is `netdata`.
    pub(crate) name: String,
    /// What the addresses of its file are shifted by.
    pub(crate) base: u64,
    /// Its code, as addresses in memory.
    pub(crate) code: Vec<(u64, u64)>,
    /// In hexadecimal, empty when it has none.
    pub(crate) build_id: String,
}

/// What the writer of a crash needs for a trace: the modules of the process, listed before any crash.
pub struct Tracer {
    modules: Vec<Module>,
}

impl Default for Tracer {
    fn default() -> Self {
        Self::new()
    }
}

impl Tracer {
    /// Lists the modules and walks the stack once, so that what the unwinder sets up at its first use is done.
    pub fn new() -> Self {
        let tracer = Self { modules: modules() };
        walk(|_| true);
        tracer
    }

    /// The module of an address, its index and the address within it.
    fn place(&self, address: u64) -> Option<(usize, &Module, u64)> {
        self.modules.iter().enumerate().find_map(|(i, module)| {
            let inside = |(start, end): &(u64, u64)| (*start..*end).contains(&address);
            module
                .code
                .iter()
                .any(inside)
                .then(|| (i, module, address.wrapping_sub(module.base)))
        })
    }

    /// The trace of a thread that was stopped at `pc`, with the addresses that its calls `below` return to. It makes only
    /// system calls and takes no memory.
    pub(crate) fn write_raw<'a>(&self, pc: u64, below: &[u64], out: &'a mut [u8]) -> &'a str {
        let mut buffer = Buffer { out, used: 0 };
        // the modules of the frames, one bit each
        let mut used: u64 = 1;
        let addresses = std::iter::once(pc)
            .chain(below.iter().copied().filter(|address| *address != 0))
            .take(FRAMES_MAX);
        for (number, address) in addresses.enumerate() {
            let place = self.place(address);
            let fits = buffer.line(|b| match &place {
                Some((_, module, offset)) => {
                    writeln!(b, "#{number} {}+{offset:x}", module.name)
                }
                None => writeln!(b, "#{number} {address:x}"),
            });
            if !fits {
                break;
            }
            if let Some((index, ..)) = place {
                used |= 1u64.checked_shl(index as u32).unwrap_or(0);
            }
        }
        // the program is always told: it says which build this is
        for (index, module) in self.modules.iter().enumerate().take(64) {
            if used & (1 << index) != 0 && !module.build_id.is_empty() {
                buffer.line(|b| writeln!(b, "{BUILD_ID}{} {}", module.name, module.build_id));
            }
        }
        buffer.text().trim_end()
    }
}

/// A name without the arguments of generic types and functions: they are longer than the rest, and file and line say
/// where it is. The `<` that starts `<type as trait>::function` stays.
fn short(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let (mut depth, mut before) = (0usize, ' ');
    for c in name.chars() {
        // the `>` of an arrow closes nothing
        let closes = c == '>' && before != '-';
        if depth > 0 {
            depth += usize::from(c == '<');
            depth -= usize::from(closes);
        } else if c == '<' && !matches!(before, ' ' | '<' | '(' | '[' | '&') {
            depth = 1;
            if out.ends_with("::") {
                out.truncate(out.len() - 2);
            }
        } else {
            out.push(c);
        }
        before = c;
    }
    out
}

/// One frame with what is known of it.
struct Frame<'a> {
    /// `module+offset`, or an address outside all modules.
    place: &'a str,
    function: Option<String>,
    file: Option<String>,
    line: u32,
}

/// The names of the functions at `address`, more than one where the compiler inlined.
fn symbols(address: u64, mut symbol: impl FnMut(Option<String>, Option<String>, u32)) {
    backtrace::resolve(address as usize as *mut std::ffi::c_void, |found| {
        let name = found.name().map(|name| short(&format!("{name:#}")));
        let file = found.filename().map(|file| source(&file.to_string_lossy()));
        symbol(name, file, found.lineno().unwrap_or(0));
    });
}

/// The path of a source file, from the part that does not tell where it was built.
fn source(path: &str) -> String {
    // a path of Windows can have both separators
    let path = &path.replace('\\', "/");
    // of a dependency: `name-version/src/...`
    if let Some((_, rest)) = path.split_once("/registry/src/") {
        return rest
            .split_once('/')
            .map_or(rest, |(_, rest)| rest)
            .to_owned();
    }
    // of the standard library
    if let Some(at) = path.find("/library/") {
        return path.get(at + 1..).unwrap_or(path).to_owned();
    }
    // of the C runtime of Windows, whose paths some linkers put below the directory of the build
    if let Some(at) = path.find("/minkernel/") {
        return path.get(at + 1..).unwrap_or(path).to_owned();
    }
    if let Some((_, rest)) = path.split_once("/src/crates/") {
        return format!("src/crates/{rest}");
    }
    if let Some(at) = path.rfind("/src/") {
        return path.get(at + 1..).unwrap_or(path).to_owned();
    }
    // of other absolute paths, those of Windows too, the name of the file
    let is_absolute = path.starts_with('/') || path.get(1..3) == Some(":/");
    match path.rsplit_once('/') {
        Some((_, name)) if is_absolute => name.to_owned(),
        _ => path.clone(),
    }
}

/// Numbers and joins the frames, as many as fit, then `footer`.
fn text(frames: &[Frame<'_>], footer: &str) -> String {
    let room = TRACE_MAX.saturating_sub(footer.len() + 1 + TRUNCATED.len() + 1);
    let mut out = String::new();
    for (number, frame) in frames.iter().enumerate() {
        let mut line = match &frame.function {
            Some(name) if name.len() > NAME_MAX => {
                format!("#{number} {}... [{}]", cut(name, NAME_MAX), frame.place)
            }
            Some(name) => format!("#{number} {name} [{}]", frame.place),
            None => format!("#{number} {}", frame.place),
        };
        if let Some(file) = &frame.file {
            let _ = match frame.line {
                0 => write!(line, " ({file})"),
                n => write!(line, " ({file}:{n})"),
            };
        }
        if out.len() + line.len() + 1 > room {
            out.push_str(TRUNCATED);
            out.push('\n');
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str(footer);
    out.trim_end().to_owned()
}

/// Adds the names to a trace of addresses, where a module of it is the same build as one that is loaded now. `None`
/// when `trace` is not a trace of addresses, or nothing of it can be named.
pub(crate) fn resolve(trace: &str) -> Option<String> {
    let lines = trace.lines();
    let ids: Vec<(&str, &str)> = lines
        .clone()
        .filter_map(|line| line.strip_prefix(BUILD_ID)?.rsplit_once(' '))
        .collect();
    if ids.is_empty() {
        return None;
    }
    let loaded = modules();
    // the address in memory of `module+offset`, if this process has that build
    let address = |place: &str| {
        let (name, offset) = place.rsplit_once('+')?;
        let id = ids.iter().find(|(module, _)| *module == name)?.1;
        let module = loaded.iter().find(|m| m.name == name && m.build_id == id)?;
        u64::from_str_radix(offset, 16)
            .ok()?
            .checked_add(module.base)
    };
    let mut frames = Vec::new();
    let mut named = false;
    for line in lines.clone().filter(|line| line.starts_with('#')) {
        let (number, place) = line.split_once(' ')?;
        let before = frames.len();
        if let Some(address) = address(place) {
            // all but the interrupted instruction are where a call returns to, and the lookup steps back into the call
            let address = address.saturating_add(u64::from(number == "#0"));
            symbols(address, |function, file, line| {
                named |= function.is_some();
                frames.push(Frame {
                    place,
                    function,
                    file,
                    line,
                });
            });
        }
        if frames.len() == before {
            frames.push(Frame {
                place,
                function: None,
                file: None,
                line: 0,
            });
        }
    }
    backtrace::clear_symbol_cache();
    let footer: Vec<&str> = lines.filter(|line| line.starts_with(BUILD_ID)).collect();
    named.then(|| text(&frames, &footer.join("\n")))
}

/// What only brings an error to where its stack trace is taken: the panic of the standard library by name, the logger
/// of a fatal error by file, as the names of our builds have no paths.
const MACHINERY_NAMES: [&str; 6] = [
    "core::panicking::",
    "std::panicking::begin_panic",
    "std::panicking::panic_handler",
    "std::panicking::panic_with_hook",
    "std::panicking::rust_panic_with_hook",
    "__rustc::rust_begin_unwind",
];
const MACHINERY_FILES: [&str; 4] = [
    "src/crates/agent/log/src/logger.rs",
    "tracing-core-",
    "tracing-subscriber-",
    // the macros of its events; `tracing` itself also wraps futures, deep in a stack
    "tracing-0.1.",
];

/// Where the sources of the daemon are, as [`source`] writes them.
const OWN_SOURCES: &str = "(src/crates/";
/// Those that only bring an error to where it is recorded.
const RECORDING: [&str; 2] = [
    "(src/crates/agent/log/",
    "(src/crates/agent/status-file/src/windows/",
];

/// The stack trace of the calling thread, from where a panic or a fatal error came. Not for signal handlers.
pub fn here() -> String {
    let mut addresses = Vec::new();
    walk(|address| {
        addresses.push(address);
        address != 0 && addresses.len() < 2 * FRAMES_MAX
    });
    let loaded = Tracer { modules: modules() };
    let places: Vec<String> = addresses
        .iter()
        .map(|address| match loaded.place(*address) {
            Some((_, module, offset)) => format!("{}+{offset:x}", module.name),
            None => format!("{address:x}"),
        })
        .collect();
    let mut frames = Vec::new();
    for (address, place) in addresses.iter().zip(&places).filter(|(a, _)| **a != 0) {
        let before = frames.len();
        symbols(*address, |function, file, line| {
            frames.push(Frame {
                place,
                function,
                file,
                line,
            });
        });
        if frames.len() == before {
            frames.push(Frame {
                place,
                function: None,
                file: None,
                line: 0,
            });
        }
    }
    let machinery = |frame: &Frame<'_>| {
        let name = frame.function.as_deref().unwrap_or_default();
        let file = frame.file.as_deref().unwrap_or_default();
        MACHINERY_NAMES.iter().any(|m| name.starts_with(m))
            || MACHINERY_FILES.iter().any(|m| file.starts_with(m)) && !file.contains("instrument")
    };
    let from = frames
        .iter()
        .rposition(machinery)
        .map_or(0, |last| last + 1);
    let kept = frames.get(from..).filter(|kept| !kept.is_empty());
    let kept = kept.unwrap_or(&frames);
    let footer = loaded
        .modules
        .first()
        .filter(|program| !program.build_id.is_empty())
        .map(|program| format!("{BUILD_ID}{} {}", program.name, program.build_id));
    text(
        kept.get(..kept.len().min(FRAMES_MAX)).unwrap_or(kept),
        &footer.unwrap_or_default(),
    )
}

/// The name of the function in a line of a trace.
fn name_in(line: &str) -> Option<&str> {
    let (number, rest) = line.split_once(' ')?;
    let (name, _) = rest.split_once(" [")?;
    number.starts_with('#').then_some(name)
}

/// The first function of the daemon in a trace with names, below the logger and the hook of panics; empty when there is none.
pub fn root_function(trace: &str) -> &str {
    let panicked = |line: &&str| {
        name_in(line).is_some_and(|name| MACHINERY_NAMES.iter().any(|m| name.starts_with(m)))
    };
    let after_panic = trace.lines().rfind(panicked);
    trace
        .lines()
        .skip_while(|line| after_panic.is_some_and(|last| *line != last))
        .filter(|line| line.contains(OWN_SOURCES) && !RECORDING.iter().any(|r| line.contains(r)))
        .find_map(name_in)
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[inline(never)]
    fn outer(out: &mut [u8], tracer: &Tracer) -> String {
        // as if a signal had interrupted the walk at its caller
        let mut frames = Vec::new();
        walk(|address| {
            frames.push(address);
            true
        });
        let below: Vec<u64> = frames.into_iter().filter(|a| *a != 0).collect();
        let pc = below.first().copied().unwrap_or(0);
        tracer
            .write_raw(pc, below.get(1..).unwrap_or_default(), out)
            .to_owned()
    }

    #[test]
    fn a_trace_of_addresses_gets_names_from_the_same_build() {
        let tracer = Tracer::new();
        let mut out = vec![0; TRACE_MAX];
        let text = outer(&mut out, &tracer);
        assert!(text.starts_with("#0 netdata+"), "{text}");
        assert!(
            text.contains("\nbuild-id netdata ") || !text.contains("build-id"),
            "{text}"
        );
        if !text.contains("build-id netdata ") {
            // test programs may be linked without one
            return;
        }
        let named = resolve(&text).unwrap_or_default();
        if cfg!(windows) && !named.contains("outer [") {
            // the PDB is not beside the program
            return;
        }
        // builds with line tables only have names without the module
        assert!(named.contains("outer [netdata+"), "{named}");
        assert!(
            named.contains("(src/crates/agent/status-file/src/trace.rs:"),
            "{named}"
        );
        let other = text.replace("build-id netdata ", "build-id netdata 00");
        assert!(resolve(&other).is_none_or(|t| !t.contains("outer [")));
        assert_eq!(resolve(&named), None, "names are added once");
    }

    #[test]
    fn a_small_buffer_keeps_whole_lines() {
        let tracer = Tracer::new();
        let mut out = [0; 40];
        let text = outer(&mut out, &tracer);
        for line in text.lines() {
            assert!(
                line.starts_with('#') || line.starts_with(BUILD_ID),
                "{line}"
            );
        }
    }

    #[test]
    fn a_long_trace_is_cut_at_a_frame() {
        let frames: Vec<Frame<'_>> = (0..100)
            .map(|_| Frame {
                place: "netdata+1",
                function: Some("x".repeat(500)),
                file: None,
                line: 0,
            })
            .collect();
        let text = text(&frames, "build-id netdata ab");
        assert!(text.len() <= TRACE_MAX);
        assert!(
            text.ends_with("... [netdata+1]\n... (truncated)\nbuild-id netdata ab"),
            "{text}"
        );
    }

    #[test]
    fn paths_do_not_tell_where_it_was_built() {
        for (path, short) in [
            (
                "/home/u/.cargo/registry/src/index-1/tokio-1.2.0/src/rt.rs",
                "tokio-1.2.0/src/rt.rs",
            ),
            ("/rustc/abc/library/std/src/rt.rs", "library/std/src/rt.rs"),
            (
                "/home/u/netdata/src/crates/agent/a/src/x.rs",
                "src/crates/agent/a/src/x.rs",
            ),
            (
                r"D:\u\.cargo\registry\src\index-1\tokio-1.2.0\src\rt.rs",
                "tokio-1.2.0/src/rt.rs",
            ),
            (r"/rustc/abc\library\std\src\rt.rs", "library/std/src/rt.rs"),
            ("/build/glibc/nptl/x.c", "x.c"),
            (r"D:\a\zstd\x.c", "x.c"),
            ("./signal/raise.c", "./signal/raise.c"),
        ] {
            assert_eq!(source(path), short);
        }
    }

    #[test]
    fn the_root_function_is_ours() {
        let trace = "#0 memcpy [libc.so.6+1] (a.c:1)\n#1 begin [netdata+2] (src/crates/agent/log/src/fatal.rs:1)\n\
                     #2 netdata+3\n#3 drop [netdata+4] (src/crates/agent/sqlite/src/db.rs:1)";
        assert_eq!(root_function(trace), "drop");
        assert_eq!(root_function("nothing"), "");
        // an abort of a panic that cannot unwind, on Windows
        let trace = "#0 on_abort [netdata+1] (src/crates/agent/status-file/src/windows/crash.rs:1)\n\
                     #1 hook [netdata+2] (src/crates/agent/netdatad/src/start.rs:1)\n\
                     #2 core::panicking::panic_nounwind [netdata+3] (library/core/src/panicking.rs:1)\n\
                     #3 run [netdata+4] (src/crates/agent/sqlite/src/db.rs:1)";
        assert_eq!(root_function(trace), "run");
    }

    #[test]
    fn names_lose_their_generic_arguments() {
        for (name, shortened) in [
            ("wait<()>", "wait"),
            ("read_volatile::<u64>", "read_volatile"),
            ("{closure#0}<a::B<fn() -> u8>, ()>", "{closure#0}"),
            (
                "<alloc::boxed::Box<dyn Fn()> as core::ops::FnOnce<()>>::call_once",
                "<alloc::boxed::Box as core::ops::FnOnce>::call_once",
            ),
            ("<<a::B<u8>>::C>::f", "<<a::B>::C>::f"),
        ] {
            assert_eq!(short(name), shortened);
        }
    }
}
