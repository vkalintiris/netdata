use super::error::Result;
#[cfg(not(target_os = "macos"))]
use notify::RecursiveMode;
use notify::{Event, RecommendedWatcher, Watcher};
use std::path::Path;
use tokio::sync::mpsc;
use tracing::warn;

/// File system watcher that sends events through an async channel
///
/// Events name a file below the path that was watched, also when that path goes through a
/// symlink. On macOS the events, unlike the registry's scan, do not follow symlinks below a
/// watched directory.
#[derive(Debug)]
pub struct Monitor {
    /// The watcher instance
    watcher: RecommendedWatcher,
    /// Kept so the watcher can be rebuilt without changing the receiver
    event_sender: mpsc::UnboundedSender<Event>,
    #[cfg(target_os = "macos")]
    watched: std::sync::Arc<fsevents::Watched>,
}

impl Monitor {
    /// Create a new monitor with an event receiver channel
    pub fn new() -> Result<(Self, mpsc::UnboundedReceiver<Event>)> {
        let (event_sender, event_receiver) = mpsc::unbounded_channel();
        #[cfg(target_os = "macos")]
        let watched = std::sync::Arc::<fsevents::Watched>::default();
        let watcher = Self::watcher(
            event_sender.clone(),
            #[cfg(target_os = "macos")]
            watched.clone(),
        )?;

        Ok((
            Self {
                watcher,
                event_sender,
                #[cfg(target_os = "macos")]
                watched,
            },
            event_receiver,
        ))
    }

    fn watcher(
        event_sender: mpsc::UnboundedSender<Event>,
        #[cfg(target_os = "macos")] watched: std::sync::Arc<fsevents::Watched>,
    ) -> Result<RecommendedWatcher> {
        let send = move |event| {
            if let Err(e) = event_sender.send(event) {
                warn!("Failed to send file system event: receiver dropped ({})", e);
            }
        };
        Ok(RecommendedWatcher::new(
            move |res| {
                if let Ok(event) = res {
                    #[cfg(target_os = "macos")]
                    watched.as_asked(event).into_iter().for_each(&send);
                    #[cfg(not(target_os = "macos"))]
                    send(event);
                }
            },
            // Follow symlinked directories, as the registry scan and the
            // Netdata plugin do.
            notify::Config::default().with_follow_symlinks(true),
        )?)
    }

    /// Start watching a directory recursively
    pub fn watch_directory(&mut self, path: &str) -> Result<()> {
        #[cfg(target_os = "macos")]
        self.watched.watch(&mut self.watcher, Path::new(path))?;
        #[cfg(not(target_os = "macos"))]
        self.watcher
            .watch(Path::new(path), RecursiveMode::Recursive)?;

        Ok(())
    }

    /// Stop watching a directory
    pub fn unwatch_directory(&mut self, path: &str) -> Result<()> {
        #[cfg(target_os = "macos")]
        self.watched.unwatch(&mut self.watcher, Path::new(path))?;
        #[cfg(not(target_os = "macos"))]
        self.watcher.unwatch(Path::new(path))?;
        Ok(())
    }

    /// Replace the watcher with a fresh one that watches nothing, keeping the
    /// same event receiver.
    ///
    /// notify 8.2 (inotify) keeps a stale entry when a directory under a
    /// recursive watch is deleted, and every later unwatch of a directory
    /// above it fails with `EINVAL`; a fresh watcher is the only way out.
    pub(crate) fn reset(&mut self) -> Result<()> {
        #[cfg(target_os = "macos")]
        self.watched.clear();
        self.watcher = Self::watcher(
            self.event_sender.clone(),
            #[cfg(target_os = "macos")]
            self.watched.clone(),
        )?;
        Ok(())
    }
}

/// What FSEvents reports, as the registry knows it from inotify.
///
/// FSEvents names the real path of a file, and the registry knows a file by the path it was asked
/// to watch: the two differ below a symlink, such as `/var`. A rename is reported for each of the
/// two names alone, with nothing that says which one it is.
#[cfg(target_os = "macos")]
mod fsevents {
    use notify::event::{CreateKind, EventKind, ModifyKind, RemoveKind, RenameMode};
    use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
    use parking_lot::Mutex;
    use std::path::{Path, PathBuf};

    #[derive(Debug)]
    struct Directory {
        asked: PathBuf,
        real: PathBuf,
    }

    /// The watched directories. notify watches each real path once, whatever number of asked
    /// paths lead to it.
    ///
    /// The lock is never held while notify is called: it waits there for the thread that
    /// delivers the events, which takes the lock.
    #[derive(Debug, Default)]
    pub(super) struct Watched(Mutex<Vec<Directory>>);

    impl Watched {
        pub(super) fn watch(
            &self,
            watcher: &mut RecommendedWatcher,
            asked: &Path,
        ) -> notify::Result<()> {
            // what has no real path is for notify to refuse
            let Ok(real) = asked.canonicalize() else {
                return watcher.watch(asked, RecursiveMode::Recursive);
            };
            // listed first: events may arrive before `watch` returns
            let new = {
                let mut watched = self.0.lock();
                if watched.iter().any(|d| d.asked == asked) {
                    return Ok(());
                }
                let new = !watched.iter().any(|d| d.real == real);
                watched.push(Directory {
                    asked: asked.to_path_buf(),
                    real: real.clone(),
                });
                new
            };
            if new && let Err(e) = watcher.watch(&real, RecursiveMode::Recursive) {
                self.0.lock().retain(|d| d.asked != asked);
                return Err(e);
            }
            Ok(())
        }

        pub(super) fn unwatch(
            &self,
            watcher: &mut RecommendedWatcher,
            asked: &Path,
        ) -> notify::Result<()> {
            let unused = {
                let mut watched = self.0.lock();
                let Some(at) = watched.iter().position(|d| d.asked == asked) else {
                    return Err(notify::Error::watch_not_found());
                };
                let real = watched.remove(at).real;
                (!watched.iter().any(|d| d.real == real)).then_some(real)
            };
            // the real path was kept, so a directory that is gone is still found
            unused.map_or(Ok(()), |real| watcher.unwatch(&real))
        }

        pub(super) fn clear(&self) {
            self.0.lock().clear();
        }

        /// Whether a file has this very name: APFS also finds it under a name that differs in
        /// case only, which is the old one of a rename that changed the case.
        fn has_name(path: &Path) -> bool {
            path.symlink_metadata().is_ok_and(|found| {
                found.is_symlink()
                    || path
                        .canonicalize()
                        .is_ok_and(|real| real.file_name() == path.file_name())
            })
        }

        /// The event once for each asked path that reaches its file. An event outside every
        /// watched directory stays as it is.
        pub(super) fn as_asked(&self, mut event: Event) -> Vec<Event> {
            // a name of a rename that has a file is a new file, and one without is a removed one
            if event.kind == EventKind::Modify(ModifyKind::Name(RenameMode::Any)) {
                let there = event.paths.iter().any(|p| Self::has_name(p));
                event.kind = if there {
                    EventKind::Create(CreateKind::Any)
                } else {
                    EventKind::Remove(RemoveKind::Any)
                };
            }
            let events: Vec<Event> = self
                .0
                .lock()
                .iter()
                .filter_map(|directory| {
                    let paths = event.paths.iter().map(|path| {
                        let rest = path.strip_prefix(&directory.real).ok()?;
                        // joining an empty rest would add a separator
                        Some(if rest.as_os_str().is_empty() {
                            directory.asked.clone()
                        } else {
                            directory.asked.join(rest)
                        })
                    });
                    let mut under = event.clone();
                    under.paths = paths.collect::<Option<_>>()?;
                    Some(under)
                })
                .collect();
            if events.is_empty() {
                vec![event]
            } else {
                events
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_rename_is_a_file_that_came_or_one_that_went() {
            let dir = tempfile::tempdir().unwrap();
            let (there, gone) = (dir.path().join("there"), dir.path().join("gone"));
            std::fs::write(&there, b"").unwrap();
            let kind = |path: &Path| {
                let renamed = EventKind::Modify(ModifyKind::Name(RenameMode::Any));
                let event = Event::new(renamed).add_path(path.into());
                Watched::default().as_asked(event)[0].kind
            };
            assert_eq!(kind(&there), EventKind::Create(CreateKind::Any));
            assert_eq!(kind(&gone), EventKind::Remove(RemoveKind::Any));
        }

        #[test]
        fn a_rename_that_changes_the_case_takes_the_old_name_away() {
            let dir = tempfile::tempdir().unwrap();
            let (old, new) = (dir.path().join("name"), dir.path().join("Name"));
            std::fs::write(&old, b"").unwrap();
            std::fs::rename(&old, &new).unwrap();
            let kind = |path: &Path| {
                let renamed = EventKind::Modify(ModifyKind::Name(RenameMode::Any));
                let event = Event::new(renamed).add_path(path.into());
                Watched::default().as_asked(event)[0].kind
            };
            assert_eq!(kind(&old), EventKind::Remove(RemoveKind::Any));
            assert_eq!(kind(&new), EventKind::Create(CreateKind::Any));
        }

        #[test]
        fn each_asked_path_that_reaches_a_file_gets_the_event() {
            let directory = |asked: &str, real: &str| Directory {
                asked: asked.into(),
                real: real.into(),
            };
            let watched = Watched(Mutex::new(vec![
                directory("/var/j", "/private/var/j"),
                directory("/link", "/private/var/j"),
                directory("/var/j/m", "/private/var/j/m"),
            ]));
            let paths = |path: &str| {
                let event = Event::new(EventKind::Any).add_path(path.into());
                let events = watched.as_asked(event);
                events.into_iter().flat_map(|e| e.paths).collect::<Vec<_>>()
            };
            let expect = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<Vec<_>>();
            assert_eq!(
                paths("/private/var/j/m/a"),
                expect(&["/var/j/m/a", "/link/m/a", "/var/j/m/a"])
            );
            assert_eq!(
                paths("/private/var/j/m"),
                expect(&["/var/j/m", "/link/m", "/var/j/m"])
            );
            assert_eq!(paths("/elsewhere"), expect(&["/elsewhere"]));
        }
    }
}
