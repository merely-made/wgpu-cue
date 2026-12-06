// SPDX-License-Identifier: MPL-2.0
//! Netrender scene jobs for Cue hosts. The optional `cpu` module accepts owned
//! scene jobs and returns CPU frames. The optional `hybrid` module submits owned
//! scenes on a host device; choosing a frame transport does not select a backend.
//! The retained `SceneRasterizer` moved to Genet's `genet-cue` crate.
pub use netrender;
pub use netrender::{Scene, WgpuHandles};
#[cfg(feature = "cpu")]
pub mod cpu;
#[cfg(feature = "hybrid")]
pub mod hybrid;
#[cfg(feature = "scene-jobs")]
pub mod render_session;
#[cfg(feature = "scene-jobs")]
pub mod resource_table;
#[cfg(feature = "scene-jobs")]
pub mod scene_job;
#[cfg(feature = "scene-jobs")]
pub mod scene_profile;
#[cfg(feature = "scene-jobs")]
mod typed_scene;
