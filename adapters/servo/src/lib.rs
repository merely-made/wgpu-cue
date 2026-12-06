// SPDX-License-Identifier: MPL-2.0
//! Servo's real WebView and Graft rendering path under Cue's shared surface API.
#![forbid(unsafe_code)]

#[cfg(feature = "servo")]
mod adapter;
#[cfg(feature = "servo")]
pub use adapter::*;
