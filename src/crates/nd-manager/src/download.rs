// SPDX-License-Identifier: GPL-3.0-or-later

//! Gets releases from a registry.
//!
//! `nd-fetch` reads what the registry sends in a process of a user of its own, and gets only open files. They are in a
//! directory that only root can enter, and make an OCI layout, so the store reads a download as it reads a copy that an
//! administrator brought. What was downloaded before an interruption stays there for the next attempt.

use crate::commands::{BUSY, Failure};
use crate::configuration::Configuration;
use crate::installation::Installation;
use crate::orphans::{adopt_orphans, processes_of};
use crate::service_lock::try_lock;
use crate::{log, setup};
use nd_fetch::{Archive, Downloader, Error, Event};
use nd_release::document::Artifact;
use nd_release::{Digest, Layout, SignedDocument};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::ops::ControlFlow;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const BLOBS: &str = "blobs/sha256";
const LOCK: &str = "lock";
/// How long a process that was killed may take to go.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// Whoever has one is the only user of the downloader and its files.
pub struct Downloads {
    dir: PathBuf,
    downloader: Downloader,
    /// The archives that this process has got already.
    done: BTreeSet<Digest>,
    _lock: File,
}

/// Makes a layout out of a directory, which may be one already.
pub fn make_layout(dir: &Path, mode: u32) -> io::Result<()> {
    match DirBuilder::new().mode(mode).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let marker = dir.join("oci-layout");
    // On a full disk the old one is good enough.
    if !marker.exists() || fs::metadata(&marker)?.len() == 0 {
        // The service lets the group write to its files, and nobody but root may write to these.
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o644);
        let mut file = options.open(marker)?;
        file.write_all(br#"{"imageLayoutVersion":"1.0.0"}"#)?;
    }
    Ok(())
}

impl Downloads {
    /// Waits a little for another process that downloads. The store must not be open, because that one may need it.
    pub fn open(
        installation: &Installation,
        configuration: &Configuration,
    ) -> Result<Self, Failure> {
        let settings = configuration.downloads().map_err(Failure::failed)?;
        let user = setup::downloader().map_err(Failure::failed)?;
        let dir = installation.places.downloads();
        let error = |e: io::Error| Failure::failed(format!("{}: {e}", dir.display()));
        make_layout(&dir, 0o700).map_err(error)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.join(BLOBS))
            .map_err(error)?;
        let lock = {
            let give_up_at = Instant::now() + installation.package.timing.lock;
            loop {
                match try_lock(&dir.join(LOCK)).map_err(error)? {
                    Ok(lock) => break lock,
                    Err(pid) if Instant::now() >= give_up_at => {
                        return Err(Failure::new(
                            BUSY,
                            format!("process {pid} downloads a release: try again later"),
                        ));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            }
        };
        let program = &installation.package.downloader;
        let downloads = Downloads {
            dir,
            downloader: Downloader {
                program: program.path.clone(),
                args: program.args.iter().map(Into::into).collect(),
                user,
                settings,
            },
            done: BTreeSet::new(),
            _lock: lock,
        };
        adopt_orphans().map_err(|e| Failure::failed(format!("cannot adopt orphans: {e}")))?;
        // Of an attempt that was killed itself.
        downloads.end_processes()?;
        Ok(downloads)
    }

    /// Gets the document of the release with this tag from the first source whose document is accepted. Also returns
    /// the number of that source.
    pub fn document<T>(
        &self,
        tag: &str,
        accept: impl FnMut(SignedDocument) -> Result<T, String>,
    ) -> Result<(T, usize), Failure> {
        let tag = tag.parse().map_err(Failure::failed)?;
        let found = self.downloader.document(&tag, accept, &mut observe);
        self.end_processes()?;
        found
            .map(|found| (found.value, found.source))
            .map_err(cannot_download)
    }

    /// How much of an archive is still to be downloaded.
    pub fn left(&self, archive: &Artifact) -> u64 {
        let file = fs::metadata(self.path(&archive.digest));
        archive.size.saturating_sub(file.map_or(0, |m| m.len()))
    }

    pub fn has(&self, archive: &Digest) -> bool {
        self.done.contains(archive)
    }

    /// Gets archives, and removes the files of all others.
    pub fn archives(&mut self, archives: &[&Artifact], first: usize) -> Result<(), Failure> {
        // Two components may have the same one.
        let mut wanted: Vec<&Artifact> = Vec::new();
        for archive in archives {
            if !wanted.iter().any(|a| a.digest == archive.digest) {
                wanted.push(archive);
            }
        }
        self.keep(|name| {
            wanted.iter().any(|a| a.digest.hex() == name)
                || self.done.iter().any(|d| d.hex() == name)
        });
        let mut files = Vec::new();
        for archive in &wanted {
            let path = self.path(&archive.digest);
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
                .map_err(|e| Failure::failed(format!("{}: {e}", path.display())))?;
            files.push(file);
        }
        let archives: Vec<_> = wanted
            .iter()
            .zip(&files)
            .map(|(archive, file)| Archive {
                digest: archive.digest,
                size: archive.size,
                file,
            })
            .collect();
        let result = self.downloader.archives(&archives, first, &mut observe);
        if io::stdout().is_terminal() {
            let _ = writeln!(io::stdout());
        }
        // It could still change the files.
        self.end_processes()?;
        result.map_err(cannot_download)?;
        self.done.extend(wanted.iter().map(|a| a.digest));
        Ok(())
    }

    pub fn layout(&self) -> Result<Layout, Failure> {
        Ok(Layout::open(&self.dir)?)
    }

    /// Nothing of it is needed any more, or some of it is damaged.
    pub fn clear(&self) {
        self.keep(|_| false);
    }

    fn keep(&self, is_needed: impl Fn(&str) -> bool) {
        let entries = fs::read_dir(self.dir.join(BLOBS)).into_iter().flatten();
        for entry in entries.flatten() {
            if !entry.file_name().to_str().is_some_and(&is_needed)
                && let Err(e) = fs::remove_file(entry.path())
            {
                log(&format!("cannot remove {}: {e}", entry.path().display()));
            }
        }
    }

    fn path(&self, archive: &Digest) -> PathBuf {
        self.dir.join(BLOBS).join(archive.hex())
    }

    /// Kills every process that a downloader left behind. A registry may have taken it over.
    fn end_processes(&self) -> Result<(), Failure> {
        let give_up_at = Instant::now() + KILL_WAIT;
        loop {
            // Each makes its own children ours when it goes.
            let left = processes_of(self.downloader.user.uid);
            if left.is_empty() {
                return Ok(());
            }
            if Instant::now() >= give_up_at {
                return Err(Failure::failed(format!(
                    "processes of the downloader do not end: {left:?}. Nothing was installed"
                )));
            }
            for pid in left {
                // SAFETY: kill() has no memory effects.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn cannot_download(e: Error) -> Failure {
    Failure::failed(match e {
        Error::Sources(_) => format!(
            "{e}. Without a network, copy a release to this system and add '--from PATH' to the command"
        ),
        _ => e.to_string(),
    })
}

/// Tells the administrator how it goes.
fn observe(event: Event) -> ControlFlow<()> {
    match event {
        Event::Failed(failure) => log(&failure.to_string()),
        Event::Progress { done, total } if total > 0 => {
            let mut out = io::stdout();
            if out.is_terminal() {
                let mib = |bytes: u64| bytes as f64 / f64::from(1 << 20);
                let _ = write!(out, "\r{:.1} of {:.1} MiB ", mib(done), mib(total));
                let _ = out.flush();
            }
        }
        Event::Progress { .. } => {}
    }
    ControlFlow::Continue(())
}
