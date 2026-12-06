// SPDX-License-Identifier: MPL-2.0
use super::{WkFrames, WkSurface};
use webcue::{Error, Result};
use wgpu_cue::FrameTransfer;

impl wgpu_cue::Engine for WkSurface {
    fn source(&mut self) -> wgpu_cue::Source<'_> {
        if self.transfer == FrameTransfer::CpuOnly || matches!(self.mode, WkFrames::Snapshot) {
            wgpu_cue::Source::Native(self)
        } else {
            wgpu_cue::Source::HostDevice(self)
        }
    }

    fn source_for_transfer(&mut self, transfer: FrameTransfer) -> Result<wgpu_cue::Source<'_>> {
        if self.transfer != transfer {
            return Err(Error::Unsupported(format!(
                "Scry was constructed with {:?} transfer, not {transfer:?}",
                self.transfer
            )));
        }
        Ok(self.source())
    }
}
