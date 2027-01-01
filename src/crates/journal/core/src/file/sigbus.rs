#![allow(dead_code)]

#[cfg(unix)]
use crate::error::JournalError;
use crate::error::Result;
#[cfg(unix)]
use std::sync::OnceLock;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[cfg(unix)]
static SIGBUS_OCCURRED: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static HANDLER_INSTALLED: OnceLock<i32> = OnceLock::new();

/// Read before the handler is installed, because `sysconf` is not async-signal-safe.
#[cfg(unix)]
static PAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

/// Lets the program go on when a mapped file became shorter or cannot be read: the page that
/// failed is replaced with zeros. Any other SIGBUS ends the program, as it does without a handler.
#[cfg(unix)]
extern "C" fn sigbus_handler(
    _sig: libc::c_int,
    info: *mut libc::siginfo_t,
    context: *mut libc::c_void,
) {
    // SAFETY: the kernel passes valid siginfo and context pointers, and only async-signal-safe
    // functions and traps of the kernel are called. The page that is replaced is one that the kernel could not provide.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let info = &*info;
        let address = info.si_addr() as usize;
        if !is_missing_page(info.si_code, address, context) || !replace_page(address) {
            libc::signal(libc::SIGBUS, libc::SIG_DFL);
            libc::raise(libc::SIGBUS);
            return;
        }
    }
    SIGBUS_OCCURRED.store(true, Ordering::Relaxed);
}

#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
fn is_missing_page(code: libc::c_int, _: usize, _: *mut libc::c_void) -> bool {
    code == libc::BUS_ADRERR
}

/// FreeBSD reports an access past the end of a mapped file as `BUS_OBJERR`.
#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "macos"))
))]
fn is_missing_page(code: libc::c_int, _: usize, _: *mut libc::c_void) -> bool {
    code == libc::BUS_ADRERR || code == libc::BUS_OBJERR
}

/// macOS gives a SIGBUS of a memory access the code 1 (`BUS_ADRALN`), whether the page is past the
/// end of its file, the mapping forbids the access, or the address is not aligned. The record of
/// the processor and the protection of the page tell them apart: a page that cannot be provided
/// is one whose mapping allows what was tried.
#[cfg(target_os = "macos")]
fn is_missing_page(code: libc::c_int, address: usize, context: *mut libc::c_void) -> bool {
    if !matches!(code, libc::BUS_ADRALN | libc::BUS_ADRERR | libc::BUS_OBJERR) {
        return false;
    }
    // SAFETY: the context is the one that the kernel gave the handler.
    let Some(access) = (unsafe { tried_access(context) }) else {
        return false;
    };
    protection(address).is_some_and(|allowed| allowed & access == access)
}

/// What the instruction tried: to read or to write data. `None` for a fault of alignment or of
/// fetching an instruction, which no other page can heal.
///
/// # Safety
/// `context` must be the third argument of a signal handler.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
unsafe fn tried_access(context: *mut libc::c_void) -> Option<libc::vm_prot_t> {
    // SAFETY: see above.
    let syndrome = unsafe {
        (*(*context.cast::<libc::ucontext_t>()).uc_mcontext)
            .__es
            .__esr
    };
    // `ESR_EL1`: bits 26..32 are the class, 0x24 a data abort from a program; bits 0..6 the fault,
    // 0x21 alignment; bit 6 is set for a write
    if syndrome >> 26 != 0x24 || syndrome & 0x3f == 0x21 {
        return None;
    }
    Some(if syndrome & (1 << 6) != 0 {
        libc::VM_PROT_WRITE
    } else {
        libc::VM_PROT_READ
    })
}

/// As above. The error code of a page fault has bit 1 set for a write and bit 4 for a fetch.
///
/// # Safety
/// `context` must be the third argument of a signal handler.
#[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
unsafe fn tried_access(context: *mut libc::c_void) -> Option<libc::vm_prot_t> {
    // SAFETY: see above.
    let error = unsafe {
        (*(*context.cast::<libc::ucontext_t>()).uc_mcontext)
            .__es
            .__err
    };
    if error & (1 << 4) != 0 {
        return None;
    }
    Some(if error & (1 << 1) != 0 {
        libc::VM_PROT_WRITE
    } else {
        libc::VM_PROT_READ
    })
}

/// The protection of the mapping that holds `address`. Asking is a message to the kernel, which
/// takes no lock and no memory of this program.
#[cfg(target_os = "macos")]
fn protection(address: usize) -> Option<libc::vm_prot_t> {
    // `<mach/vm_region.h>`: `VM_REGION_BASIC_INFO_64`, whose record of 9 ints starts with the
    // protection
    const BASIC_INFO: libc::c_int = 9;
    unsafe extern "C" {
        static mach_task_self_: libc::mach_port_t;
        fn mach_vm_region(
            task: libc::mach_port_t,
            address: *mut u64,
            size: *mut u64,
            flavor: libc::c_int,
            info: *mut libc::c_int,
            count: *mut u32,
            object: *mut libc::mach_port_t,
        ) -> libc::c_int;
    }

    let (mut start, mut size) = (address as u64, 0);
    let mut info = [0; 9];
    let (mut count, mut object) = (info.len() as u32, 0);
    // SAFETY: the pointers are to locals of the sizes that the flavor asks for.
    let result = unsafe {
        mach_vm_region(
            mach_task_self_,
            &mut start,
            &mut size,
            BASIC_INFO,
            info.as_mut_ptr(),
            &mut count,
            &mut object,
        )
    };
    // it answers with the next mapping when none holds the address
    (result == 0 && start <= address as u64).then_some(info[0])
}

/// Writable, because the failed access can be a write.
///
/// # Safety
/// `address` must be in a page that cannot be accessed.
#[cfg(unix)]
unsafe fn replace_page(address: usize) -> bool {
    let page_size = PAGE_SIZE.load(Ordering::Relaxed);
    if address == 0 || page_size == 0 {
        return false;
    }
    let page = address - address % page_size;
    // SAFETY: see above; the new mapping covers only the page of `address`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mapped = unsafe {
        libc::mmap(
            page as *mut libc::c_void,
            page_size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | anonymous_map_flag() | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    mapped != libc::MAP_FAILED
}

#[cfg(all(unix, target_os = "linux"))]
fn anonymous_map_flag() -> libc::c_int {
    libc::MAP_ANONYMOUS
}

#[cfg(all(unix, not(target_os = "linux")))]
fn anonymous_map_flag() -> libc::c_int {
    libc::MAP_ANON
}

#[cfg(unix)]
pub fn signalled() -> bool {
    SIGBUS_OCCURRED.load(Ordering::Relaxed)
}

#[cfg(not(unix))]
pub fn signalled() -> bool {
    false
}

#[cfg(unix)]
pub fn install_handler() -> Result<()> {
    // SAFETY: The handler function has C ABI and `sigaction` is initialized
    // before registration for SIGBUS.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = HANDLER_INSTALLED.get_or_init(|| unsafe {
        let page_size = libc::sysconf(libc::_SC_PAGESIZE);
        let Ok(page_size @ 1..) = usize::try_from(page_size) else {
            return -1;
        };
        PAGE_SIZE.store(page_size, Ordering::Relaxed);

        let mut sa: libc::sigaction = std::mem::zeroed();

        sa.sa_flags = libc::SA_SIGINFO;
        sa.sa_sigaction = sigbus_handler as *const () as usize;

        libc::sigaction(libc::SIGBUS, &sa, std::ptr::null_mut())
    });

    match rc {
        -1 => Err(JournalError::SigbusHandlerError),
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
pub fn install_handler() -> Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use memmap2::MmapMut;
    use std::hint::black_box;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;

    const CHILD: &str = "JOURNAL_CORE_SIGBUS_TEST_CHILD";

    fn mapping_of_a_file_that_became_empty() -> MmapMut {
        let file = tempfile::tempfile().unwrap();
        file.set_len(64 * 1024).unwrap();
        // SAFETY: the file is private to this test, which shortens it on purpose.
        let map = unsafe { MmapMut::map_mut(&file).unwrap() };
        file.set_len(0).unwrap();
        map
    }

    #[test]
    fn a_page_that_is_gone_reads_as_zeros() {
        install_handler().unwrap();
        let map = mapping_of_a_file_that_became_empty();
        assert_eq!(black_box(&map)[5000], 0);
        assert!(signalled());
    }

    #[test]
    fn a_page_that_is_gone_can_be_written() {
        install_handler().unwrap();
        let mut map = mapping_of_a_file_that_became_empty();
        black_box(&mut map)[5000] = 1;
        assert_eq!(black_box(&map)[5000], 1);
    }

    /// Readers map read-only: the page that is gone must be replaced there too.
    #[test]
    fn a_page_that_is_gone_from_a_read_only_mapping_reads_as_zeros() {
        install_handler().unwrap();
        let file = tempfile::tempfile().unwrap();
        file.set_len(64 * 1024).unwrap();
        // SAFETY: the file is private to this test, which shortens it on purpose.
        let map = unsafe { memmap2::Mmap::map(&file).unwrap() };
        file.set_len(0).unwrap();
        assert_eq!(black_box(&map)[5000], 0);
    }

    #[test]
    fn a_file_that_shrinks_again_and_again_does_not_end_the_program() {
        install_handler().unwrap();
        // the kernel gives the same address each time
        for _ in 0..200 {
            let map = mapping_of_a_file_that_became_empty();
            assert_eq!(black_box(&map)[5000], 0);
        }
    }

    /// The signal that ends this test program when it runs `test` again and `fault` there.
    fn signal_of_a_child(test: &str, fault: impl FnOnce()) -> Option<libc::c_int> {
        if std::env::var_os(CHILD).is_some() {
            install_handler().unwrap();
            // SAFETY: the limit is a valid structure.
            unsafe {
                let no_core_dump = std::mem::zeroed::<libc::rlimit>();
                libc::setrlimit(libc::RLIMIT_CORE, &no_core_dump);
            }
            fault();
            std::process::exit(0);
        }
        let name = format!("file::sigbus::tests::{test}");
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(CHILD, "1")
            .output()
            .unwrap()
            .status
            .signal()
    }

    #[test]
    fn a_write_that_the_mapping_forbids_ends_the_program() {
        let signal = signal_of_a_child("a_write_that_the_mapping_forbids_ends_the_program", || {
            let file = tempfile::tempfile().unwrap();
            file.set_len(64 * 1024).unwrap();
            // SAFETY: the file is private to this test.
            let map = unsafe { memmap2::Mmap::map(&file).unwrap() };
            assert_eq!(black_box(&map)[5000], 0);
            // SAFETY: none: the write is the fault that this test asks for.
            unsafe { std::ptr::write_volatile(map.as_ptr().add(5000).cast_mut(), 1) };
        });
        assert!(matches!(signal, Some(libc::SIGBUS | libc::SIGSEGV)));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn a_fault_of_alignment_ends_the_program() {
        let signal = signal_of_a_child("a_fault_of_alignment_ends_the_program", || {
            let words = [0u128; 2];
            // SAFETY: both words are read; an ordered load across them is not allowed.
            unsafe {
                let across = words.as_ptr().cast::<u8>().add(12);
                std::arch::asm!("ldar {0}, [{1}]", out(reg) _, in(reg) across);
            }
        });
        assert_eq!(signal, Some(libc::SIGBUS));
    }

    #[test]
    fn any_other_sigbus_ends_the_program() {
        if std::env::var_os(CHILD).is_some() {
            install_handler().unwrap();
            // SAFETY: the limit is a valid structure, and the signal goes to this process.
            unsafe {
                let no_core_dump = std::mem::zeroed::<libc::rlimit>();
                libc::setrlimit(libc::RLIMIT_CORE, &no_core_dump);
                libc::kill(libc::getpid(), libc::SIGBUS);
            }
            std::thread::sleep(std::time::Duration::from_secs(10));
            return;
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "file::sigbus::tests::any_other_sigbus_ends_the_program",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap()
            .status;
        assert_eq!(status.signal(), Some(libc::SIGBUS));
    }
}
