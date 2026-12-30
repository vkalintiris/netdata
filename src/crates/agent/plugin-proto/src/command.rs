// SPDX-License-Identifier: GPL-3.0-or-later
//! The commands of plugins and children, one variant per keyword.
//!
//! Fields carry what the C keyword handlers would use: defaults are applied, and words C ignores are dropped.
//! `None` means the daemon must take the value from its own state (the plugin's update frequency, the current
//! chart, the clock), or that C leaves the attribute alone.

use std::borrow::Cow;
use std::num::NonZeroU32;

use nd_base::{Algorithm, ChartType, SnFlags, StorageNumber};

use crate::dyncfg::{self, Cmds, ConfigType, SourceType, Status};
use crate::number::{self, Encoded};
use crate::{
    CHART_SLOT_MAX, DIMENSION_SLOT_MAX, FUNCTION_PRIORITY_DEFAULT, FUNCTION_TIMEOUT_DEFAULT,
    LINE_MAX,
};
use crate::{MAX_WORDS, Words};
use nd_text::number::{str2uint64, str2uint64_hex};

/// A chart or dimension cache index. `None` when the line has no `SLOT:`, or one that cannot be used.
pub type Slot = Option<NonZeroU32>;

/// The flags of a value that was not collected.
pub const EMPTY_SLOT: SnFlags = SnFlags(StorageNumber::EMPTY.0);

/// The status of a function result whose plugin sent one the daemon does not accept.
pub const BACKEND_RESPONSE_INVALID: i32 = 591;

/// A user permission set, the `HTTP_ACCESS` bits of C.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Access(pub u32);

impl Access {
    pub const ALL: Self = Self(0x7ff);
    /// The old role `any`.
    pub const ANY: Self = Self(0x08);
    /// The old role `member`.
    pub const MEMBER: Self = Self(0x1b);
    /// The old role `admin`.
    pub const ADMIN: Self = Self(0x7b);

    /// From hex, with or without `0x`. Unknown bits are dropped.
    pub fn from_hex(word: &[u8]) -> Self {
        let hex = match word {
            [b'0', b'x' | b'X', rest @ ..] => rest,
            _ => word,
        };
        Self(str2uint64_hex(hex).0 as u32 & Self::ALL.0)
    }

    /// `http_access_from_hex_mapping_old_roles()`: hex, or one of the old role names.
    pub fn from_hex_or_role(word: &[u8]) -> Self {
        match word {
            b"any" | b"all" => Self::ANY,
            b"member" | b"members" => Self::MEMBER,
            b"admin" | b"admins" => Self::ADMIN,
            _ => Self::from_hex(word),
        }
    }
}

/// The dimension value types a `DIMENSION` line can ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueType {
    Int,
    Float,
}

/// The options of `CHART`, when the word is not empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ChartOptions {
    pub obsolete: bool,
    pub hidden: bool,
    pub store_first: bool,
}

/// `CHART`: defines a chart and makes it current.
#[derive(Clone, Debug, PartialEq)]
pub struct Chart<'a> {
    pub slot: Slot,
    pub kind: &'a [u8],
    pub id: &'a [u8],
    /// Without the `type.` prefix; `None` when it says nothing the id does not.
    pub name: Option<&'a [u8]>,
    pub title: &'a [u8],
    pub units: &'a [u8],
    pub family: Option<&'a [u8]>,
    pub context: Option<&'a [u8]>,
    pub chart_type: ChartType,
    pub priority: i32,
    /// `None`: the plugin's own. A number outside `int` is -1.
    pub update_every: Option<i32>,
    /// `None` (no options) leaves obsolete and hidden alone and clears `store_first`.
    pub options: Option<ChartOptions>,
    /// `None`: the plugin's file name.
    pub plugin: Option<&'a [u8]>,
    pub module: Option<&'a [u8]>,
}

/// `DIMENSION`: defines a dimension of the current chart. The flags are all re-evaluated by each definition.
#[derive(Clone, Debug, PartialEq)]
pub struct Dimension<'a> {
    pub slot: Slot,
    pub id: &'a [u8],
    pub name: Option<&'a [u8]>,
    pub algorithm: Algorithm,
    pub multiplier: i64,
    pub divisor: i64,
    pub obsolete: bool,
    pub hidden: bool,
    /// `noreset` or `nooverflow`.
    pub no_reset_detection: bool,
    /// `None` keeps the current type.
    pub value_type: Option<ValueType>,
}

/// `BEGIN`: starts a collection of a chart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Begin<'a> {
    pub slot: Slot,
    /// `None` is valid only when the slot already names a chart.
    pub id: Option<&'a [u8]>,
    /// Since the previous collection; 0 when unknown.
    pub microseconds: u64,
}

/// `SET`: a collected value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Set<'a> {
    pub slot: Slot,
    pub dimension: &'a [u8],
    /// `None`: not collected. Decode as a double for float dimensions, else as a signed integer.
    pub value: Option<Encoded<'a>>,
}

/// `END`: completes the collection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct End {
    /// 0 means now.
    pub tv_sec: i64,
    pub tv_usec: i64,
    pub pending_next: bool,
}

/// `BEGIN2`: starts an interpolated collection of a chart. The numbers keep their wire form for forwarding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Begin2<'a> {
    pub slot: Slot,
    pub id: &'a [u8],
    pub update_every: Encoded<'a>,
    pub end_time: Encoded<'a>,
    /// A leading `#` means the end time; see [`Begin2::wall_clock`].
    pub wall_clock_time: Encoded<'a>,
}

impl Begin2<'_> {
    /// The wall clock of the child, given the decoded end time.
    #[inline]
    pub fn wall_clock(&self, end_time: i64) -> i64 {
        if self.wall_clock_time.0.first() == Some(&b'#') {
            end_time
        } else {
            self.wall_clock_time.as_time()
        }
    }
}

/// A collected value in the type it was sent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Collected {
    Int(i64),
    Float(f64),
}

/// `SET2`: one dimension of an interpolated collection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Set2<'a> {
    pub slot: Slot,
    pub dimension: &'a [u8],
    pub collected: Encoded<'a>,
    /// `None` (sent as `#`): the value is the collected one.
    pub value: Option<Encoded<'a>>,
    /// The value word as received, for forwarding.
    pub value_raw: &'a [u8],
    pub flags: SnFlags,
}

/// The numbers of a [`Set2`], decoded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub collected: Collected,
    pub value: f64,
    pub flags: SnFlags,
}

/// A value that is not finite or is flagged empty is stored as NaN with the empty flags.
#[inline]
fn stored(value: f64, flags: SnFlags) -> (f64, SnFlags) {
    if !value.is_finite() || flags == EMPTY_SLOT {
        (f64::NAN, EMPTY_SLOT)
    } else {
        (value, flags)
    }
}

impl Set2<'_> {
    /// `sent_float`: the dimension is a float one and the sender has the float baseline capability.
    #[inline]
    pub fn sample(&self, sent_float: bool) -> Sample {
        let collected = if sent_float {
            Collected::Float(self.collected.as_f64())
        } else {
            Collected::Int(self.collected.as_i64())
        };
        let value = match (self.value, collected) {
            (Some(value), _) => value.as_f64(),
            (None, Collected::Float(f)) => f,
            (None, Collected::Int(i)) => i as f64,
        };
        let (value, flags) = stored(value, self.flags);
        Sample {
            collected,
            value,
            flags,
        }
    }
}

/// Which variables a `VARIABLE` line names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariableScope {
    /// No keyword: the chart's when there is a current chart, else the host's.
    Current,
    Host,
    Chart,
}

/// `VARIABLE`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Variable<'a> {
    pub scope: VariableScope,
    pub name: &'a [u8],
    /// `None` when empty; C logs it and sets nothing. [`number::f64_prefix`] tells how much of it is a number.
    pub value: Option<Encoded<'a>>,
}

/// `CLABEL`: a label of the current chart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChartLabel<'a> {
    pub name: &'a [u8],
    pub value: &'a [u8],
    pub source: i64,
}

/// `LABEL`: a host label, kept until `OVERWRITE`.
#[derive(Clone, Debug, PartialEq)]
pub struct HostLabel<'a> {
    pub name: &'a [u8],
    pub source: i64,
    /// An unquoted value of several words is joined with single spaces.
    pub value: Cow<'a, [u8]>,
}

/// A machine GUID, written lower case with hyphens.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct MachineGuid(pub [u8; 16]);

impl MachineGuid {
    /// `uuid_parse_flexi()`: 32 hex digits with no hyphens or four. Bytes after the last digit are ignored.
    pub fn parse(word: &[u8]) -> Option<Self> {
        let hex = |i: usize| word.get(i).and_then(|&c| char::from(c).to_digit(16));
        let (mut at, mut hyphens, mut bytes) = (0, 0, [0u8; 16]);
        for byte in &mut bytes {
            if word.get(at) == Some(&b'-') {
                at += 1;
                hyphens += 1;
                if hyphens > 4 {
                    return None;
                }
            }
            *byte = (hex(at)? * 16 + hex(at + 1)?) as u8;
            at += 2;
        }
        (hyphens == 0 || hyphens == 4).then_some(Self(bytes))
    }
}

impl std::fmt::Display for MachineGuid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, byte) in self.0.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for MachineGuid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MachineGuid({self})")
    }
}

/// `HOST_LABEL`: a label of the virtual host being defined.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DefineLabel<'a> {
    pub name: &'a [u8],
    pub value: &'a [u8],
    /// Set when the label is `_node_stale_after_seconds`.
    pub node_stale_after_seconds: Option<u32>,
}

/// `FUNCTION`: registers a function. Without `GLOBAL` it is still registered for the whole host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Function<'a> {
    pub global: bool,
    pub name: &'a [u8],
    pub timeout_s: i32,
    pub help: &'a [u8],
    pub tags: Option<&'a [u8]>,
    pub access: Access,
    pub priority: i32,
    pub version: u32,
}

/// The content types a function result may have; anything else is served as plain text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultFormat {
    Json,
    Yaml,
    TextYaml,
    Html,
    Xml,
    TextXml,
    Plain,
}

impl ResultFormat {
    pub fn from_name(name: &[u8]) -> Self {
        match name {
            b"application/json" | b"json" => Self::Json,
            b"application/yaml" => Self::Yaml,
            b"text/yaml" => Self::TextYaml,
            b"text/html" | b"html" => Self::Html,
            b"application/xml" | b"xml" => Self::Xml,
            b"text/xml" => Self::TextXml,
            _ => Self::Plain,
        }
    }
    pub const fn name(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Yaml => "application/yaml",
            Self::TextYaml => "text/yaml",
            Self::Html => "text/html",
            Self::Xml => "application/xml",
            Self::TextXml => "text/xml",
            Self::Plain => "text/plain",
        }
    }
}

/// `FUNCTION_RESULT_BEGIN`: the body follows, until `FUNCTION_RESULT_END`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResultBegin<'a> {
    /// C accepts a line that lacks it, and consumes the body.
    pub transaction: Option<&'a [u8]>,
    /// Only final statuses pass; others become [`BACKEND_RESPONSE_INVALID`].
    pub status: i32,
    /// `None` keeps the content type the call had.
    pub format: Option<ResultFormat>,
    /// Seconds since the epoch; not after now means do not cache.
    pub expires: i64,
}

/// `FUNCTION_PROGRESS`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress<'a> {
    pub transaction: Option<&'a [u8]>,
    pub done: u32,
    pub all: u32,
}

/// The restore fields that may end a `CONFIG` line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Restore<'a> {
    pub generation: &'a [u8],
    /// Present on `create` only.
    pub role: Option<&'a [u8]>,
}

/// `CONFIG id create`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConfigCreate<'a> {
    pub status: Status,
    pub config_type: ConfigType,
    pub path: Option<&'a [u8]>,
    pub source_type: SourceType,
    pub source: Option<&'a [u8]>,
    pub cmds: Cmds,
    pub view_access: Access,
    pub edit_access: Access,
    pub restore: Option<Restore<'a>>,
}

/// What a `CONFIG` line does. Action names are case sensitive.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConfigAction<'a> {
    Create(ConfigCreate<'a>),
    /// `unlist` only comes with a generation; without one the line is a plain delete.
    Delete {
        generation: Option<&'a [u8]>,
        unlist: bool,
    },
    Status {
        status: Status,
        generation: Option<&'a [u8]>,
    },
    /// `restore-v1 <generation> <revision>`: a child resumes.
    Resume {
        generation: &'a [u8],
        revision: u64,
    },
    /// C logs it and accepts the line.
    Unknown(&'a [u8]),
}

/// `CONFIG`. It is always about the local host, whatever host is selected.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config<'a> {
    pub id: &'a [u8],
    pub action: ConfigAction<'a>,
}

/// `CHART_DEFINITION_END`: the retention of the child, which starts replication.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DefinitionEnd {
    pub first_entry: i64,
    pub last_entry: i64,
    /// `None`: now.
    pub wall_clock_time: Option<i64>,
}

/// `RBEGIN`: one point in time of a replication reply.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplayBegin<'a> {
    pub slot: Slot,
    /// `None`: the current chart.
    pub id: Option<&'a [u8]>,
    /// Start and end; `None` unless both are on the line.
    pub window: Option<(i64, i64)>,
    pub child_now: Option<i64>,
}

/// An accepted replication window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayWindow {
    pub start_time: i64,
    pub end_time: i64,
    /// The child's clock, or ours when it sent none.
    pub wall_clock_time: i64,
}

impl ReplayBegin<'_> {
    /// The window, if its times make sense; otherwise the following `RSET` lines must be ignored.
    pub fn accept(&self, update_every: i64, now: i64) -> Option<ReplayWindow> {
        let (start_time, end_time) = self.window?;
        let (wall_clock_time, tolerance) = match self.child_now {
            Some(t) if t > 0 => (t, update_every.saturating_add(1)),
            _ => (now, update_every.saturating_add(5)),
        };
        let limit = wall_clock_time.saturating_add(tolerance);
        (start_time > 0 && start_time < end_time && limit > start_time && limit > end_time)
            .then_some(ReplayWindow {
                start_time,
                end_time,
                wall_clock_time,
            })
    }
}

/// `RSET`: a replicated value. Ignored, whatever it holds, while no window is open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplaySet<'a> {
    pub slot: Slot,
    pub dimension: Option<&'a [u8]>,
    pub value: Encoded<'a>,
    pub flags: SnFlags,
}

impl ReplaySet<'_> {
    /// The value to store and its flags.
    #[inline]
    pub fn sample(&self) -> (f64, SnFlags) {
        // an empty or missing value is "NAN", which no decoder reads as a number: it parses as 0
        let value = if self.value.0.is_empty() {
            number::f64_prefix(b"NAN").0
        } else {
            self.value.as_f64()
        };
        stored(value, self.flags)
    }
}

/// `RDSTATE`: the collection state of a dimension. Ignored while no window is open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplayDimensionState<'a> {
    pub slot: Slot,
    pub dimension: Option<&'a [u8]>,
    pub last_collected_ut: u64,
    /// Decode by the type of the dimension, as for [`Set2`]; empty reads as zero.
    pub last_collected_value: Encoded<'a>,
    pub last_calculated_value: f64,
    pub last_stored_value: f64,
}

/// `RSSTATE`: the collection state of the chart. Ignored while no window is open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplayChartState {
    pub last_collected_ut: u64,
    pub last_updated_ut: u64,
}

/// `REND`: ends a replication reply.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplayEnd {
    pub update_every: i64,
    pub first_entry: i64,
    pub last_entry: i64,
    pub start_streaming: bool,
    pub first_requested: i64,
    pub last_requested: i64,
    /// `None`: now.
    pub child_world_time: Option<i64>,
}

/// The range of the request that a `REND` answers, as the child repeats it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Echoed {
    /// None, as for a request for no history.
    Nothing,
    /// It ended here.
    Until(i64),
    /// Only one of its times is set: it was a request, but does not say where to go on.
    Half,
}

impl ReplayEnd {
    pub fn echoed(&self) -> Echoed {
        match (self.first_requested, self.last_requested) {
            (0, 0) => Echoed::Nothing,
            (0, _) | (_, 0) => Echoed::Half,
            (_, before) => Echoed::Until(before),
        }
    }
}

/// The kinds of `JSON` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonKind {
    StreamPath,
    MlModel,
    /// Read and thrown away.
    Unknown,
}

impl JsonKind {
    pub fn from_name(name: &[u8]) -> Self {
        match name {
            b"STREAM_PATH" => Self::StreamPath,
            b"ML_MODEL" => Self::MlModel,
            _ => Self::Unknown,
        }
    }
}

/// One line of a plugin or a child.
#[derive(Clone, Debug, PartialEq)]
pub enum Command<'a> {
    Begin2(Begin2<'a>),
    Set2(Set2<'a>),
    End2,
    Begin(Begin<'a>),
    Set(Set<'a>),
    End(End),
    Chart(Chart<'a>),
    Dimension(Dimension<'a>),
    Variable(Variable<'a>),
    ChartLabel(ChartLabel<'a>),
    ChartLabelCommit,
    HostLabel(HostLabel<'a>),
    Overwrite,
    Function(Function<'a>),
    FunctionDel {
        global: bool,
        name: &'a [u8],
    },
    ResultBegin(ResultBegin<'a>),
    Progress(Progress<'a>),
    ChartDefinitionEnd(DefinitionEnd),
    ReplayBegin(ReplayBegin<'a>),
    ReplaySet(ReplaySet<'a>),
    ReplayDimensionState(ReplayDimensionState<'a>),
    ReplayChartState(ReplayChartState),
    ReplayEnd(ReplayEnd),
    /// `claim_id` is all zeros when the child sends `NULL`.
    ClaimedId {
        machine_guid: MachineGuid,
        machine_guid_raw: &'a [u8],
        claim_id: [u8; 16],
    },
    /// The payload follows, until `JSON_PAYLOAD_END`.
    Json(JsonKind),
    HostDefine {
        guid: MachineGuid,
        hostname: &'a [u8],
    },
    HostLabelDefine(DefineLabel<'a>),
    HostDefineEnd,
    /// `None` selects the local host.
    Host(Option<MachineGuid>),
    Config(Config<'a>),
    TrustDurations(bool),
    Flush,
    Disable,
    Exit,
    Keepalive,
    /// A retired keyword, accepted and ignored.
    Obsolete,
}

#[inline]
fn non_empty(word: Option<&[u8]>) -> Option<&[u8]> {
    word.filter(|w| !w.is_empty())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    memchr::memmem::find(haystack, needle).is_some()
}

/// The first argument and the slot: a `SLOT:` word is consumed even when its value cannot be used.
#[inline]
fn slotted<'a>(words: &mut Words<'a>, max: u32) -> (Slot, Option<&'a [u8]>) {
    let first = words.next();
    match first {
        Some([b'S', b'L', b'O', b'T', b':', value @ ..]) => {
            let slot = number::u64_encoded(value);
            let slot = if slot <= u64::from(max) {
                NonZeroU32::new(slot as u32)
            } else {
                None
            };
            (slot, words.next())
        }
        _ => (None, first),
    }
}

/// Why a line is rejected; C drops the connection.
pub(crate) type Reason = &'static str;
const MISSING: Reason = "missing parameters";
const BAD_GUID: Reason = "cannot parse MACHINE_GUID - is it a valid UUID?";

#[inline]
pub(crate) fn begin2(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (slot, id) = slotted(&mut words, CHART_SLOT_MAX);
    let (Some(id), Some(update_every), Some(end_time), Some(wall)) =
        (id, words.next(), words.next(), words.next())
    else {
        return Err(MISSING);
    };
    Ok(Command::Begin2(Begin2 {
        slot,
        id,
        update_every: Encoded(update_every),
        end_time: Encoded(end_time),
        wall_clock_time: Encoded(wall),
    }))
}

fn storage_flags(word: &[u8]) -> SnFlags {
    let mut flags = SnFlags::NONE;
    for &c in word {
        match c {
            b'A' => flags = flags.with(SnFlags::NOT_ANOMALOUS),
            b'R' => flags = flags.with(SnFlags::RESET),
            b'E' => return EMPTY_SLOT,
            _ => {}
        }
    }
    flags
}

#[inline]
pub(crate) fn set2(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (slot, dimension) = slotted(&mut words, DIMENSION_SLOT_MAX);
    let (Some(dimension), Some(collected), Some(value), Some(flags)) =
        (dimension, words.next(), words.next(), words.next())
    else {
        return Err(MISSING);
    };
    if dimension.is_empty() {
        return Err("missing dimension id");
    }
    Ok(Command::Set2(Set2 {
        slot,
        dimension,
        collected: Encoded(collected),
        value: (value.first() != Some(&b'#')).then_some(Encoded(value)),
        value_raw: value,
        flags: storage_flags(flags),
    }))
}

pub(crate) fn begin(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (slot, id) = slotted(&mut words, CHART_SLOT_MAX);
    let id = non_empty(id);
    if id.is_none() && slot.is_none() {
        return Err("missing chart id");
    }
    let microseconds = non_empty(words.next()).map_or(0, |w| number::decimal_i64(w).max(0) as u64);
    Ok(Command::Begin(Begin {
        slot,
        id,
        microseconds,
    }))
}

pub(crate) fn set(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (slot, dimension) = slotted(&mut words, DIMENSION_SLOT_MAX);
    let dimension = non_empty(dimension).ok_or("missing dimension id")?;
    let value = non_empty(words.next()).map(Encoded);
    Ok(Command::Set(Set {
        slot,
        dimension,
        value,
    }))
}

pub(crate) fn end(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let mut time = || non_empty(words.next()).map_or(0, number::decimal_i64);
    let (tv_sec, tv_usec) = (time(), time());
    let pending_next = non_empty(words.next()).is_some();
    Ok(Command::End(End {
        tv_sec,
        tv_usec,
        pending_next,
    }))
}

pub(crate) fn chart(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (slot, full_id) = slotted(&mut words, CHART_SLOT_MAX);
    let full_id = full_id.ok_or(MISSING)?;
    let dot = memchr::memchr(b'.', full_id).ok_or(MISSING)?;
    let (kind, id) = (&full_id[..dot], &full_id[dot + 1..]);
    if kind.is_empty() || id.is_empty() {
        return Err(MISSING);
    }

    let name = non_empty(words.next()).and_then(|name| {
        let name = match name.strip_prefix(kind) {
            Some([b'.', rest @ ..]) => rest,
            _ => name,
        };
        let redundant = name == id
            || name.eq_ignore_ascii_case(b"NULL")
            || name.eq_ignore_ascii_case(b"(NULL)");
        non_empty(Some(name)).filter(|_| !redundant)
    });
    let title = words.next().unwrap_or(b"");
    let units = words.next().unwrap_or(b"unknown");
    let family = non_empty(words.next());
    let context = non_empty(words.next());
    let chart_type = words
        .next()
        .and_then(|w| std::str::from_utf8(w).ok())
        .map_or(ChartType::Line, ChartType::from_name);
    let priority = non_empty(words.next()).map_or(1000, number::decimal_i32);
    let update_every = non_empty(words.next())
        .map(|w| i32::try_from(number::decimal_i64(w)).unwrap_or(-1))
        .filter(|&v| v != 0);
    let options = non_empty(words.next()).map(|o| ChartOptions {
        obsolete: contains(o, b"obsolete"),
        hidden: contains(o, b"hidden"),
        store_first: contains(o, b"store_first"),
    });
    let plugin = non_empty(words.next());
    let module = words.next();

    Ok(Command::Chart(Chart {
        slot,
        kind,
        id,
        name,
        title,
        units,
        family,
        context,
        chart_type,
        priority,
        update_every,
        options,
        plugin,
        module,
    }))
}

pub(crate) fn dimension(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (slot, id) = slotted(&mut words, DIMENSION_SLOT_MAX);
    let id = non_empty(id).ok_or("missing dimension id")?;
    let name = words.next();
    let algorithm = words
        .next()
        .and_then(|w| std::str::from_utf8(w).ok())
        .map_or(Algorithm::Absolute, Algorithm::from_name);
    let mut factor = || match non_empty(words.next()).map_or(1, number::i64_encoded) {
        0 => 1,
        n => n,
    };
    let (multiplier, divisor) = (factor(), factor());
    let options = words.next().unwrap_or(b"");
    let value_type = if contains(options, b"type=float") {
        Some(ValueType::Float)
    } else if contains(options, b"type=int") {
        Some(ValueType::Int)
    } else {
        None
    };
    Ok(Command::Dimension(Dimension {
        slot,
        id,
        name,
        algorithm,
        multiplier,
        divisor,
        obsolete: contains(options, b"obsolete"),
        hidden: contains(options, b"hidden"),
        no_reset_detection: contains(options, b"noreset") || contains(options, b"nooverflow"),
        value_type,
    }))
}

pub(crate) fn variable(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let mut name = words.next();
    let scope = match name {
        Some(b"GLOBAL" | b"HOST") => VariableScope::Host,
        Some(b"LOCAL" | b"CHART") => VariableScope::Chart,
        _ => VariableScope::Current,
    };
    if scope != VariableScope::Current {
        name = words.next();
    }
    let name = non_empty(name).ok_or("missing variable name")?;
    let value = non_empty(words.next()).map(Encoded);
    Ok(Command::Variable(Variable { scope, name, value }))
}

pub(crate) fn chart_label(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (Some(name), Some(value), Some(source)) = (words.next(), words.next(), words.next()) else {
        return Err(MISSING);
    };
    Ok(Command::ChartLabel(ChartLabel {
        name,
        value,
        source: number::decimal_i64(source),
    }))
}

/// Joins the words of an unquoted label value, truncating where C's buffer ends.
fn joined<'a>(first: &'a [u8], second: &'a [u8], rest: Words<'a>) -> Vec<u8> {
    let mut value = Vec::new();
    let mut remaining = LINE_MAX;
    for (i, word) in [first, second].into_iter().chain(rest).enumerate() {
        if remaining <= 2 {
            break;
        }
        if i > 0 {
            value.push(b' ');
            remaining -= 1;
        }
        let length = word.len().min(remaining);
        value.extend_from_slice(&word[..length]);
        remaining -= length;
    }
    value
}

pub(crate) fn host_label(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (Some(name), Some(source), Some(first)) = (words.next(), words.next(), words.next()) else {
        return Err(MISSING);
    };
    let value = match words.next() {
        None => Cow::Borrowed(first),
        Some(second) => Cow::Owned(joined(first, second, words)),
    };
    Ok(Command::HostLabel(HostLabel {
        name,
        source: number::decimal_i64(source),
        value,
    }))
}

pub(crate) fn function(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let mut name = words.next();
    let global = name == Some(b"GLOBAL");
    if global {
        name = words.next();
    }
    let (Some(name), Some(timeout), Some(help)) = (name, words.next(), words.next()) else {
        return Err(MISSING);
    };
    let tags = words.next();
    let access = words
        .next()
        .map_or(Access::default(), Access::from_hex_or_role);
    let positive =
        |word: Option<&[u8]>, default: i32| match non_empty(word).map(number::decimal_i32) {
            Some(n) if n > 0 => n,
            _ => default,
        };
    let priority = positive(words.next(), FUNCTION_PRIORITY_DEFAULT);
    let version = non_empty(words.next()).map_or(0, number::decimal_u32);
    Ok(Command::Function(Function {
        global,
        name,
        timeout_s: positive(Some(timeout), FUNCTION_TIMEOUT_DEFAULT),
        help,
        tags,
        access,
        priority,
        version,
    }))
}

pub(crate) fn function_del(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let mut name = words.next();
    let global = name == Some(b"GLOBAL");
    if global {
        name = words.next();
    }
    let name = non_empty(name).ok_or("missing function name")?;
    Ok(Command::FunctionDel { global, name })
}

pub(crate) fn result_begin(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let transaction = words.next();
    let code = non_empty(words.next()).map_or(0, number::decimal_i32);
    let format = non_empty(words.next()).map(ResultFormat::from_name);
    let expires = non_empty(words.next()).map_or(0, number::decimal_i64);
    let status = match code {
        200..=299 | 304 | 400..=599 => code,
        _ => BACKEND_RESPONSE_INVALID,
    };
    Ok(Command::ResultBegin(ResultBegin {
        transaction,
        status,
        format,
        expires,
    }))
}

pub(crate) fn progress(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let transaction = words.next();
    let done = words.next().map_or(0, number::decimal_u32);
    let all = words.next().map_or(0, number::decimal_u32);
    Ok(Command::Progress(Progress {
        transaction,
        done,
        all,
    }))
}

pub(crate) fn definition_end(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let mut time = || non_empty(words.next()).map(|w| number::decimal_u64(w) as i64);
    let first_entry = time().unwrap_or(0);
    let last_entry = time().unwrap_or(0);
    let wall_clock_time = time();
    Ok(Command::ChartDefinitionEnd(DefinitionEnd {
        first_entry,
        last_entry,
        wall_clock_time,
    }))
}

pub(crate) fn replay_begin(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (slot, id) = slotted(&mut words, CHART_SLOT_MAX);
    let start = words.next().map(Encoded);
    let end = words.next().map(Encoded);
    let child_now = words.next().map(|w| Encoded(w).as_time());
    let window = start
        .zip(end)
        .map(|(start, end)| (start.as_time(), end.as_time()));
    Ok(Command::ReplayBegin(ReplayBegin {
        slot,
        id: non_empty(id),
        window,
        child_now,
    }))
}

pub(crate) fn replay_set(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (slot, dimension) = slotted(&mut words, DIMENSION_SLOT_MAX);
    let value = Encoded(words.next().unwrap_or(b""));
    let flags = storage_flags(words.next().unwrap_or(b""));
    Ok(Command::ReplaySet(ReplaySet {
        slot,
        dimension,
        value,
        flags,
    }))
}

pub(crate) fn replay_dimension_state(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (slot, dimension) = slotted(&mut words, DIMENSION_SLOT_MAX);
    let mut next = || Encoded(words.next().unwrap_or(b""));
    Ok(Command::ReplayDimensionState(ReplayDimensionState {
        slot,
        dimension,
        last_collected_ut: next().as_u64(),
        last_collected_value: next(),
        last_calculated_value: next().as_f64(),
        last_stored_value: next().as_f64(),
    }))
}

pub(crate) fn replay_chart_state(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let mut next = || words.next().map_or(0, number::u64_encoded);
    let (last_collected_ut, last_updated_ut) = (next(), next());
    Ok(Command::ReplayChartState(ReplayChartState {
        last_collected_ut,
        last_updated_ut,
    }))
}

pub(crate) fn replay_end(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let mut next = || words.next().ok_or("malformed REND command");
    let time = |word: &[u8]| Encoded(word).as_time();
    let update_every = time(next()?);
    let first_entry = time(next()?);
    let last_entry = time(next()?);
    let start_streaming = next()? == b"true";
    let first_requested = time(next()?);
    let last_requested = time(next()?);
    let child_world_time = non_empty(words.next()).map(time);
    Ok(Command::ReplayEnd(ReplayEnd {
        update_every,
        first_entry,
        last_entry,
        start_streaming,
        first_requested,
        last_requested,
        child_world_time,
    }))
}

pub(crate) fn claimed_id(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (Some(machine_guid_raw), Some(claim)) = (words.next(), words.next()) else {
        return Err(MISSING);
    };
    let machine_guid =
        MachineGuid::parse(machine_guid_raw).ok_or("machine guid is not a valid UUID")?;
    let claim_id = match claim {
        b"NULL" => [0; 16],
        _ => {
            MachineGuid::parse(claim)
                .ok_or("claim id is not a valid UUID")?
                .0
        }
    };
    Ok(Command::ClaimedId {
        machine_guid,
        machine_guid_raw,
        claim_id,
    })
}

pub(crate) fn json(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    Ok(Command::Json(JsonKind::from_name(
        words.next().unwrap_or(b""),
    )))
}

pub(crate) fn host_define(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (Some(guid), Some(hostname)) = (non_empty(words.next()), non_empty(words.next())) else {
        return Err(MISSING);
    };
    let guid = MachineGuid::parse(guid).ok_or(BAD_GUID)?;
    Ok(Command::HostDefine { guid, hostname })
}

pub(crate) fn define_label(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let (Some(name), Some(value)) = (non_empty(words.next()), words.next()) else {
        return Err(MISSING);
    };
    let node_stale_after_seconds =
        (name == b"_node_stale_after_seconds").then(|| number::decimal_u32(value));
    Ok(Command::HostLabelDefine(DefineLabel {
        name,
        value,
        node_stale_after_seconds,
    }))
}

pub(crate) fn host(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    match non_empty(words.next()) {
        None | Some(b"localhost") => Ok(Command::Host(None)),
        Some(guid) => Ok(Command::Host(Some(
            MachineGuid::parse(guid).ok_or(BAD_GUID)?,
        ))),
    }
}

pub(crate) fn trust_durations(mut words: Words<'_>) -> Result<Command<'_>, Reason> {
    let value = non_empty(words.next()).ok_or("missing parameter")?;
    match number::decimal_i32(value) {
        0 => Ok(Command::TrustDurations(false)),
        1 => Ok(Command::TrustDurations(true)),
        _ => Err("parameter must be 0 or 1"),
    }
}

/// `restore_fields()` of `pluginsd_dyncfg.c`: words from `at` that do not start with the version are ignored.
fn restore_fields<'a>(
    words: &[&'a [u8]],
    at: usize,
    with_role: bool,
) -> Result<Option<Restore<'a>>, Reason> {
    const BAD: Reason = "invalid restore fields";
    if words.get(at) != Some(&dyncfg::RESTORE_VERSION) {
        return Ok(None);
    }
    if words.len() != at + if with_role { 3 } else { 2 } {
        return Err(BAD);
    }
    let generation = words[at + 1];
    let forbidden = |c: &u8| *c <= b' ' || *c == 127 || b"=\"'\\".contains(c);
    if generation.is_empty()
        || generation.len() >= dyncfg::GENERATION_SIZE
        || generation.iter().any(forbidden)
    {
        return Err(BAD);
    }
    Ok(Some(Restore {
        generation,
        role: with_role.then(|| words[at + 2]),
    }))
}

pub(crate) fn config(words: Words<'_>) -> Result<Command<'_>, Reason> {
    let mut all: [&[u8]; MAX_WORDS] = [b""; MAX_WORDS];
    // the keyword has been taken already
    let mut count = 1;
    for word in words {
        all[count] = word;
        count += 1;
    }
    let words = &all[..count];
    let get = |i: usize| words.get(i).copied();
    let (Some(id), Some(action)) = (get(1), get(2)) else {
        return Err("missing action");
    };

    let action = match action {
        b"create" => ConfigAction::Create(ConfigCreate {
            status: get(3).map_or_else(Default::default, Status::from_name),
            config_type: get(4).map_or_else(Default::default, ConfigType::from_name),
            path: get(5),
            source_type: get(6).map_or_else(Default::default, SourceType::from_name),
            source: get(7),
            cmds: get(8).map_or_else(Default::default, Cmds::from_list),
            view_access: get(9).map_or_else(Default::default, Access::from_hex),
            edit_access: get(10).map_or_else(Default::default, Access::from_hex),
            restore: restore_fields(words, 11, true)?,
        }),
        b"delete" => {
            let unlist = count == 6 && words[5] == b"unlist";
            let restore = match restore_fields(words, 3, false) {
                Ok(restore) => restore,
                Err(_) if unlist => restore_fields(&words[..count - 1], 3, false)?,
                Err(reason) => return Err(reason),
            };
            let generation = restore.map(|r| r.generation);
            ConfigAction::Delete {
                generation,
                unlist: unlist && generation.is_some(),
            }
        }
        b"restore-v1" => {
            if count != 5 {
                return Err("invalid restore fields");
            }
            let (revision, used) = str2uint64(words[4]);
            if revision == 0 || used != words[4].len() {
                return Err("invalid restore revision");
            }
            ConfigAction::Resume {
                generation: words[3],
                revision,
            }
        }
        b"status" => ConfigAction::Status {
            status: get(3).map_or_else(Default::default, Status::from_name),
            generation: restore_fields(words, 4, false)?.map(|r| r.generation),
        },
        unknown => ConfigAction::Unknown(unknown),
    };
    Ok(Command::Config(Config { id, action }))
}
