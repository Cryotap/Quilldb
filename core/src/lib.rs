//! Quill: a small embedded database with its own command language.
#![forbid(unsafe_code)]

mod disk;
#[cfg(feature = "fault-injection")]
pub use disk::faults;
mod engine;
mod lang;
mod segment;
mod store;
mod vault;

pub use engine::Stats;
pub use store::{Db, Output, Transaction};
pub use vault::{Vault, MIN_PASSPHRASE};

/// Longest accepted command, in bytes. Larger values travel as `?` parameters.
pub const MAX_COMMAND: usize = 16 * 1024;
pub const MAX_TEXT: usize = 16 * 1024 * 1024;
/// Memory for recently read data. Change it with `QUILL_CACHE_MB`.
pub const DEFAULT_CACHE_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_PARAMS: usize = 64;
pub const MAX_COLUMNS: usize = 64;
pub const MAX_TABLES: usize = 256;
pub const MAX_RESULT_ROWS: usize = 1_000_000;
pub const MAX_RESULT_BYTES: usize = 256 * 1024 * 1024;

/// Decimal numbers are never NaN or infinite: they are refused on the way in,
/// which is what makes the total order below sound.
#[derive(Clone, Debug, PartialEq, PartialOrd)]
pub enum Value {
    Nothing,
    Bool(bool),
    Int(i64),
    Text(String),
    Real(f64),
}

impl Eq for Value {}

// Sound because NaN never gets in; see `Value`.
#[allow(clippy::derive_ord_xor_partial_ord)]
impl Ord for Value {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.partial_cmp(other).unwrap_or(std::cmp::Ordering::Equal)
    }
}

macro_rules! value_from {
    ($($from:ty => $variant:ident),*) => {$(
        impl From<$from> for Value {
            fn from(v: $from) -> Self {
                Value::$variant(v.into())
            }
        }
    )*};
}

value_from!(bool => Bool, i32 => Int, i64 => Int, &str => Text, String => Text, f64 => Real);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Read,
    Write,
    Admin,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl Error {
    pub(crate) fn new(msg: impl Into<String>) -> Self {
        Error(msg.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}
