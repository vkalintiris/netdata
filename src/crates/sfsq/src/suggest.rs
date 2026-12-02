//! The signal-neutral parts of a suggestion walk, shared by the traces
//! engine's search-bar suggestions (`traces::suggest`) and the logs
//! engine's completion of values (`logs::suggest`):
//!
//! - [`Bounded`]: the best `k` distinct suggestions by a caller's rank, then
//!   text; a value is shown cut to [`DISPLAY_MAX_BYTES`] and flagged, so
//!   values sharing that prefix are one suggestion;
//! - [`Clock`]: a deadline checked cheaply inside a scan;
//! - [`scan_dictionary`] and [`scan_values`]: the walk of one field's
//!   distinct values in an indexed part (its dictionaries, no bitmaps, no
//!   rows) or in a list (a tail's), stopping at the deadline.
//!
//! What a candidate is matched with and how it ranks belongs to each engine.

use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;
use std::time::Instant;

/// Longest value suggestion, in bytes; longer values are cut at a
/// character boundary and flagged. Keys are never cut.
pub const DISPLAY_MAX_BYTES: usize = 256;
/// Values scanned between two deadline checks inside one source.
pub const DEADLINE_CHECK_EVERY: usize = 1024;

/// The deadline, checked cheaply inside scans.
pub(crate) struct Clock {
    deadline: Option<Instant>,
    /// Tests: expire once this many values were scanned.
    after_values: Option<usize>,
    ticks: usize,
    /// Whether a scan may stop mid-source.
    pub(crate) armed: bool,
}

impl Clock {
    pub(crate) fn new(deadline: Option<Instant>, after_values: Option<usize>) -> Self {
        Self {
            deadline,
            after_values,
            ticks: 0,
            armed: false,
        }
    }

    pub(crate) fn expired(&self) -> bool {
        self.deadline.is_some_and(|d| Instant::now() >= d)
            || self.after_values.is_some_and(|n| self.ticks >= n)
    }

    /// Counts one scanned value; checks the clock every
    /// [`DEADLINE_CHECK_EVERY`] values when armed.
    pub(crate) fn tick_expired(&mut self) -> bool {
        self.ticks += 1;
        self.armed && self.ticks.is_multiple_of(DEADLINE_CHECK_EVERY) && self.expired()
    }
}

/// What a suggestion carries besides its text and rank: a key's details
/// for traces, nothing for a logs value.
pub(crate) trait Payload: Copy {
    /// Shown whole, never cut (a key, which must be sent back exactly).
    fn whole(&self) -> bool;
    /// Fold in what another candidate with the same text carries; folding
    /// alone is no change of the set.
    fn merge(&mut self, other: Self);
}

impl Payload for () {
    fn whole(&self) -> bool {
        false
    }

    fn merge(&mut self, _other: Self) {}
}

/// What the set knows about one display text.
struct Entry<R, P> {
    rank: R,
    /// The text is a prefix of at least one longer value.
    cut: bool,
    payload: P,
}

/// One suggestion of [`Bounded::into_ranked`].
pub(crate) struct Ranked<R, P> {
    pub(crate) rank: R,
    pub(crate) text: Box<str>,
    pub(crate) cut: bool,
    pub(crate) payload: P,
}

/// The best `k` suggestions seen so far, by (rank, text). Memory is O(k): a
/// candidate that cannot enter is dropped at once. Without `k`, every
/// suggestion seen.
pub(crate) struct Bounded<R, P> {
    k: Option<usize>,
    best: HashMap<Box<str>, Entry<R, P>>,
    order: BTreeSet<(R, Box<str>)>,
    /// A match was rejected or evicted.
    pub(crate) truncated: bool,
}

impl<R: Ord + Copy, P: Payload> Bounded<R, P> {
    pub(crate) fn new(k: Option<usize>) -> Self {
        Self {
            k,
            best: HashMap::new(),
            order: BTreeSet::new(),
            truncated: false,
        }
    }

    /// Offer a matching candidate; `true` when the set changed. A value is
    /// shown cut to [`DISPLAY_MAX_BYTES`]; a whole payload's text (a key)
    /// whole, so it can always be sent back. A text seen again keeps the
    /// better rank and folds in the payload; folding alone is no change.
    pub(crate) fn offer(&mut self, value: &str, rank: R, payload: P) -> bool {
        let (display, cut) = match payload.whole() {
            true => (value, false),
            false => display_text(value),
        };
        self.offer_display(display, cut, rank, payload)
    }

    /// Offer every suggestion of `other` as [`offer`](Self::offer) offered
    /// it there, and take its truncation: for `k` the same in both, the set
    /// is what offering the candidates of both to one set gives, whatever
    /// the order (a candidate `other` dropped is beaten by `k` it kept).
    pub(crate) fn absorb(&mut self, other: Bounded<R, P>) {
        self.truncated |= other.truncated;
        for ranked in other.into_ranked() {
            self.offer_display(&ranked.text, ranked.cut, ranked.rank, ranked.payload);
        }
    }

    /// [`offer`](Self::offer) of a text already cut for display.
    fn offer_display(&mut self, display: &str, cut: bool, rank: R, payload: P) -> bool {
        if let Some(entry) = self.best.get_mut(display) {
            // Another candidate with the same display text: keep the
            // better rank, fold the payload, and flag the text if either
            // was cut.
            entry.payload.merge(payload);
            let mut changed = false;
            if cut && !entry.cut {
                entry.cut = true;
                changed = true;
            }
            if rank < entry.rank {
                let text: Box<str> = display.into();
                self.order.remove(&(entry.rank, text.clone()));
                self.order.insert((rank, text));
                entry.rank = rank;
                changed = true;
            }
            return changed;
        }
        if self.k == Some(self.order.len()) {
            let worst = self.order.last().expect("k > 0");
            if (rank, display) >= (worst.0, &*worst.1) {
                self.truncated = true;
                return false;
            }
            let (_, evicted) = self.order.pop_last().expect("k > 0");
            self.best.remove(&evicted);
            self.truncated = true;
        }
        let text: Box<str> = display.into();
        self.best.insert(text.clone(), Entry { rank, cut, payload });
        self.order.insert((rank, text));
        true
    }

    /// The suggestions, best first.
    pub(crate) fn into_ranked(mut self) -> Vec<Ranked<R, P>> {
        let mut out = Vec::with_capacity(self.order.len());
        for (rank, text) in self.order {
            let entry = self
                .best
                .remove(&text)
                .expect("every ordered text has an entry");
            out.push(Ranked {
                rank,
                text,
                cut: entry.cut,
                payload: entry.payload,
            });
        }
        out
    }
}

/// `value` cut to [`DISPLAY_MAX_BYTES`] at a character boundary, and
/// whether it was cut.
pub(crate) fn display_text(value: &str) -> (&str, bool) {
    if value.len() <= DISPLAY_MAX_BYTES {
        return (value, false);
    }
    let mut cut = DISPLAY_MAX_BYTES;
    while !value.is_char_boundary(cut) {
        cut -= 1;
    }
    (&value[..cut], true)
}

/// What the walk of one field's values in one part gave.
pub(crate) enum ValueScan {
    /// The part does not carry the field.
    Absent,
    /// Every value was offered; `changed` when the set took one.
    Scanned { changed: bool },
    /// The deadline passed mid-scan.
    Interrupted,
}

/// Offer every distinct value of `field` in an indexed part, in the
/// dictionary's (byte) order, from its dictionaries alone
/// ([`sfst::MetaReader::for_each_field_value`]), until `clock` expires.
pub(crate) fn scan_dictionary(
    meta: &sfst::MetaReader<'_>,
    field: &str,
    clock: &mut Clock,
    mut offer: impl FnMut(&[u8]) -> bool,
) -> Result<ValueScan, sfst::Error> {
    let (mut changed, mut interrupted) = (false, false);
    let present = meta.for_each_field_value(field, |value| {
        if clock.tick_expired() {
            interrupted = true;
            return ControlFlow::Break(());
        }
        changed |= offer(value);
        ControlFlow::Continue(())
    })?;
    Ok(match present {
        false => ValueScan::Absent,
        true if interrupted => ValueScan::Interrupted,
        true => ValueScan::Scanned { changed },
    })
}

/// Offer every value of a list (a tail's distinct values of one field), in
/// its order, until `clock` expires.
pub(crate) fn scan_values<'v>(
    values: impl IntoIterator<Item = &'v [u8]>,
    clock: &mut Clock,
    mut offer: impl FnMut(&[u8]) -> bool,
) -> ValueScan {
    let mut changed = false;
    for value in values {
        if clock.tick_expired() {
            return ValueScan::Interrupted;
        }
        changed |= offer(value);
    }
    ValueScan::Scanned { changed }
}

#[cfg(test)]
mod tests;
