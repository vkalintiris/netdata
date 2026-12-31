// SPDX-License-Identifier: GPL-3.0-or-later
//! Puts the CO-RE programs into the plugin. They come as headers of C (`<subject>.skel.h`, made by `bpftool`), each with an ELF file as a string
//! literal. `NETDATA_EBPF_CORE_HEADERS` names their directory; without it the plugin has only the legacy programs, which are files beside it.

use std::{
    env,
    error::Error,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

const VARIABLE: &str = "NETDATA_EBPF_CORE_HEADERS";

const SUBJECTS: [&str; 12] = [
    "disk",
    "filesystem",
    "hardirq",
    "mdflush",
    "mount",
    "oomkill",
    "process",
    "shm",
    "softirq",
    "swap",
    "sync",
    "vfs",
];

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed={VARIABLE}");
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let mut list = String::from("[\n");
    if let Some(headers) = env::var_os(VARIABLE).filter(|dir| !dir.is_empty()) {
        for subject in SUBJECTS {
            let header = Path::new(&headers).join(format!("{subject}.skel.h"));
            println!("cargo::rerun-if-changed={}", header.display());
            let text = fs::read_to_string(&header)
                .map_err(|error| format!("{}: {error}", header.display()))?;
            let program = elf_file(&text)
                .ok_or_else(|| format!("{}: no eBPF programs in it", header.display()))?;
            let file = out.join(format!("{subject}.o"));
            fs::write(&file, program)?;
            writeln!(list, "    ({subject:?}, include_bytes!({file:?})),")?;
        }
    }
    list.push_str("]\n");
    fs::write(out.join("core_files.rs"), list)?;
    Ok(())
}

/// The bytes of the literal in the function `<subject>_bpf__elf_bytes`.
fn elf_file(header: &str) -> Option<Vec<u8>> {
    let body = header.split_once("elf_bytes(size_t *sz)\n{")?.1;
    let literal = body.split_once('"')?.1;
    let mut bytes = Vec::new();
    let mut rest = literal.bytes().peekable();
    loop {
        match rest.next()? {
            b'"' => break,
            b'\\' => match rest.next()? {
                b'\n' => {}
                b'x' => {
                    let digits = [rest.next()?, rest.next()?];
                    bytes.push(u8::from_str_radix(str::from_utf8(&digits).ok()?, 16).ok()?);
                }
                first @ b'0'..=b'7' => {
                    let mut value = u32::from(first - b'0');
                    for _ in 0..2 {
                        let Some(digit) = rest.next_if(|c| matches!(c, b'0'..=b'7')) else {
                            break;
                        };
                        value = value * 8 + u32::from(digit - b'0');
                    }
                    bytes.push(value.try_into().ok()?);
                }
                _ => return None,
            },
            byte => bytes.push(byte),
        }
    }
    bytes.starts_with(b"\x7fELF").then_some(bytes)
}
