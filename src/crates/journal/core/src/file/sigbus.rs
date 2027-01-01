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
    _ucontext: *mut libc::c_void,
) {
    // SAFETY: the kernel passes a valid siginfo pointer, and only async-signal-safe functions are
    // called. The page that is replaced is one that the kernel could not provide.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let info = &*info;
        if !is_missing_page(info.si_code) || !replace_page(info.si_addr() as usize) {
            libc::signal(libc::SIGBUS, libc::SIG_DFL);
            libc::raise(libc::SIGBUS);
            return;
        }
    }
    SIGBUS_OCCURRED.store(true, Ordering::Relaxed);
}

#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
fn is_missing_page(code: libc::c_int) -> bool {
    code == libc::BUS_ADRERR
}

/// FreeBSD reports an access past the end of a mapped file as `BUS_OBJERR`.
#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "macos"))
))]
fn is_missing_page(code: libc::c_int) -> bool {
    code == libc::BUS_ADRERR || code == libc::BUS_OBJERR
}

/// macOS reports an access past the end of a mapped file as `BUS_ADRALN` too.
#[cfg(target_os = "macos")]
fn is_missing_page(code: libc::c_int) -> bool {
    matches!(code, libc::BUS_ADRALN | libc::BUS_ADRERR | libc::BUS_OBJERR)
}

/// A real fault of alignment comes with the same code and stays when the page is replaced: a page
/// that keeps failing is not a missing one. Threads that were already failing on it get through.
#[cfg(target_os = "macos")]
fn keeps_failing(page: usize) -> bool {
    static PAGE: AtomicUsize = AtomicUsize::new(0);
    static TIMES: AtomicUsize = AtomicUsize::new(0);
    if PAGE.swap(page, Ordering::Relaxed) != page {
        TIMES.store(0, Ordering::Relaxed);
    }
    TIMES.fetch_add(1, Ordering::Relaxed) >= 64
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
    #[cfg(target_os = "macos")]
    if keeps_failing(page) {
        return false;
    }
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
