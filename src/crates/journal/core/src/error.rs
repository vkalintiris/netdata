use std::io;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum JournalError {
    #[error("writer poisoned after uncertain mutation")]
    WriterPoisoned,

    #[error("invalid magic number")]
    InvalidMagicNumber,

    #[error("invalid journal file state")]
    InvalidJournalFileState,

    #[error("unsupported journal file")]
    UnsupportedJournalFile,

    /// An entry realtime of zero or at least 2^55, or a monotonic time of at
    /// least 2^55 (systemd's `VALID_REALTIME`/`VALID_MONOTONIC`). Returned
    /// before any file mutation; the writer stays usable.
    #[error("entry timestamp out of range")]
    TimestampOutOfRange,

    /// The entry could grow the file to 4 GiB, the limit of compact offsets and
    /// of the 32-bit tail entry array hint. Returned before any file mutation;
    /// the writer stays usable. Continue in a new file; `Log` does that itself.
    #[error("journal file full")]
    JournalFileFull,

    #[error("invalid object type")]
    InvalidObjectType,

    #[error("invalid object size: {0}")]
    InvalidObjectSize(u64),

    #[error("object exceeds file bounds")]
    ObjectExceedsFileBounds,

    #[error("invalid object location")]
    InvalidObjectLocation,

    #[error("invalid zerocopy size")]
    InvalidZeroCopySize,

    #[error("previous object is still in use")]
    ValueGuardInUse,

    #[error("i/o error during object operation: {0}")]
    Io(#[from] io::Error),

    #[error("missing hash table")]
    MissingHashTable,

    #[error("missing object from hash table")]
    MissingObjectFromHashTable,

    #[error("invalid offset array offset")]
    InvalidOffsetArrayOffset,

    #[error("invalid offset array index")]
    InvalidOffsetArrayIndex,

    #[error("empty offset array list")]
    EmptyOffsetArrayList,

    #[error("empty offset array node")]
    EmptyOffsetArrayNode,

    #[error("empty inline cursor")]
    EmptyInlineCursor,

    #[error("unset cursor")]
    UnsetCursor,

    #[error("malformed filter")]
    MalformedFilter,

    #[error("Invalid field")]
    InvalidField,

    #[error("Decompressor error")]
    DecompressorError,

    #[error("out of bounds index")]
    OutOfBoundsIndex,

    #[error("invalid offset")]
    InvalidOffset,

    #[error("cyclic journal object chain")]
    CyclicObjectChain,

    #[error("zerocopy failure")]
    ZerocopyFailure,

    #[error("misaligned object offset: {0:#x}")]
    MisalignedOffset(u64),

    #[error("sigbus handler error")]
    SigbusHandlerError,

    #[error("unknown compression method")]
    UnknownCompressionMethod,

    #[error("uuid encoding/decoding")]
    UuidSerde,

    #[error("invalid filename")]
    InvalidFilename,

    #[error("directory not found")]
    DirectoryNotFound,

    #[error("not a directory")]
    NotADirectory,

    #[error("invalid query configuration")]
    InvalidQueryConfiguration,

    #[error("FSS verification error")]
    FssVerificationError,
}

static_assertions::const_assert!(std::mem::size_of::<JournalError>() <= 16);

impl<T: zerocopy::KnownLayout> From<zerocopy::SizeError<&[u8], T>> for JournalError {
    fn from(_: zerocopy::SizeError<&[u8], T>) -> Self {
        JournalError::InvalidZeroCopySize
    }
}

pub type Result<T> = std::result::Result<T, JournalError>;

impl JournalError {
    /// A bad DATA object behind one entry item: readers drop that field and
    /// keep the entry, as sd_journal_enumerate_data does for -EBADMSG. Corrupt
    /// xz is included although systemd reports it as -ENOMEM.
    pub fn is_recoverable_entry_data(&self) -> bool {
        matches!(self, JournalError::DecompressorError)
            || (self.is_damaged_object() && !matches!(self, JournalError::Io(_)))
    }

    /// Damage of an entry array or of the links between entry arrays.
    #[doc(hidden)]
    pub fn is_damaged_array(&self) -> bool {
        matches!(
            self,
            JournalError::InvalidOffsetArrayOffset | JournalError::EmptyOffsetArrayNode
        ) || self.is_damaged_object()
    }

    /// The object that was asked for is damaged or missing, but the rest of the
    /// file may be fine.
    pub fn is_damaged_object(&self) -> bool {
        match self {
            JournalError::InvalidOffset
            | JournalError::InvalidObjectSize(_)
            | JournalError::InvalidObjectType
            | JournalError::InvalidObjectLocation
            | JournalError::InvalidZeroCopySize
            | JournalError::ZerocopyFailure
            | JournalError::ObjectExceedsFileBounds
            | JournalError::MisalignedOffset(_) => true,
            JournalError::Io(err) => err.kind() == io::ErrorKind::UnexpectedEof,
            _ => false,
        }
    }
}
