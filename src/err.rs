//! The one error type JackPatch uses for expected failures (bad recipe, missing file, ...).

use std::fmt;

#[derive(Debug)]
pub struct PatchError(pub String);

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PatchError {}

impl From<std::io::Error> for PatchError {
    fn from(e: std::io::Error) -> Self {
        PatchError(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, PatchError>;

#[macro_export]
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::err::PatchError(format!($($arg)*)))
    };
}
