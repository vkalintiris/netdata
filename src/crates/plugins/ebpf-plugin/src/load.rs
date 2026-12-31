// SPDX-License-Identifier: GPL-3.0-or-later
//! Brings programs and maps into the kernel. They stay there as long as [`Loaded`] lives.

use aya::{
    Btf, Ebpf, EbpfError, EbpfLoader,
    programs::{Program, ProgramError},
};

use crate::{
    kernel::{self, Kernel},
    points::{Choice, Hook, Point},
};

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("the kernel or the loader refuses the file")]
    File(#[from] EbpfError),
    #[error("cannot attach {program}")]
    Attach {
        program: String,
        source: AttachError,
    },
    #[error("nothing could be attached")]
    Nothing,
}

#[derive(Debug, thiserror::Error)]
pub enum AttachError {
    #[error("the file has no such program")]
    NoSuchProgram,
    #[error("the program is of a kind that does not fit its place")]
    WrongKind,
    #[error("the kernel does not describe its types")]
    NoBtf,
    #[error(transparent)]
    Kernel(#[from] ProgramError),
}

pub struct Loaded {
    pub ebpf: Ebpf,
    /// The programs that run, with the place that was taken.
    pub attached: Vec<String>,
    /// Optional points that this kernel does not have, with the reason for each alternative.
    pub skipped: Vec<(String, AttachError)>,
}

/// `sizes` replaces the numbers of entries that the file gives to its maps. `btf` describes the types of the running kernel: CO-RE files need
/// it, others work without.
pub fn load(
    bytes: &[u8],
    points: &[Point],
    sizes: &[(&str, u32)],
    btf: Option<&Btf>,
    kernel: &Kernel,
) -> Result<Loaded, LoadError> {
    let mut loader = EbpfLoader::new();
    loader.btf(btf);
    for (map, entries) in sizes {
        loader.map_max_entries(map, *entries);
    }
    let mut loaded = Loaded {
        ebpf: loader.load(bytes)?,
        attached: Vec::new(),
        skipped: Vec::new(),
    };
    for point in points {
        loaded.attach(point, btf, kernel)?;
    }
    if loaded.attached.is_empty() {
        Err(LoadError::Nothing)
    } else {
        Ok(loaded)
    }
}

impl Loaded {
    fn attach(
        &mut self,
        point: &Point,
        btf: Option<&Btf>,
        kernel: &Kernel,
    ) -> Result<(), LoadError> {
        let mut refused = Vec::new();
        for choice in &point.one_of {
            let mut distance = 0;
            let place = match choice.hook {
                Hook::Function(name) | Hook::Tracepoint { name, .. } => name.to_owned(),
                Hook::Syscall(call) => kernel.syscall_function(call),
                Hook::Part(function) => {
                    // most kernels did not split it
                    let Some(part) = kernel::part_of(function) else {
                        continue;
                    };
                    distance = part;
                    kernel::CODE_START.to_owned()
                }
            };
            let name = match choice.hook {
                Hook::Part(function) => format!("{} at a part of {function}", choice.program),
                _ => format!("{} at {place}", choice.program),
            };
            match attach(&mut self.ebpf, choice, &place, distance, btf) {
                Ok(()) => {
                    self.attached.push(name);
                    return Ok(());
                }
                Err(error) => refused.push((name, error)),
            }
        }
        if point.required
            && let Some((program, source)) = refused.pop()
        {
            return Err(LoadError::Attach { program, source });
        }
        self.skipped.append(&mut refused);
        Ok(())
    }
}

fn attach(
    ebpf: &mut Ebpf,
    choice: &Choice,
    place: &str,
    distance: u64,
    btf: Option<&Btf>,
) -> Result<(), AttachError> {
    let program = ebpf
        .program_mut(choice.program)
        .ok_or(AttachError::NoSuchProgram)?;
    // One program may serve several places, but is loaded once.
    let is_loaded = program.fd().is_ok();
    match (program, choice.hook) {
        (Program::KProbe(program), Hook::Function(_) | Hook::Part(_) | Hook::Syscall(_)) => {
            if !is_loaded {
                program.load()?;
            }
            program.attach(place, distance)?;
        }
        (Program::TracePoint(program), Hook::Tracepoint { category, name }) => {
            if !is_loaded {
                program.load()?;
            }
            program.attach(category, name)?;
        }
        (Program::FEntry(program), Hook::Function(_) | Hook::Syscall(_)) => {
            program.load(place, btf.ok_or(AttachError::NoBtf)?)?;
            program.attach()?;
        }
        (Program::FExit(program), Hook::Function(_) | Hook::Syscall(_)) => {
            program.load(place, btf.ok_or(AttachError::NoBtf)?)?;
            program.attach()?;
        }
        _ => return Err(AttachError::WrongKind),
    }
    Ok(())
}
