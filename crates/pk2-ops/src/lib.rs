//! Shared PK2 archive operations for command-line and programmatic callers.

mod inspect;
mod modify;
mod output;
mod path;
mod session;
mod text;
mod transaction;
mod transfer;

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;

use anyhow::Result;
use pk2::ChainLookupError;
use pk2::header::PackHeader;
use pk2_sync::ReadOnly;
use pk2_sync::sync::{Pk2 as Writable, readonly::Pk2 as Archive};
use serde::{Deserialize, Deserializer};

pub use self::inspect::Inspect;
pub use self::modify::Modify;
pub use self::output::{Output, Response};
pub use self::path::PathArg;
pub use self::session::{Session, StaleArchive};
pub use self::text::Text;
pub use self::transaction::{Change, Policy};
pub use self::transfer::Transfer;

/// A read-only archive and the metadata needed to inspect it.
pub struct OpenArchive {
    /// Archive contents and index.
    pub archive: Archive,
    /// Whether the archive index is stored encrypted.
    pub encrypted: bool,
    /// Total on-disk size, in bytes.
    pub size: u64,
}

impl OpenArchive {
    /// Open an archive for inspection.
    pub fn open(path: &Path, key: &str) -> Result<Self> {
        Self::from_file(File::open(path)?, key)
    }

    pub(crate) fn from_file(mut file: File, key: &str) -> Result<Self> {
        let size = file.metadata()?.len();
        file.rewind()?;
        let mut header = [0; PackHeader::PACK_HEADER_LEN];
        file.read_exact(&mut header)?;
        let encrypted = PackHeader::parse(&header).encrypted;
        let archive = Archive::open_in(ReadOnly(file), key)?;
        Ok(Self { archive, encrypted, size })
    }
}

/// Recognizable operation failures; their error sources describe the details.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationError {
    /// An edit did not identify exactly one match.
    AmbiguousEdit,
    /// The requested encoding, input bytes, or replacement are incompatible.
    Encoding,
}

impl fmt::Display for OperationError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AmbiguousEdit => out.write_str("edit match is missing or ambiguous"),
            Self::Encoding => out.write_str("text encoding error"),
        }
    }
}

impl std::error::Error for OperationError {}

/// Whether an operation failed because a requested path was not found.
pub fn is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        if cause.downcast_ref::<ChainLookupError>() == Some(&ChainLookupError::NotFound) {
            return true;
        }
        let Some(error) = cause.downcast_ref::<io::Error>() else { return false };
        error.kind() == io::ErrorKind::NotFound
            || error.get_ref().and_then(|cause| cause.downcast_ref::<ChainLookupError>())
                == Some(&ChainLookupError::NotFound)
    })
}

fn one_or_many<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Items<T> {
        One(T),
        Many(Vec<T>),
    }
    match Items::deserialize(deserializer)? {
        Items::One(item) => Ok(vec![item]),
        Items::Many(items) => Ok(items),
    }
}
