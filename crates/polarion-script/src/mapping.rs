//! JSON values to Python values and back. PLACEHOLDER: implemented in the next commit.

use monty_types::MontyObject;
use serde_json::Value;

/// The deepest nesting either direction converts.
pub(crate) const MAX_DEPTH: usize = 128;

/// Why a value does not convert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MapError {
    /// Nested deeper than [`MAX_DEPTH`].
    TooDeep,
    /// A container that contains itself.
    Cycle,
    /// A Python value JSON has no form for, with its type name.
    NotJson(String),
    /// A dict key that is not a string, with its type name.
    NonStringKey(String),
    /// NaN or an infinity.
    NotFinite,
    /// An integer outside what JSON numbers here hold (i64 and u64).
    IntOutOfRange,
}

impl std::fmt::Display for MapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// A JSON value as a Python value.
pub(crate) fn to_monty(_value: &Value) -> Result<MontyObject, MapError> {
    unimplemented!()
}

/// A Python value as JSON.
pub(crate) fn from_monty(_object: &MontyObject) -> Result<Value, MapError> {
    unimplemented!()
}
