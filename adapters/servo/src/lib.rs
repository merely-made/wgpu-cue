#![forbid(unsafe_code)]

#[cfg(feature = "servo")]
mod adapter;
#[cfg(feature = "servo")]
pub use adapter::*;
