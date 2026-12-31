// SPDX-License-Identifier: GPL-3.0-or-later
//! Does things a known number of times. Calls the kernel directly, since libraries may choose another call or make more of them.

use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    net::UdpSocket,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

const DIR: &str = "/tmp/gate";

fn call(number: libc::c_long, arguments: [libc::c_long; 6]) -> libc::c_long {
    let [a, b, c, d, e, f] = arguments;
    // SAFETY: only used below, with pointers to memory that lives until the call returns.
    unsafe { libc::syscall(number, a, b, c, d, e, f) }
}

fn text(s: &str) -> CString {
    CString::new(s).unwrap()
}

pub fn mounts(good: u32, bad_mounts: u32, bad_umounts: u32) {
    let there = format!("{DIR}/mnt");
    fs::create_dir_all(&there).unwrap();
    let (tmpfs, wrong, there) = (text("tmpfs"), text("no-such-fs"), text(&there));
    let mount = |kind: &CString| {
        call(
            libc::SYS_mount,
            [
                kind.as_ptr() as _,
                there.as_ptr() as _,
                kind.as_ptr() as _,
                0,
                0,
                0,
            ],
        )
    };
    let umount = || call(libc::SYS_umount2, [there.as_ptr() as _, 0, 0, 0, 0, 0]);
    for _ in 0..good {
        assert_eq!(mount(&tmpfs), 0);
        assert_eq!(umount(), 0, "umount: {}", std::io::Error::last_os_error());
    }
    (0..bad_mounts).for_each(|_| assert_eq!(mount(&wrong), -1));
    (0..bad_umounts).for_each(|_| assert_eq!(umount(), -1));
}

pub fn sync(name: &str, count: u64) {
    fs::create_dir_all(DIR).unwrap();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(format!("{DIR}/sync"))
        .unwrap();
    file.write_all(&[1; 4096]).unwrap();
    let fd = file.as_raw_fd().into();
    // SAFETY: a new private mapping of one page of a file that has one.
    let page = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    for _ in 0..count {
        let result = match name {
            "sync" => call(libc::SYS_sync, [0; 6]),
            "syncfs" => call(libc::SYS_syncfs, [fd, 0, 0, 0, 0, 0]),
            "msync" => call(
                libc::SYS_msync,
                [page as _, 4096, libc::MS_ASYNC.into(), 0, 0, 0],
            ),
            "fsync" => call(libc::SYS_fsync, [fd, 0, 0, 0, 0, 0]),
            "fdatasync" => call(libc::SYS_fdatasync, [fd, 0, 0, 0, 0, 0]),
            _ => call(libc::SYS_sync_file_range, [fd, 0, 4096, 2, 0, 0]),
        };
        assert_eq!(result, 0, "{name}");
    }
}

/// `shmctl` is called as often as `shmget`, to remove the segments.
pub fn shm(gets: usize, attaches: usize, detaches: usize) {
    let ids: Vec<_> = (0..gets)
        .map(|_| {
            call(
                libc::SYS_shmget,
                [libc::IPC_PRIVATE.into(), 4096, 0o1600, 0, 0, 0],
            )
        })
        .collect();
    let addresses: Vec<_> = (0..attaches)
        .map(|n| call(libc::SYS_shmat, [ids[n % gets], 0, 0, 0, 0, 0]))
        .collect();
    for n in 0..detaches {
        call(
            libc::SYS_shmdt,
            [addresses.get(n).copied().unwrap_or(1), 0, 0, 0, 0, 0],
        );
    }
    for id in ids {
        assert_eq!(
            call(libc::SYS_shmctl, [id, libc::IPC_RMID.into(), 0, 0, 0, 0]),
            0
        );
    }
}

/// Runs this program again for some work; returns its process id.
pub fn run_child(what: &str, count: u32) -> u32 {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--work", what, &count.to_string()])
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

/// Returns the process that did it.
pub fn vfs_child(count: u32) -> u32 {
    let _ = fs::remove_dir_all(DIR);
    fs::create_dir_all(DIR).unwrap();
    let pid = run_child("vfs", count);
    for i in 5 * count..8 * count {
        fs::remove_file(format!("{DIR}/vfs-node{i}")).unwrap();
    }
    pid
}

pub fn child(what: &str, count: u32) {
    match what {
        "vfs" => vfs(count.into()),
        "touch" => touch(count as usize),
        "nothing" => {}
        _ => panic!("unknown work {what}"),
    }
}

/// `n` times 1, 2, 3, ... 8 calls of the functions, in the order of the counters.
fn vfs(n: i64) {
    let path = format!("{DIR}/vfs");
    let name = text(&path);
    let mut buffer = [0u8; 100];
    let vector = libc::iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    if n == 0 {
        return;
    }
    // The file must exist, or opening would also create it.
    let open = || {
        call(
            libc::SYS_open,
            [
                name.as_ptr() as _,
                (libc::O_RDWR | libc::O_CREAT).into(),
                0o600,
                0,
                0,
                0,
            ],
        )
    };
    let fd = open();
    assert!(fd >= 0);
    let io = |number, pointer: *const libc::c_void, length| {
        assert!(call(number, [fd, pointer as _, length, 0, 0, 0]) >= 0)
    };
    (0..n).for_each(|_| io(libc::SYS_write, buffer.as_ptr().cast(), 100));
    (0..2 * n).for_each(|_| io(libc::SYS_writev, (&raw const vector).cast(), 1));
    (0..3 * n).for_each(|_| io(libc::SYS_read, buffer.as_ptr().cast(), 100));
    (0..4 * n).for_each(|_| io(libc::SYS_readv, (&raw const vector).cast(), 1));
    (0..6 * n).for_each(|_| assert_eq!(call(libc::SYS_fsync, [fd, 0, 0, 0, 0, 0]), 0));
    (0..7 * n - 1).for_each(|_| assert_eq!(call(libc::SYS_close, [open(), 0, 0, 0, 0, 0]), 0));
    // 8n files are made, of which 5n are removed here and the rest by `vfs_child`
    let make = |i: i64| {
        let one = text(&format!("{path}-node{i}"));
        assert_eq!(
            call(
                libc::SYS_mknod,
                [
                    one.as_ptr() as _,
                    (libc::S_IFREG | 0o600).into(),
                    0,
                    0,
                    0,
                    0
                ]
            ),
            0
        );
        one
    };
    let made: Vec<_> = (0..8 * n).map(make).collect();
    for one in made.iter().take(5 * n as usize) {
        assert_eq!(
            call(libc::SYS_unlink, [one.as_ptr() as _, 0, 0, 0, 0, 0]),
            0
        );
    }
}

fn touch(megabytes: usize) {
    let mut memory = vec![0u8; megabytes << 20];
    for round in 1..=2 {
        for (n, page) in memory.chunks_mut(4096).enumerate() {
            // no two pages alike, and nothing that compresses to one repeated word
            page[..8].copy_from_slice(&(n * round).to_le_bytes());
        }
    }
    std::hint::black_box(&memory);
}

pub fn processes(processes: u32, threads: u32) {
    for _ in 0..processes {
        run_child("nothing", 0);
    }
    for _ in 0..threads {
        std::thread::spawn(|| ()).join().unwrap();
    }
    sleep(Duration::from_millis(300));
}

/// Runs the work in a control group with a limit of memory; without swap it is killed there. Returns the process id.
pub fn in_memory_cgroup(what: &str, count: u32, limit_megabytes: u32, with_swap: bool) -> u32 {
    let limit = (u64::from(limit_megabytes) << 20).to_string();
    let old = Path::new("/sys/fs/cgroup/memory");
    let (group, files) = if old.exists() {
        let swappiness = if with_swap { "60" } else { "0" }.to_owned();
        (
            old.join("gate"),
            [
                ("memory.limit_in_bytes", limit),
                ("memory.swappiness", swappiness),
            ],
        )
    } else {
        let _ = fs::write("/sys/fs/cgroup/cgroup.subtree_control", "+memory");
        let swap = if with_swap { "max" } else { "0" }.to_owned();
        (
            Path::new("/sys/fs/cgroup/gate").to_owned(),
            [("memory.max", limit), ("memory.swap.max", swap)],
        )
    };
    fs::create_dir_all(&group).unwrap();
    for (file, value) in files {
        fs::write(group.join(file), &value).unwrap_or_else(|e| panic!("{file}: {e}"));
    }
    // The shell enters the group and becomes the work, so the id stays the same.
    let script = format!(
        "echo $$ >{}/cgroup.procs; exec \"$0\" --work {what} {count}",
        group.display()
    );
    let mut child = Command::new("/bin/sh")
        .args(["-c", &script])
        .arg(std::env::current_exe().unwrap())
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    sleep(Duration::from_millis(200));
    fs::remove_dir(&group).unwrap();
    pid
}

pub fn raid_flushes(count: u32) {
    let mut raid = OpenOptions::new().write(true).open("/dev/md127").unwrap();
    for n in 0..count {
        raid.seek(SeekFrom::Start(u64::from(n) * 4096)).unwrap();
        raid.write_all(&[n as u8; 4096]).unwrap();
        assert_eq!(
            call(
                libc::SYS_fdatasync,
                [raid.as_raw_fd().into(), 0, 0, 0, 0, 0]
            ),
            0
        );
    }
}

pub fn direct_reads(device: &str, size: usize, count: u64) {
    #[repr(align(4096))]
    struct Aligned([u8; 4096]);
    let mut buffer = Box::new(Aligned([0; 4096]));
    let mut device = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(device)
        .unwrap();
    for n in 0..count {
        device.seek(SeekFrom::Start(n % 100 * size as u64)).unwrap();
        device.read_exact(&mut buffer.0[..size]).unwrap();
    }
}

/// Each number of times: files opened, reads, writes, syncs, and as many questions for attributes.
pub fn files(directory: &str, opens: u32, reads: u32, writes: u32, syncs: u32) {
    let path = text(&format!("{directory}/gate"));
    let open = || {
        let fd = call(
            libc::SYS_open,
            [
                path.as_ptr() as _,
                (libc::O_RDWR | libc::O_CREAT).into(),
                0o600,
                0,
                0,
                0,
            ],
        );
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        fd
    };
    let mut buffer = [7u8; 512];
    let fd = open();
    for n in 0..writes {
        assert_eq!(
            call(
                libc::SYS_pwrite64,
                [fd, buffer.as_ptr() as _, 512, i64::from(n) * 512, 0, 0]
            ),
            512
        );
    }
    for n in 0..reads {
        assert!(
            call(
                libc::SYS_pread64,
                [fd, buffer.as_mut_ptr() as _, 512, i64::from(n) * 100, 0, 0]
            ) > 0
        );
    }
    (0..syncs).for_each(|_| assert_eq!(call(libc::SYS_fsync, [fd, 0, 0, 0, 0, 0]), 0));
    (0..syncs).for_each(|_| assert!(fs::metadata(format!("{directory}/gate")).unwrap().is_file()));
    call(libc::SYS_close, [fd, 0, 0, 0, 0, 0]);
    (1..opens).for_each(|_| assert_eq!(call(libc::SYS_close, [open(), 0, 0, 0, 0, 0]), 0));
}

/// Something for every kind of interrupt: packets on the loopback, reads from the disk, sleeping and waking on several processors.
pub fn interrupts() {
    let end = Instant::now() + Duration::from_secs(2);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
                socket.connect(socket.local_addr().unwrap()).unwrap();
                while Instant::now() < end {
                    socket.send(b"x").unwrap();
                    socket.recv(&mut [0; 8]).unwrap();
                    sleep(Duration::from_micros(200));
                }
            });
        }
        scope.spawn(|| direct_reads("/dev/vda", 4096, 500));
    });
    let _ = Command::new("ping")
        .args(["-c", "3", "-i", "0.2", "10.0.2.2"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
