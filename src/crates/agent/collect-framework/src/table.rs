// SPDX-License-Identifier: GPL-3.0-or-later
//! Charts as static tables over a struct `S` that a module fills.

use nd_base::{Algorithm, ChartType};

/// What one dimension has in one update. Collected values are integers: scale fractions up in the getter and down with
/// the divisor of the dimension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Is(i64),
    /// The dimension is there, but not this sample.
    Gap,
    /// The system does not have it: the dimension is not created. Once created it gets a gap.
    Absent,
}

impl Value {
    pub fn or_absent(value: Option<impl Into<Self>>) -> Self {
        value.map_or(Self::Absent, Into::into)
    }
    pub fn or_gap(value: Option<impl Into<Self>>) -> Self {
        value.map_or(Self::Gap, Into::into)
    }
    /// A fraction, `scale` times larger. What is not a number is a gap.
    pub fn scaled(value: f64, scale: f64) -> Self {
        let value = value * scale;
        if value.is_finite() {
            Self::Is(value as i64)
        } else {
            Self::Gap
        }
    }
    pub(crate) fn sample(self) -> Option<i64> {
        match self {
            Self::Is(value) => Some(value),
            Self::Gap | Self::Absent => None,
        }
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::Is(value)
    }
}
impl From<u64> for Value {
    /// Counters above 2^63 wrap, as collected numbers do everywhere in the daemon.
    fn from(value: u64) -> Self {
        Self::Is(value.cast_signed())
    }
}
impl From<u32> for Value {
    fn from(value: u32) -> Self {
        Self::Is(value.into())
    }
}
impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Is(value.into())
    }
}

/// A multiplier or divisor.
pub enum Factor<S> {
    Fixed(i32),
    /// Known only at runtime, as the size of a page. It is asked once, when the dimension is created:
    /// `Dim { multiplier: Factor::Of(|m| m.block_size), ..dim("used").absolute(|m| m.used.into()) }`.
    Of(fn(&S) -> i32),
}

impl<S> Factor<S> {
    pub(crate) fn get(&self, s: &S) -> i32 {
        match self {
            Self::Fixed(factor) => *factor,
            Self::Of(get) => get(s),
        }
    }
}

/// One dimension of a [`ChartDef`].
pub struct Dim<S> {
    pub id: &'static str,
    /// Empty when it is the id.
    pub name: &'static str,
    pub algorithm: Algorithm,
    pub multiplier: Factor<S>,
    pub divisor: Factor<S>,
    pub hidden: bool,
    pub get: fn(&S) -> Value,
}

/// Begins a dimension: `dim("in").named("reads").scale(1, 1024).incremental(|io| io.read.into())`. The getter comes last, so
/// that its argument needs no type.
pub const fn dim(id: &'static str) -> DimBuilder {
    DimBuilder {
        id,
        name: "",
        multiplier: 1,
        divisor: 1,
        hidden: false,
    }
}

/// See [`dim`].
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct DimBuilder {
    id: &'static str,
    name: &'static str,
    multiplier: i32,
    divisor: i32,
    hidden: bool,
}

impl DimBuilder {
    pub const fn named(self, name: &'static str) -> Self {
        Self { name, ..self }
    }
    /// The multiplier and the divisor. For those known only at runtime see [`Factor`].
    pub const fn scale(self, multiplier: i32, divisor: i32) -> Self {
        Self {
            multiplier,
            divisor,
            ..self
        }
    }
    pub const fn hidden(self) -> Self {
        Self {
            hidden: true,
            ..self
        }
    }
    /// The value as it is.
    pub const fn absolute<S>(self, get: fn(&S) -> Value) -> Dim<S> {
        self.with(Algorithm::Absolute, get)
    }
    /// A counter, shown per second.
    pub const fn incremental<S>(self, get: fn(&S) -> Value) -> Dim<S> {
        self.with(Algorithm::Incremental, get)
    }
    /// A value, shown as its part of all dimensions of the chart.
    pub const fn percent_of_absolute<S>(self, get: fn(&S) -> Value) -> Dim<S> {
        self.with(Algorithm::PercentOfAbsoluteRow, get)
    }
    /// A counter, shown as its part of the increase of all dimensions of the chart.
    pub const fn percent_of_incremental<S>(self, get: fn(&S) -> Value) -> Dim<S> {
        self.with(Algorithm::PercentOfIncrementalRow, get)
    }
    const fn with<S>(self, algorithm: Algorithm, get: fn(&S) -> Value) -> Dim<S> {
        Dim {
            id: self.id,
            name: self.name,
            algorithm,
            multiplier: Factor::Fixed(self.multiplier),
            divisor: Factor::Fixed(self.divisor),
            hidden: self.hidden,
            get,
        }
    }
}

/// A chart variable that alerts read by name. None leaves the last value; NaN is a value.
pub struct Var<S> {
    pub name: &'static str,
    pub get: fn(&S) -> Option<f64>,
}

/// `yes`, `no` and `auto`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Toggle {
    No,
    Yes,
    #[default]
    Auto,
}

impl From<bool> for Toggle {
    fn from(on: bool) -> Self {
        if on { Self::Yes } else { Self::No }
    }
}

/// The option of the module that switches a chart. Several charts may share one.
#[derive(Clone, Copy, Debug)]
pub enum Switch {
    /// No option; as `auto`.
    None,
    YesNo(&'static str, bool),
    /// `yes`, `no` or `auto`.
    OnDemand(&'static str, Toggle),
}

/// One chart. In `type_id`, `id`, `family` and `title`, `{}` stands for the field of the same name of the
/// [`Instance`](crate::Instance), and in `context` for its prefix. Write one with `..ChartDef::LINE` and the like.
pub struct ChartDef<S: 'static> {
    /// The part of the chart id before the first dot.
    pub type_id: &'static str,
    pub id: &'static str,
    /// Empty: `type_id.id`.
    pub context: &'static str,
    pub family: &'static str,
    pub title: &'static str,
    pub units: &'static str,
    pub priority: i32,
    pub kind: ChartType,
    /// Empty: the plugin of the module.
    pub plugin: &'static str,
    /// Seconds. A chart that changes seldom is updated no more often than this.
    pub min_every: u32,
    pub switch: Switch,
    /// The option that switches it for one device, when it has one.
    pub device_option: &'static str,
    /// Unless its option says `yes`, the chart is created the first time that this holds.
    pub when: Option<fn(&S) -> bool>,
    pub dims: &'static [Dim<S>],
    pub vars: &'static [Var<S>],
}

impl<S> ChartDef<S> {
    pub const LINE: Self = Self::of(ChartType::Line);
    pub const AREA: Self = Self::of(ChartType::Area);
    pub const STACKED: Self = Self::of(ChartType::Stacked);

    const fn of(kind: ChartType) -> Self {
        Self {
            type_id: "",
            id: "",
            context: "",
            family: "",
            title: "",
            units: "",
            priority: 0,
            kind,
            plugin: "",
            min_every: 0,
            switch: Switch::None,
            device_option: "",
            when: None,
            dims: &[],
            vars: &[],
        }
    }

    /// Panics when a text that every chart must have is missing, or a dimension is there twice.
    pub(crate) fn check(&self) {
        let id = format!("{}.{}", self.type_id, self.id);
        assert!(!self.type_id.is_empty() && !self.id.is_empty(), "{id}: id");
        assert!(
            !self.family.is_empty() && !self.title.is_empty() && !self.units.is_empty(),
            "{id}: family, title or units"
        );
        for (at, dim) in self.dims.iter().enumerate() {
            assert!(
                self.dims.iter().take(at).all(|other| other.id != dim.id),
                "{id}: dimension {} twice",
                dim.id
            );
            assert!(!matches!(dim.divisor, Factor::Fixed(0)), "{id}: divisor");
        }
    }
}
