// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    io::Write,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use nd_collect_framework::Stop;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The longest text, in bytes. The daemon cuts the id of a chart to it where the chart is defined, does not find the whole
/// one after `BEGIN`, and ends the plugin. And a line with all its texts has to fit into 15 KiB.
const LONGEST: usize = 1199;

fn cut(text: &str, longest: usize) -> &str {
    text.get(..text.floor_char_boundary(longest))
        .unwrap_or_default()
}

/// The id of a chart or a dimension, as [`clean`]. Names come from outside, and anybody can give a process a name of any
/// length: one that is too long ends with a hash of the whole, so that two of them stay apart.
pub(crate) fn clean_id(id: &str) -> Vec<u8> {
    if id.len() <= LONGEST {
        return clean(id);
    }
    let hash = format!("-{:016x}", twox_hash::XxHash3_64::oneshot(id.as_bytes()));
    clean(&format!("{}{hash}", cut(id, LONGEST - hash.len())))
}

/// A text between double quotes: nothing in it may end it or the line, and it is not too long.
pub(crate) fn clean(text: &str) -> Vec<u8> {
    let text = cut(text, LONGEST);
    let clean = |byte| match byte {
        b'"' => b'\'',
        0..32 | 127 => b' ',
        other => other,
    };
    let mut clean: Vec<u8> = text.bytes().map(clean).collect();
    // The daemon keeps a backslash and what follows it, so ids with `\\x2d` stay as they are. One at the end would take the
    // closing quote; it becomes what the daemon makes of backslashes in texts.
    let backslashes = clean.iter().rev().take_while(|byte| **byte == b'\\');
    if backslashes.count() % 2 == 1
        && let Some(last) = clean.last_mut()
    {
        *last = b'/';
    }
    clean
}

struct Writer {
    to: Box<dyn Write + Send>,
    /// The buffer that is not being filled.
    spare: Vec<u8>,
}

/// The way to the daemon, which all threads share. Only whole blocks of lines go in, so nothing is ever in the middle of
/// something else. When the daemon does not read any more, everything is told to stop.
pub struct Output {
    /// Whole blocks that wait for the end of a tick.
    pending: Mutex<Vec<u8>>,
    /// Held during a write, which lasts for ever when the daemon does not read.
    writer: Mutex<Writer>,
    /// When something was sent, in milliseconds after `born`.
    last: AtomicU64,
    born: Instant,
    stop: Arc<Stop>,
}

impl Output {
    pub fn new(to: impl Write + Send + 'static, stop: Arc<Stop>) -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::default(),
            writer: Mutex::new(Writer {
                to: Box::new(to),
                spare: Vec::new(),
            }),
            last: AtomicU64::new(0),
            born: Instant::now(),
            stop,
        })
    }

    /// Adds a block of whole lines. It goes out at the next [`Output::flush`].
    pub fn add(&self, write: impl FnOnce(&mut Vec<u8>)) {
        write(&mut lock(&self.pending));
    }

    /// Sends everything that was added, with one write.
    pub fn flush(&self) {
        // taken first, so that blocks go out in the order they were added
        let mut writer = lock(&self.writer);
        let mut block = std::mem::take(&mut writer.spare);
        std::mem::swap(&mut *lock(&self.pending), &mut block);
        if !block.is_empty() {
            self.write(&mut writer, &block);
        }
        block.clear();
        writer.spare = block;
    }

    /// Sends a block now, after what waits.
    pub fn send(&self, block: &[u8]) {
        self.add(|out| out.extend_from_slice(block));
        self.flush();
    }

    /// Tells the daemon that the plugin is alive. The daemon gives up one that is silent for two minutes. Programs do this
    /// themselves only in a long start; later it happens by itself.
    pub fn keep_alive(&self) {
        self.send(b"PLUGIN_KEEPALIVE\n");
    }

    /// How long nothing was sent.
    pub(crate) fn silent_for(&self) -> Duration {
        let last = Duration::from_millis(self.last.load(Relaxed));
        self.born.elapsed().saturating_sub(last)
    }

    fn write(&self, writer: &mut Writer, block: &[u8]) {
        let now = u64::try_from(self.born.elapsed().as_millis());
        self.last.store(now.unwrap_or(u64::MAX), Relaxed);
        let sent = writer.to.write_all(block).and_then(|()| writer.to.flush());
        if let Err(error) = sent
            && !self.stop.is_set()
        {
            tracing::info!("the daemon does not read any more: {error}");
            self.stop.set();
        }
    }
}
