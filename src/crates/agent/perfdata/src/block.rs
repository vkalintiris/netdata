// SPDX-License-Identifier: GPL-3.0-or-later

//! The walk through a data block; the layout is drawn in the head of the crate. Everything borrows from the bytes.

use std::fmt;

use crate::bytes::{i32_at, i64_at, len_at, slice, u32_at, u64_at};
use crate::counter_type::{ClockSource, CounterType, Formula};
use crate::name::Name;
use crate::names::Names;
use crate::sample::{Sample, TICKS_100NS};

/// Sizes of the fixed parts. A part says its own length, which may be larger.
const DATA_BLOCK: usize = 88;
const OBJECT_TYPE: usize = 64;
const COUNTER_DEFINITION: usize = 40;
const INSTANCE_DEFINITION: usize = 24;
const COUNTER_BLOCK: usize = 4;

const SIGNATURE: [u8; 8] = *b"P\0E\0R\0F\0";

/// `PERF_NO_INSTANCES` and `PERF_NO_UNIQUE_ID`.
const NONE: i32 = -1;

/// Which part of the block is damaged or cut off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Not a data block at all: too short, another signature or byte order, or impossible lengths.
    Header,
    Object,
    CounterDefinition,
    Instance,
    CounterBlock,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let part = match self {
            Error::Header => "header",
            Error::Object => "object",
            Error::CounterDefinition => "counter definition",
            Error::Instance => "instance definition",
            Error::CounterBlock => "counter block",
        };
        write!(f, "performance data: invalid {part}")
    }
}

impl std::error::Error for Error {}

/// The clocks of the whole block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clocks {
    /// A tick counter and its ticks in a second.
    pub ticks: i64,
    pub ticks_per_second: i64,
    /// Wall-clock time in units of 100 ns.
    pub time_100ns: i64,
}

/// One snapshot.
#[derive(Debug, Clone, Copy)]
pub struct Block<'a> {
    objects: &'a [u8],
    object_count: u32,
    clocks: Clocks,
}

impl<'a> Block<'a> {
    /// Takes the bytes of one read. If they are fewer than the block says, the objects that are whole are read and
    /// the first one that is not gives an error.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Error> {
        Self::header(bytes).ok_or(Error::Header)
    }

    fn header(bytes: &'a [u8]) -> Option<Self> {
        if bytes.get(..SIGNATURE.len())? != SIGNATURE || u32_at(bytes, 8)? != 1 {
            return None;
        }
        let bytes = bytes.get(..len_at(bytes, 20)?.min(bytes.len()))?;
        let header_length = len_at(bytes, 24)?;
        if bytes.len() < DATA_BLOCK || header_length < DATA_BLOCK {
            return None;
        }

        Some(Self {
            objects: bytes.get(header_length..)?,
            object_count: u32_at(bytes, 28)?,
            clocks: Clocks {
                ticks: i64_at(bytes, 56)?,
                ticks_per_second: i64_at(bytes, 64)?,
                time_100ns: i64_at(bytes, 72)?,
            },
        })
    }

    pub fn clocks(&self) -> Clocks {
        self.clocks
    }

    pub fn objects(&self) -> Objects<'a> {
        Objects {
            rest: self.objects,
            left: self.object_count,
            clocks: self.clocks,
        }
    }

    /// The object of this name. `Ok(None)`: the block has no such object. `Err`: it was not found, but a part of the
    /// block could not be read, so it may have been there.
    pub fn object(&self, names: &Names, name: &str) -> Result<Option<Object<'a>>, Error> {
        let mut damage = None;
        for object in self.objects() {
            match object {
                Ok(object) if names.name(object.name_number) == Some(name) => {
                    return Ok(Some(object));
                }
                Ok(_) => {}
                Err(error) => damage = Some(error),
            }
        }
        damage.map_or(Ok(None), Err)
    }
}

/// The objects of a block.
#[derive(Debug, Clone)]
pub struct Objects<'a> {
    rest: &'a [u8],
    left: u32,
    clocks: Clocks,
}

impl<'a> Iterator for Objects<'a> {
    type Item = Result<Object<'a>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;

        // Without a sound length there is no way to the next object.
        let length = len_at(self.rest, 0).filter(|&length| length >= OBJECT_TYPE);
        let split = length.and_then(|length| self.rest.split_at_checked(length));
        let Some((object, rest)) = split else {
            self.left = 0;
            return Some(Err(Error::Object));
        };
        self.rest = rest;

        Some(Object::parse(object, self.clocks))
    }
}

/// One object: its counter definitions and its rows.
#[derive(Debug, Clone, Copy)]
pub struct Object<'a> {
    /// From the first counter definition to the last.
    definitions: &'a [u8],
    /// What follows the definitions.
    data: &'a [u8],
    name_number: u32,
    counter_count: u32,
    instance_count: i32,
    /// Of the names of instances; 0 is UTF-16.
    code_page: u32,
    clocks: Clocks,
    time: i64,
    frequency: i64,
}

impl<'a> Object<'a> {
    fn parse(bytes: &'a [u8], clocks: Clocks) -> Result<Self, Error> {
        let object = Self::header(bytes, clocks).ok_or(Error::Object)?;

        let mut rest = object.definitions;
        for _ in 0..object.counter_count {
            rest = definition(rest).ok_or(Error::CounterDefinition)?.1;
        }
        Ok(object)
    }

    fn header(bytes: &'a [u8], clocks: Clocks) -> Option<Self> {
        let definitions_end = len_at(bytes, 4)?;
        let header_length = len_at(bytes, 8).filter(|&length| length >= OBJECT_TYPE)?;
        Some(Self {
            definitions: bytes.get(header_length..definitions_end)?,
            data: bytes.get(definitions_end..)?,
            name_number: u32_at(bytes, 12)?,
            counter_count: u32_at(bytes, 32)?,
            instance_count: i32_at(bytes, 40).filter(|&count| count >= NONE)?,
            code_page: u32_at(bytes, 44)?,
            clocks,
            time: i64_at(bytes, 48)?,
            frequency: i64_at(bytes, 56)?,
        })
    }

    /// The number under which [`Names`] has the object's name.
    pub fn name_number(&self) -> u32 {
        self.name_number
    }

    /// False for an object with one row of values. An object with instances may have none at the moment.
    pub fn has_instances(&self) -> bool {
        self.instance_count != NONE
    }

    /// All counter definitions, bases included.
    pub fn counters(&self) -> Counters<'a> {
        Counters {
            object: *self,
            rest: self.definitions,
            left: self.counter_count,
        }
    }

    /// The counter of this name. Bases are never found.
    pub fn counter(&self, names: &Names, name: &str) -> Option<Counter> {
        let [counter] = self.columns(names, [name]);
        counter
    }

    /// The counters of these names, in this order, from one walk through the definitions. Of two definitions with
    /// one name the first counts.
    pub fn columns<const N: usize>(
        &self,
        names: &Names,
        wanted: [&str; N],
    ) -> [Option<Counter>; N] {
        let mut found = [None; N];
        for counter in self.counters().filter(|c| !c.kind.is_base()) {
            let Some(name) = names.name(counter.name_number) else {
                continue;
            };
            for (slot, wanted) in found.iter_mut().zip(wanted) {
                if slot.is_none() && wanted == name {
                    *slot = Some(counter);
                }
            }
        }
        found
    }

    /// The instances; none for an object without instances.
    pub fn instances(&self) -> Instances<'a> {
        Instances {
            rest: self.data,
            left: u32::try_from(self.instance_count).unwrap_or(0),
            code_page: self.code_page,
        }
    }

    /// The one row of an object without instances; `None` if the object has instances.
    pub fn row(&self) -> Result<Option<Row<'a>>, Error> {
        if self.has_instances() {
            return Ok(None);
        }
        let (row, _) = counter_block(self.data).ok_or(Error::CounterBlock)?;
        Ok(Some(row))
    }
}

/// Splits off the first counter definition.
fn definition(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let length = len_at(bytes, 0).filter(|&length| length >= COUNTER_DEFINITION)?;
    bytes.split_at_checked(length)
}

/// A column of an object in one block: what a counter is and where its values are. Find it once for each block and
/// use it for every row of that object.
#[derive(Debug, Clone, Copy)]
pub struct Counter {
    pub name_number: u32,
    pub kind: CounterType,
    /// `None` for a type without a value.
    value: Option<Column>,
    base: Option<Column>,
    time: i64,
    frequency: i64,
}

/// Where a number is in the counter block, and its bytes: 4 or 8.
#[derive(Debug, Clone, Copy)]
struct Column {
    offset: usize,
    width: usize,
}

/// The counter definitions of an object.
#[derive(Debug, Clone)]
pub struct Counters<'a> {
    object: Object<'a>,
    rest: &'a [u8],
    left: u32,
}

impl Iterator for Counters<'_> {
    type Item = Counter;

    fn next(&mut self) -> Option<Counter> {
        self.left = self.left.checked_sub(1)?;
        let (this, rest) = definition(self.rest)?;
        self.rest = rest;

        let kind = CounterType(u32_at(this, 28)?);
        // The type says how wide the value is, with one exception: an average timer has 4 bytes by its type, but
        // Microsoft's own sample reads 8. There the size field decides.
        let width = match kind {
            CounterType::AVERAGE_TIMER if u32_at(this, 32)? == 8 => Some(8),
            _ => kind.width(),
        };
        let offset = len_at(this, 36)?;
        let (time, frequency) = match kind.clock() {
            ClockSource::Object => (self.object.time, self.object.frequency),
            ClockSource::Nanos100 => (self.object.clocks.time_100ns, TICKS_100NS),
            ClockSource::Ticks => (
                self.object.clocks.ticks,
                self.object.clocks.ticks_per_second,
            ),
        };

        let needs_base = matches!(
            kind.formula(),
            Some(
                Formula::PrecisionPercent
                    | Formula::SampleFraction
                    | Formula::RawFraction
                    | Formula::AverageTime
                    | Formula::AverageCount
            )
        );
        let base = if needs_base && self.left > 0 {
            base_column(self.rest)
        } else {
            None
        };

        Some(Counter {
            name_number: u32_at(this, 4)?,
            kind,
            value: width.map(|width| Column { offset, width }),
            base,
            time,
            frequency,
        })
    }
}

/// The first of these definitions, if it is a base.
fn base_column(definitions: &[u8]) -> Option<Column> {
    let (this, _) = definition(definitions)?;
    let kind = CounterType(u32_at(this, 28)?);
    Some(Column {
        offset: len_at(this, 36)?,
        width: kind.width().filter(|_| kind.is_base())?,
    })
}

/// Splits off the first counter block.
fn counter_block(bytes: &[u8]) -> Option<(Row<'_>, &[u8])> {
    let length = len_at(bytes, 0).filter(|&length| length >= COUNTER_BLOCK)?;
    let (block, rest) = bytes.split_at_checked(length)?;
    Some((Row { block }, rest))
}

/// The values of one instance, or of an object without instances.
#[derive(Debug, Clone, Copy)]
pub struct Row<'a> {
    block: &'a [u8],
}

impl Row<'_> {
    fn number(&self, column: Column) -> Option<u64> {
        // The first bytes are the length of the block, never a value.
        if column.offset < COUNTER_BLOCK {
            return None;
        }
        match column.width {
            4 => u32_at(self.block, column.offset).map(u64::from),
            _ => u64_at(self.block, column.offset),
        }
    }

    /// One reading. `None` for a type without a value or with one that is not known, and for a value outside of
    /// the row. The counter must be of the object that the row is of.
    pub fn sample(&self, counter: &Counter) -> Option<Sample> {
        counter.kind.formula()?;
        let column = counter.value?;
        Some(Sample {
            kind: counter.kind,
            value: self.number(column)?,
            base: counter.base.and_then(|base| self.number(base)),
            wide: column.width == 8,
            wide_base: counter.base.is_some_and(|base| base.width == 8),
            time: counter.time,
            frequency: counter.frequency,
        })
    }
}

/// Where the parent of an instance is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parent {
    /// The name number of the parent's object.
    pub object: u32,
    /// The position of the parent among that object's instances.
    pub position: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Instance<'a> {
    /// May be empty; names need not differ from each other.
    pub name: Name<'a>,
    pub parent: Option<Parent>,
    /// Given by some providers in place of a name, or to tell equal names apart.
    pub unique_id: Option<i32>,
    pub row: Row<'a>,
}

/// The instances of an object. After an error there are no more.
#[derive(Debug, Clone)]
pub struct Instances<'a> {
    rest: &'a [u8],
    left: u32,
    code_page: u32,
}

impl<'a> Instances<'a> {
    fn read(&mut self) -> Result<Instance<'a>, Error> {
        let (definition, after) = len_at(self.rest, 0)
            .filter(|&length| length >= INSTANCE_DEFINITION)
            .and_then(|length| self.rest.split_at_checked(length))
            .ok_or(Error::Instance)?;
        let (parent, unique_id, name) = instance(definition).ok_or(Error::Instance)?;
        let (row, rest) = counter_block(after).ok_or(Error::CounterBlock)?;
        self.rest = rest;

        Ok(Instance {
            name: Name::new(name, self.code_page),
            parent,
            unique_id,
            row,
        })
    }
}

/// Parent, unique number and name of an instance definition.
fn instance(bytes: &[u8]) -> Option<(Option<Parent>, Option<i32>, &[u8])> {
    let parent_object = u32_at(bytes, 4)?;
    let parent = (parent_object != 0).then_some(Parent {
        object: parent_object,
        position: u32_at(bytes, 8)?,
    });
    let unique_id = Some(i32_at(bytes, 12)?).filter(|&id| id != NONE);

    let (offset, length) = (len_at(bytes, 16)?, len_at(bytes, 20)?);
    let name = match length {
        0 => &[],
        // A name inside the fixed part would be other fields read as text.
        _ if offset < INSTANCE_DEFINITION => return None,
        _ => slice(bytes, offset, length)?,
    };
    Some((parent, unique_id, name))
}

impl<'a> Iterator for Instances<'a> {
    type Item = Result<Instance<'a>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;
        let instance = self.read();
        if instance.is_err() {
            self.left = 0;
        }
        Some(instance)
    }
}
