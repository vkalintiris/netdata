use super::mmap::MemoryMap;
use crate::error::{JournalError, Result};
use crate::file::JournalFile;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "allocative", derive(allocative::Allocative))]
pub enum Direction {
    Forward,
    Backward,
}

/// Objects are only appended, so a link must move past the end of its array. systemd requires
/// the same; a link back makes a cycle, or arrays that share storage.
pub(super) fn require_forward_link(at: NonZeroU64, size: u64, next: NonZeroU64) -> Result<()> {
    if next.get() < at.get().saturating_add(size) {
        return Err(JournalError::InvalidOffsetArrayOffset);
    }
    Ok(())
}

/// A reference to a single array of offsets in the journal file
#[derive(Clone, Copy)]
#[cfg_attr(feature = "allocative", derive(allocative::Allocative))]
pub struct Node {
    offset: NonZeroU64,
    capacity: NonZeroUsize,
    // Number of items remaining in this array and subsequent arrays
    remaining_items: NonZeroUsize,
}

impl Node {
    /// Create a new offset array reference
    fn new<M: MemoryMap>(
        journal_file: &JournalFile<M>,
        offset: NonZeroU64,
        remaining_items: NonZeroUsize,
    ) -> Result<Self> {
        let array = journal_file.reader_offset_array_ref(offset)?;
        let capacity =
            NonZeroUsize::new(array.capacity()).ok_or(JournalError::EmptyOffsetArrayNode)?;

        Ok(Self {
            offset,
            capacity,
            remaining_items,
        })
    }

    /// Get the offset of this array in the file
    pub fn offset(&self) -> NonZeroU64 {
        self.offset
    }

    /// Get the maximum number of items this array can hold
    pub fn capacity(&self) -> NonZeroUsize {
        self.capacity
    }

    /// Get the number of items available in this array
    pub fn len(&self) -> NonZeroUsize {
        self.capacity.min(self.remaining_items)
    }

    /// Check whether the declared population requires another array.
    pub fn has_next(&self) -> bool {
        self.remaining_items > self.len()
    }

    /// Get the next array in the chain, if any
    pub fn next<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Option<Self>> {
        if self.remaining_items <= self.len() {
            return Ok(None);
        }

        let (next_offset, size) = {
            let array = journal_file.reader_offset_array_ref(self.offset)?;
            let next = array
                .header
                .next_offset_array
                .ok_or(JournalError::ObjectExceedsFileBounds)?;
            (next, array.header.object_header.size)
        };
        require_forward_link(self.offset, size, next_offset)?;
        let remaining_items = {
            let n = self.remaining_items.get().saturating_sub(self.len().get());
            NonZeroUsize::new(n).ok_or(JournalError::EmptyOffsetArrayNode)?
        };
        Self::new(journal_file, next_offset, remaining_items).map(Some)
    }

    /// Like `next()`, but if the reader passes over damage, a damaged array ends the chain.
    fn next_readable<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Option<Self>> {
        match self.next(journal_file) {
            Err(err) if journal_file.array_damage.pass.get() && err.is_damaged_array() => {
                journal_file.array_damage.lost_arrays.set(true);
                Ok(None)
            }
            result => result,
        }
    }

    /// Get an item at the specified index. It is `None` if the item is missing and the reader
    /// passes over damage.
    pub fn get<M: MemoryMap>(
        &self,
        journal_file: &JournalFile<M>,
        index: usize,
    ) -> Result<Option<NonZeroU64>> {
        let item = self.item(journal_file, index)?;
        if item.is_none() && !journal_file.array_damage.pass.get() {
            return Err(JournalError::InvalidOffset);
        }
        Ok(item)
    }

    /// The item at the index, or `None` if it is missing.
    fn item<M: MemoryMap>(
        &self,
        journal_file: &JournalFile<M>,
        index: usize,
    ) -> Result<Option<NonZeroU64>> {
        if index >= self.len().get() {
            return Err(JournalError::InvalidOffsetArrayIndex);
        }
        let array = journal_file.reader_offset_array_ref(self.offset)?;
        array.get(index, self.remaining_items.get())
    }

    /// A search passes over missing items. If one of them is next to the place that it found,
    /// the wanted item can be the missing one: this is an error, or counts as damage if the
    /// reader passes over damage.
    fn check_neighbor<M: MemoryMap>(
        &self,
        journal_file: &JournalFile<M>,
        index: usize,
    ) -> Result<()> {
        if self.get(journal_file, index)?.is_none() {
            journal_file.array_damage.count_missing_item();
        }
        Ok(())
    }

    /// The first or last item in a range that is not missing.
    fn outer_item<M: MemoryMap>(
        &self,
        journal_file: &JournalFile<M>,
        mut range: std::ops::Range<usize>,
        direction: Direction,
    ) -> Result<Option<(usize, NonZeroU64)>> {
        while let Some(index) = match direction {
            Direction::Forward => range.next(),
            Direction::Backward => range.next_back(),
        } {
            if let Some(offset) = self.item(journal_file, index)? {
                return Ok(Some((index, offset)));
            }
        }
        Ok(None)
    }

    fn search<M, F>(
        &self,
        journal_file: &JournalFile<M>,
        predicate: &F,
        direction: Direction,
    ) -> Result<NodeSearch>
    where
        M: MemoryMap,
        F: Fn(NonZeroU64) -> Result<bool>,
    {
        let end = self.len().get();
        let mut start = 0;
        let mut found = None;
        if direction == Direction::Backward {
            let Some((first, offset)) =
                self.outer_item(journal_file, start..end, Direction::Forward)?
            else {
                self.check_neighbor(journal_file, start)?;
                return Ok(NodeSearch::Later(None));
            };
            match predicate(offset) {
                Ok(true) => {}
                Ok(false) => {
                    if first > start {
                        self.check_neighbor(journal_file, start)?;
                    }
                    return Ok(NodeSearch::Earlier);
                }
                // The items after it can still answer.
                Err(err) if err.is_damaged_object() => {}
                Err(err) => return Err(err),
            }
            found = Some(first);
            start = first + 1;
        }
        let Some((last, offset)) =
            self.outer_item(journal_file, start..end, Direction::Backward)?
        else {
            if start < end {
                self.check_neighbor(journal_file, start)?;
            }
            return Ok(NodeSearch::Later(found));
        };
        let index = match predicate(offset) {
            Ok(true) => {
                if last + 1 < end {
                    self.check_neighbor(journal_file, last + 1)?;
                }
                return Ok(NodeSearch::Later(Some(last)));
            }
            Ok(false) => self.partition_point(journal_file, start, last, predicate)?,
            // A crash can tear the last entry. That matters only if all the others are before
            // the wanted position.
            Err(err) if err.is_damaged_object() => {
                match self.partition_point(journal_file, start, last, predicate)? {
                    index if index == last => return Err(err),
                    index => index,
                }
            }
            Err(err) => return Err(err),
        };
        if direction == Direction::Forward {
            return Ok(NodeSearch::Here(index));
        }
        let before = self.outer_item(journal_file, start..index, Direction::Backward)?;
        Ok(before
            .map(|(index, _)| index)
            .or(found)
            .map_or(NodeSearch::Earlier, NodeSearch::Here))
    }

    /// Returns the first index where the predicate returns false, or array length if
    /// the predicate is true for all elements
    pub fn partition_point<M, F>(
        &self,
        journal_file: &JournalFile<M>,
        left: usize,
        right: usize,
        predicate: F,
    ) -> Result<usize>
    where
        M: MemoryMap,
        F: Fn(NonZeroU64) -> Result<bool>,
    {
        let start = left;
        let mut left = left;
        let mut right = right;

        debug_assert!(left <= right);
        debug_assert!(right <= self.len().get());

        while left != right {
            let mid = left.midpoint(right);
            // A missing item cannot be compared: the closest one before it decides.
            match self.outer_item(journal_file, left..mid + 1, Direction::Backward)? {
                Some((index, offset)) if !predicate(offset)? => right = index,
                _ => left = mid + 1,
            }
        }

        if left > start {
            self.check_neighbor(journal_file, left - 1)?;
        }
        Ok(left)
    }
}

/// Where a search in the order of the arrays has to look for the item.
enum NodeSearch {
    Here(usize),
    /// The last item of an earlier array, if there is one.
    Earlier,
    /// This array has no item after the wanted position. Has the last item of this array.
    Later(Option<usize>),
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node")
            .field("offset", &format!("0x{:x}", self.offset))
            .field("capacity", &self.capacity)
            .field("len", &self.len())
            .field("remaining_items", &self.remaining_items)
            .finish()
    }
}

/// A linked list of offset arrays
#[derive(Copy, Clone)]
#[cfg_attr(feature = "allocative", derive(allocative::Allocative))]
pub struct List {
    head_offset: NonZeroU64,
    total_items: NonZeroUsize,
}

impl std::fmt::Debug for List {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("List")
            .field("head_offset", &format!("0x{:x}", self.head_offset))
            .field("total_items", &self.total_items)
            .finish()
    }
}

impl List {
    /// Create a new list from head offset and total items
    pub fn new(head_offset: NonZeroU64, total_items: NonZeroUsize) -> Self {
        Self {
            head_offset,
            total_items,
        }
    }

    /// Get the head array of this chain
    pub fn head<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Node> {
        Node::new(journal_file, self.head_offset, self.total_items)
    }

    /// Get the tail array of this list by traversing from head to tail
    pub fn tail<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Node> {
        let mut current = self.head(journal_file)?;

        while let Some(next) = current.next(journal_file)? {
            current = next;
        }

        Ok(current)
    }

    fn node_chain<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Arc<[Node]>> {
        let mut nodes = Vec::new();
        let mut current = self.head(journal_file)?;

        loop {
            nodes.push(current);
            let Some(next) = current.next_readable(journal_file)? else {
                break;
            };
            current = next;
        }

        Ok(Arc::from(nodes))
    }

    /// Get a cursor at the first position in the chain
    pub fn cursor_head(self) -> Cursor {
        Cursor::at_head(self)
    }

    /// Get a cursor at the last position in the chain
    pub fn cursor_tail<M: MemoryMap>(self, journal_file: &JournalFile<M>) -> Result<Cursor> {
        Cursor::at_tail(journal_file, self)
    }

    /// Finds the first item for which the predicate is false (forward), or the last item for
    /// which it is true (backward).
    ///
    /// Like `generic_array_bisect()` of libsystemd, it tests the ends of each array before it
    /// searches inside. If the entries are not in the order of the predicate (a clock moved
    /// back), a search in every array could stop too early and hide the newest entries.
    pub fn directed_partition_point<M, F>(
        self,
        journal_file: &JournalFile<M>,
        predicate: F,
        direction: Direction,
    ) -> Result<Option<Cursor>>
    where
        M: MemoryMap,
        F: Fn(NonZeroU64) -> Result<bool>,
    {
        let mut before = None;
        let mut node = self.head(journal_file)?;

        loop {
            match node.search(journal_file, &predicate, direction)? {
                NodeSearch::Here(index) => {
                    before = Some((node, index));
                    break;
                }
                NodeSearch::Earlier => break,
                NodeSearch::Later(last) => {
                    if direction == Direction::Backward {
                        before = last.map(|index| (node, index)).or(before);
                    }
                }
            }
            match node.next_readable(journal_file)? {
                Some(next) => node = next,
                None => break,
            }
        }

        Ok(before.map(|(node, index)| Cursor::at_cached_position(self, node, index, None, None)))
    }

    /// Collect all offsets in the entire list into the given vector
    pub fn collect_offsets<M: MemoryMap>(
        &self,
        journal_file: &JournalFile<M>,
        offsets: &mut Vec<NonZeroU64>,
    ) -> Result<()> {
        let mut node = self.head(journal_file)?;
        let mut limit = CollectLimit::new(journal_file)?;
        let start = offsets.len();

        loop {
            {
                limit.check(journal_file, offsets.len() - start, node.len().get())?;
                // Size by each node's real capacity: the header item count
                // may be damaged, and reserving it can overflow or abort.
                offsets.reserve(node.len().get());
                let array = journal_file.reader_offset_array_ref(node.offset())?;
                let remaining_items = node.remaining_items.get();
                array.collect_offsets(0, remaining_items, offsets)?;
            }

            match node.next(journal_file)? {
                Some(next) => node = next,
                None => break,
            }
        }

        Ok(())
    }
}

/// A cursor pointing to a specific position within an offset array chain
#[derive(Clone)]
#[cfg_attr(feature = "allocative", derive(allocative::Allocative))]
pub struct Cursor {
    list: List,
    array_offset: NonZeroU64,
    array_index: usize,
    remaining_items: NonZeroUsize,
    node: Option<Node>,
    node_index: Option<usize>,
    node_chain: Option<Arc<[Node]>>,
    cached_value: Option<NonZeroU64>,
}

impl Cursor {
    /// Number of items the cursor's list had when it was resolved.
    pub(crate) fn list_items(&self) -> usize {
        self.list.total_items.get()
    }

    pub fn head(&self) -> Self {
        if let Some(chain) = &self.node_chain {
            if let Some(node) = chain.first().copied() {
                return Self {
                    list: self.list,
                    array_offset: node.offset,
                    array_index: 0,
                    remaining_items: node.remaining_items,
                    node: Some(node),
                    node_index: Some(0),
                    node_chain: Some(Arc::clone(chain)),
                    cached_value: None,
                };
            }
        }
        Self::at_head(self.list)
    }

    /// Create a cursor at the head of the chain
    pub fn at_head(list: List) -> Self {
        Self {
            list,
            array_offset: list.head_offset,
            array_index: 0,
            remaining_items: list.total_items,
            node: None,
            node_index: None,
            node_chain: None,
            cached_value: None,
        }
    }

    /// Create a cursor at the tail of the chain
    pub fn at_tail<M: MemoryMap>(journal_file: &JournalFile<M>, list: List) -> Result<Self> {
        let chain = list.node_chain(journal_file)?;
        let node_index = chain
            .len()
            .checked_sub(1)
            .ok_or(JournalError::EmptyOffsetArrayList)?;
        let current_array = chain[node_index];

        Ok(Self {
            list,
            array_offset: current_array.offset,
            array_index: current_array.len().get() - 1,
            remaining_items: current_array.len(),
            node: Some(current_array),
            node_index: Some(node_index),
            node_chain: Some(chain),
            cached_value: None,
        })
    }

    /// Create a cursor at a specific position
    pub fn at_position<M: MemoryMap>(
        journal_file: &JournalFile<M>,
        offset_array_list: List,
        array_offset: NonZeroU64,
        array_index: usize,
        remaining_items: NonZeroUsize,
    ) -> Result<Self> {
        debug_assert!(offset_array_list.total_items >= remaining_items);

        // Verify the array exists
        let array = Node::new(journal_file, array_offset, remaining_items)?;

        // Verify the index is valid
        if array_index >= array.len().get() {
            return Err(JournalError::InvalidOffsetArrayIndex);
        }

        Ok(Self::at_cached_position(
            offset_array_list,
            array,
            array_index,
            None,
            None,
        ))
    }

    fn at_cached_position(
        list: List,
        node: Node,
        array_index: usize,
        node_index: Option<usize>,
        node_chain: Option<Arc<[Node]>>,
    ) -> Self {
        Self {
            list,
            array_offset: node.offset,
            array_index,
            remaining_items: node.remaining_items,
            node: Some(node),
            node_index,
            node_chain,
            cached_value: None,
        }
    }

    /// Get the current array this cursor points to
    pub fn node<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Node> {
        if let Some(node) = self.node {
            return Ok(node);
        }
        Node::new(journal_file, self.array_offset, self.remaining_items)
    }

    pub fn value<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Option<NonZeroU64>> {
        if let Some(value) = self.cached_value {
            return Ok(Some(value));
        }
        self.node(journal_file)?.get(journal_file, self.array_index)
    }

    /// Reads the item at the cursor. If the item is missing and the reader passes over damage,
    /// the cursor moves to the next one in the direction; `None` is the end of the list.
    pub(crate) fn materialize_value<M: MemoryMap>(
        mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<Option<(Self, NonZeroU64)>> {
        loop {
            if let Some(value) = self.cached_value {
                return Ok(Some((self, value)));
            }

            let node = self.node(journal_file)?;
            self.node = Some(node);
            self.cached_value = node.get(journal_file, self.array_index)?;
            if self.cached_value.is_none() {
                journal_file.array_damage.count_missing_item();
                let Some(next) = (match direction {
                    Direction::Forward => self.next(journal_file)?,
                    Direction::Backward => self.previous(journal_file)?,
                }) else {
                    return Ok(None);
                };
                self = next;
            }
        }
    }

    fn node_chain_position<M: MemoryMap>(
        &self,
        journal_file: &JournalFile<M>,
    ) -> Result<(Arc<[Node]>, usize)> {
        if let (Some(chain), Some(index)) = (&self.node_chain, self.node_index) {
            return Ok((Arc::clone(chain), index));
        }

        let chain = self.list.node_chain(journal_file)?;
        let Some(index) = chain
            .iter()
            .position(|node| node.offset == self.array_offset)
        else {
            return Err(JournalError::InvalidOffsetArrayOffset);
        };
        Ok((chain, index))
    }

    /// Move to the next position
    pub fn next<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Option<Self>> {
        let array_node = self.node(journal_file)?;

        // Same-node movement keeps the cached node metadata and avoids
        // rereading the offset-array object until the value itself is needed.
        if self.array_index + 1 < array_node.len().get() {
            // Next item is in the same array
            return Ok(Some(Self {
                list: self.list,
                array_offset: self.array_offset,
                array_index: self.array_index + 1,
                remaining_items: self.remaining_items,
                node: Some(array_node),
                node_index: self.node_index,
                node_chain: self.node_chain.as_ref().map(Arc::clone),
                cached_value: None,
            }));
        }

        self.next_array(journal_file, &array_node)
    }

    #[cold]
    #[inline(never)]
    fn next_array<M: MemoryMap>(
        &self,
        journal_file: &JournalFile<M>,
        array_node: &Node,
    ) -> Result<Option<Self>> {
        if !array_node.has_next() {
            return Ok(None);
        }

        let (next_array, node_index, node_chain) =
            if let (Some(chain), Some(index)) = (&self.node_chain, self.node_index) {
                let next_index = index + 1;
                let Some(next_array) = chain.get(next_index).copied() else {
                    if journal_file.array_damage.lost_arrays.get() {
                        return Ok(None);
                    }
                    return Err(JournalError::InvalidOffsetArrayOffset);
                };
                (next_array, Some(next_index), Some(Arc::clone(chain)))
            } else {
                let Some(next_array) = array_node.next_readable(journal_file)? else {
                    return Ok(None);
                };
                (next_array, None, None)
            };

        Ok(Some(Self {
            list: self.list,
            array_offset: next_array.offset,
            array_index: 0,
            remaining_items: next_array.remaining_items,
            node: Some(next_array),
            node_index,
            node_chain,
            cached_value: None,
        }))
    }

    /// Move to the previous position
    pub fn previous<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Option<Self>> {
        if self.array_index > 0 {
            // Previous item is in the same array
            let array_node = self.node(journal_file)?;
            return Ok(Some(Self {
                list: self.list,
                array_offset: self.array_offset,
                array_index: self.array_index - 1,
                remaining_items: self.remaining_items,
                node: Some(array_node),
                node_index: self.node_index,
                node_chain: self.node_chain.as_ref().map(Arc::clone),
                cached_value: None,
            }));
        }

        if self.array_offset == self.list.head_offset {
            return Ok(None);
        }

        let (chain, index) = self.node_chain_position(journal_file)?;
        let previous_index = index
            .checked_sub(1)
            .ok_or(JournalError::InvalidOffsetArrayOffset)?;
        let previous_node = chain[previous_index];

        Ok(Some(Self {
            list: self.list,
            array_offset: previous_node.offset,
            array_index: previous_node.len().get() - 1,
            remaining_items: previous_node.remaining_items,
            node: Some(previous_node),
            node_index: Some(previous_index),
            node_chain: Some(chain),
            cached_value: None,
        }))
    }

    pub fn collect_offsets<M: MemoryMap>(
        &self,
        journal_file: &JournalFile<M>,
        offsets: &mut Vec<NonZeroU64>,
    ) -> Result<()> {
        let mut node = self.node(journal_file)?;
        let mut limit = CollectLimit::new(journal_file)?;
        let start = offsets.len();

        // Copy from position in the current array
        {
            let current = node.len().get().saturating_sub(self.array_index);
            limit.check(journal_file, 0, current)?;
            let array = journal_file.reader_offset_array_ref(node.offset())?;
            let remaining_items = node.remaining_items.get();
            array.collect_offsets(self.array_index, remaining_items, offsets)?;
        }

        // Copy from subsequent arrays
        while let Some(next_node) = node.next(journal_file)? {
            limit.check(journal_file, offsets.len() - start, next_node.len().get())?;
            let array = journal_file.reader_offset_array_ref(next_node.offset())?;
            let remaining_items = next_node.remaining_items.get();
            array.collect_offsets(0, remaining_items, offsets)?;
            node = next_node;
        }

        Ok(())
    }
}

/// Every item names a distinct object of at least 16 bytes, so a chain
/// yielding more items than the file holds objects reuses storage. systemd
/// bounds the count the same way at open (journal-file.c:667-671).
///
/// The bound starts from the cached file size, which a live reader may not
/// have refreshed since the writer grew the file; it re-reads the extent once
/// before rejecting, so the healthy path makes no extra system call.
struct CollectLimit {
    limit: usize,
    refreshed: bool,
}

impl CollectLimit {
    fn new<M: MemoryMap>(journal_file: &JournalFile<M>) -> Result<Self> {
        Ok(Self {
            limit: items_in(journal_file.reader_file_size()?),
            refreshed: false,
        })
    }

    fn check<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        collected: usize,
        next: usize,
    ) -> Result<()> {
        let wanted = collected.saturating_add(next);
        if wanted <= self.limit {
            return Ok(());
        }
        if !self.refreshed {
            self.refreshed = true;
            self.limit = items_in(journal_file.reader_extent()?);
            if wanted <= self.limit {
                return Ok(());
            }
        }
        Err(JournalError::InvalidOffsetArrayOffset)
    }
}

fn items_in(file_size: u64) -> usize {
    usize::try_from(file_size / 16).unwrap_or(usize::MAX)
}

impl std::fmt::Debug for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cursor")
            .field("array_offset", &format!("0x{:x}", self.array_offset))
            .field("array_index", &self.array_index)
            .field("remaining_items", &self.remaining_items)
            .finish()
    }
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "allocative", derive(allocative::Allocative))]
pub struct InlinedCursor {
    inlined_offset: NonZeroU64,
    cursor: Option<Cursor>,
    at_inlined_offset: bool,
    pub(super) recovery_pending: bool,
    pub(super) recovered_population: bool,
    pub(super) position_pending: bool,
    pub(super) filter_direction: Option<Direction>,
}

impl InlinedCursor {
    pub(super) fn prepare_filter_direction<M: MemoryMap>(
        &mut self,
        file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<()> {
        if self.filter_direction != Some(direction) {
            *self = match direction {
                Direction::Forward => self.head(),
                Direction::Backward => self.tail(file)?,
            };
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn for_reader(
        mut self,
        journal_file: &JournalFile<impl MemoryMap>,
    ) -> Result<Option<Self>> {
        let Some(last) = journal_file.recovered_last_entry() else {
            return Ok(Some(self));
        };
        journal_file.filter_recovery_seen.set(true);
        self.recovered_population = true;
        let Some(last) = last else {
            return Ok(Some(self.empty()));
        };
        if self.inlined_offset > last {
            return Ok(Some(self.empty()));
        }
        let cursor = if let Some(cursor) = self.cursor {
            let list = cursor.list;
            let count = journal_file.recovered_posting_count(
                list.head_offset,
                list.total_items.get(),
                self.inlined_offset,
            )?;
            std::num::NonZeroUsize::new(count)
                .map(|count| List::new(list.head_offset, count).cursor_head())
        } else {
            None
        };
        let mut result = Self::new(self.inlined_offset, cursor);
        result.recovery_pending = self.recovery_pending;
        result.recovered_population = true;
        result.position_pending = self.position_pending;
        Ok(Some(result))
    }

    pub fn new(inlined_offset: NonZeroU64, cursor: Option<Cursor>) -> Self {
        Self {
            inlined_offset,
            cursor,
            at_inlined_offset: true,
            recovery_pending: false,
            recovered_population: false,
            position_pending: false,
            filter_direction: Some(Direction::Forward),
        }
    }

    pub(super) fn empty(mut self) -> Self {
        self.cursor = None;
        self.at_inlined_offset = false;
        self
    }

    fn is_empty(&self) -> bool {
        !self.at_inlined_offset && self.cursor.is_none()
    }

    pub fn head(&self) -> Self {
        if self.is_empty() {
            let mut result = self.clone();
            result.filter_direction = Some(Direction::Forward);
            return result;
        }
        Self {
            inlined_offset: self.inlined_offset,
            cursor: self.cursor.as_ref().map(Cursor::head),
            at_inlined_offset: true,
            recovery_pending: self.recovery_pending,
            recovered_population: self.recovered_population,
            position_pending: self.position_pending,
            filter_direction: Some(Direction::Forward),
        }
    }

    pub fn tail<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Self> {
        // Start with a copy of the current cursor
        let mut result = self.clone();

        // If we have an entry array list cursor, move it to the tail
        if let Some(cursor) = self.cursor.as_ref() {
            result.cursor = Some(cursor.list.cursor_tail(journal_file)?);
            result.at_inlined_offset = false;
        }

        result.filter_direction = Some(Direction::Backward);
        Ok(result)
    }

    fn next<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Option<Self>> {
        // Case 1: We're at the inlined entry, move to the first array entry
        if self.at_inlined_offset {
            if self.cursor.is_some() {
                return Ok(Some(Self {
                    inlined_offset: self.inlined_offset,
                    cursor: self.cursor.clone(),
                    at_inlined_offset: false,
                    recovery_pending: self.recovery_pending,
                    recovered_population: self.recovered_population,
                    position_pending: self.position_pending,
                    filter_direction: self.filter_direction,
                }));
            } else {
                return Ok(None);
            }
        }

        // Case 2: We're already in the entry array
        if let Some(current_cursor) = self.cursor.as_ref() {
            let next_cursor = current_cursor.next(journal_file)?;

            if next_cursor.is_some() {
                return Ok(Some(Self {
                    inlined_offset: self.inlined_offset,
                    cursor: next_cursor,
                    at_inlined_offset: false,
                    recovery_pending: self.recovery_pending,
                    recovered_population: self.recovered_population,
                    position_pending: self.position_pending,
                    filter_direction: self.filter_direction,
                }));
            } else {
                return Ok(None);
            }
        }

        // No more entries
        Ok(None)
    }

    fn previous<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Option<Self>> {
        if self.at_inlined_offset {
            return Ok(None);
        }

        if let Some(current_cursor) = self.cursor.as_ref() {
            // Try to move to the previous position in the array
            if let Some(prev_cursor) = current_cursor.previous(journal_file)? {
                // We can move back within the array
                let mut ic = self.clone();
                ic.cursor = Some(prev_cursor);
                return Ok(Some(ic));
            } else {
                // We're at the first array position, move to the inlined entry
                let mut ic = self.clone();
                ic.at_inlined_offset = true;
                return Ok(Some(ic));
            }
        }

        Ok(None)
    }

    pub fn value<M: MemoryMap>(&self, journal_file: &JournalFile<M>) -> Result<Option<NonZeroU64>> {
        // Case 1: We're at the inlined entry
        if self.at_inlined_offset {
            return Ok(Some(self.inlined_offset));
        }

        // Case 2: We're in the entry array
        if let Some(cursor) = self.cursor.as_ref() {
            return cursor.value(journal_file);
        }

        Ok(None)
    }

    pub(super) fn seek_offset<M: MemoryMap>(
        &mut self,
        file: &JournalFile<M>,
        needle: NonZeroU64,
        direction: Direction,
    ) -> Result<Option<NonZeroU64>> {
        *self = self.head();
        self.filter_direction = Some(direction);
        if self.is_empty() {
            return Ok(None);
        }
        if direction == Direction::Forward && self.inlined_offset >= needle {
            return Ok(Some(self.inlined_offset));
        }
        if direction == Direction::Backward && self.inlined_offset > needle {
            return Ok(None);
        }
        let Some(cursor) = self.cursor.as_ref() else {
            return Ok((direction == Direction::Backward).then_some(self.inlined_offset));
        };
        let list = cursor.list;
        let mut node = list.head(file)?;
        loop {
            let length = node.len().get();
            let index = node.partition_point(file, 0, length, |offset| {
                Ok(offset < needle || direction == Direction::Backward && offset == needle)
            })?;
            if direction == Direction::Backward && index == 0 {
                return self.value(file);
            }
            let slot = if direction == Direction::Backward || index == length {
                index - 1
            } else {
                index
            };
            let selected = Cursor::at_cached_position(list, node, slot, None, None);
            let selected = selected.materialize_value(file, direction)?;
            let Some((selected, value)) = selected else {
                // Only missing items are left in this direction.
                return Ok((direction == Direction::Backward).then_some(self.inlined_offset));
            };
            self.cursor = Some(selected);
            self.at_inlined_offset = false;
            if index < length || value >= needle && direction == Direction::Forward {
                return Ok(Some(value));
            }
            let Some(next) = node.next_readable(file)? else {
                return Ok((direction == Direction::Backward).then_some(value));
            };
            node = next;
        }
    }

    pub fn next_until<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        offset: NonZeroU64,
    ) -> Result<Option<NonZeroU64>> {
        if self.is_empty() {
            return Ok(None);
        }
        loop {
            // There is no value if the item is missing: go on with the next one.
            if let Some(current_offset) = self.value(journal_file)? {
                if current_offset >= offset {
                    return Ok(Some(current_offset));
                }
            } else {
                journal_file.array_damage.count_missing_item();
            }
            let Some(ic) = self.next(journal_file)? else {
                return Ok(None);
            };
            *self = ic;
        }
    }

    pub fn previous_until<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        offset: NonZeroU64,
    ) -> Result<Option<NonZeroU64>> {
        if self.is_empty() {
            return Ok(None);
        }
        loop {
            // There is no value if the item is missing: go on with the next one.
            if let Some(current_offset) = self.value(journal_file)? {
                if current_offset <= offset {
                    return Ok(Some(current_offset));
                }
            } else {
                journal_file.array_damage.count_missing_item();
            }
            let Some(ic) = self.previous(journal_file)? else {
                return Ok(None);
            };
            *self = ic;
        }
    }

    pub fn directed_partition_point<M, F>(
        &self,
        journal_file: &JournalFile<M>,
        predicate: F,
        direction: Direction,
    ) -> Result<Option<Self>>
    where
        M: MemoryMap,
        F: Fn(NonZeroU64) -> Result<bool>,
    {
        if self.is_empty() {
            return Ok(None);
        }
        let inlined_match = self.inlined_partition_candidate(&predicate, direction)?;
        let array_match = self.array_partition_candidate(journal_file, predicate, direction)?;

        let mut result = match (inlined_match, array_match) {
            (Some(best), Some(array)) => {
                Self::best_directed_match(journal_file, best, array, direction).map(Some)
            }
            (Some(best), None) => Ok(Some(best)),
            (None, Some(array)) => Ok(Some(array)),
            (None, None) => Ok(None),
        }?;
        if let Some(cursor) = &mut result {
            cursor.filter_direction = Some(direction);
        }
        Ok(result)
    }

    fn inlined_partition_candidate<F>(
        &self,
        predicate: &F,
        direction: Direction,
    ) -> Result<Option<Self>>
    where
        F: Fn(NonZeroU64) -> Result<bool>,
    {
        let predicate_matches = predicate(self.inlined_offset)?;
        match direction {
            Direction::Forward if !predicate_matches => Ok(Some(self.head())),
            Direction::Backward if predicate_matches => Ok(Some(self.head())),
            _ => Ok(None),
        }
    }

    fn array_partition_candidate<M, F>(
        &self,
        journal_file: &JournalFile<M>,
        predicate: F,
        direction: Direction,
    ) -> Result<Option<Self>>
    where
        M: MemoryMap,
        F: Fn(NonZeroU64) -> Result<bool>,
    {
        let Some(cursor) = self.cursor.as_ref() else {
            return Ok(None);
        };
        let Some(cursor) =
            cursor
                .list
                .directed_partition_point(journal_file, predicate, direction)?
        else {
            return Ok(None);
        };

        Ok(Some(Self {
            inlined_offset: self.inlined_offset,
            cursor: Some(cursor),
            at_inlined_offset: false,
            recovery_pending: self.recovery_pending,
            recovered_population: self.recovered_population,
            position_pending: self.position_pending,
            filter_direction: self.filter_direction,
        }))
    }

    fn best_directed_match<M: MemoryMap>(
        journal_file: &JournalFile<M>,
        best: Self,
        candidate: Self,
        direction: Direction,
    ) -> Result<Self> {
        let best_offset = best.value(journal_file)?;
        let candidate_offset = candidate.value(journal_file)?;
        let candidate_is_better = match direction {
            Direction::Forward => candidate_offset < best_offset,
            Direction::Backward => candidate_offset > best_offset,
        };
        if candidate_is_better {
            Ok(candidate)
        } else {
            Ok(best)
        }
    }

    pub fn collect_offsets<M: MemoryMap>(
        &self,
        journal_file: &JournalFile<M>,
        offsets: &mut Vec<NonZeroU64>,
    ) -> Result<()> {
        // Handle the inline offset first if we're at it
        if self.at_inlined_offset {
            offsets.push(self.inlined_offset);

            // If we have a cursor, collect all offsets from the beginning
            if let Some(cursor) = self.cursor.as_ref() {
                cursor.list.collect_offsets(journal_file, offsets)?;
            }
        } else if let Some(cursor) = self.cursor.as_ref() {
            // We're somewhere in the array chain, collect from current position
            cursor.collect_offsets(journal_file, offsets)?;
        }

        Ok(())
    }
}
