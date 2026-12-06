// SPDX-License-Identifier: MPL-2.0
use super::WkSurface;
use scrying::WebSurfaceFrame;
use webcue::*;
use wgpu_cue::FrameTransfer;

impl FrameSource for WkSurface {
    fn try_acquire_frame(&mut self) -> Result<Option<Frame>> {
        self.protocol.ensure_live()?;
        if self.transfer == FrameTransfer::GpuOnly {
            return Err(Error::Unsupported(
                "select CpuOnly before requesting Scry CPU frames".into(),
            ));
        }
        let Some(frame) = self.poll_cpu_snapshot()? else {
            return Ok(None);
        };
        self.revision = self.revision.checked_add(1).ok_or(Error::Exhausted)?;
        let stamp = FrameStamp {
            scope: self.scope(),
            allocation_epoch: self.revision,
            content_revision: self.revision,
        };
        let WebSurfaceFrame::CpuRgba { size, pixels, .. } = frame else {
            return Err(Error::Unsupported(
                "Scry snapshot mode returned a non-CPU frame".into(),
            ));
        };
        let frame = Frame::Cpu(CpuFrame {
            stamp,
            size: FrameSize::new(size.width, size.height),
            stride: size.width.checked_mul(4).ok_or(Error::Exhausted)?,
            rgba: pixels.into_raw(),
            alpha: Alpha::Straight,
            encoding: Encoding::Srgb,
        });
        self.last_transfer = Some(FrameTransfer::CpuOnly);
        if self.report.evidence != Evidence::Observed {
            self.report.evidence = Evidence::Observed;
            self.report_dirty = true;
        }
        Ok(Some(frame))
    }
}
