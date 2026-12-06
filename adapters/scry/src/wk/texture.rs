// SPDX-License-Identifier: MPL-2.0
use super::{WkFrames, WkSurface, backend};
use scrying::WebSurfaceFrame;
use webcue::*;
use wgpu_cue::{FrameTransfer, RenderContext, Rendered, TextureFrame, TextureSource};

impl TextureSource for WkSurface {
    fn render(&mut self, context: &RenderContext<'_>, needs_frame: bool) -> Result<Rendered> {
        self.protocol.ensure_live()?;
        if self.transfer == FrameTransfer::CpuOnly {
            return Err(Error::Invalid(
                "CpuOnly Scry frames use the CPU frame source".into(),
            ));
        }
        match self.producer.capture_status() {
            scrying::CaptureStatus::Live => {}
            scrying::CaptureStatus::Starting => {
                return Ok(if needs_frame {
                    Rendered::Pending
                } else {
                    Rendered::Unchanged
                });
            }
            scrying::CaptureStatus::Idle if self.transfer == FrameTransfer::PreferGpu => {
                return self.render_cpu_fallback(context, needs_frame);
            }
            scrying::CaptureStatus::Failed(_) if self.transfer == FrameTransfer::PreferGpu => {
                return self.render_cpu_fallback(context, needs_frame);
            }
            scrying::CaptureStatus::Idle => {
                return Err(Error::Invalid(
                    "start Scry capture before GpuOnly presentation".into(),
                ));
            }
            scrying::CaptureStatus::Failed(message) => {
                return Err(Error::Backend(message));
            }
            _ => {
                return Err(Error::Unsupported(
                    "Scry reported an unknown capture state".into(),
                ));
            }
        }
        let Some(frame) = self.producer.try_acquire_frame().map_err(backend)? else {
            return Ok(if needs_frame {
                Rendered::Pending
            } else {
                Rendered::Unchanged
            });
        };
        let imported = match frame {
            WebSurfaceFrame::Native(frame) => {
                let importer = self.native_importer.as_ref().ok_or_else(|| {
                    Error::Invalid("start Scry capture before presenting frames".into())
                })?;
                use scrying::native_frame::TextureImporter as _;
                match importer.import_frame(
                    frame,
                    &scrying::native_frame::ImportOptions {
                        allow_copy_fallback: false,
                    },
                ) {
                    Ok(imported) => imported,
                    Err(_error) if self.transfer == FrameTransfer::PreferGpu => {
                        return self.render_cpu_fallback(context, needs_frame);
                    }
                    Err(error) => return Err(backend(error)),
                }
            }
            cpu @ WebSurfaceFrame::CpuRgba { .. } if self.transfer == FrameTransfer::PreferGpu => {
                return self.upload_cpu_snapshot(context, cpu);
            }
            _ => {
                return Err(Error::Unsupported(
                    "Scry did not provide the transfer requested by Cue".into(),
                ));
            }
        };
        if imported.size.width != context.viewport.width
            || imported.size.height != context.viewport.height
        {
            return Err(Error::Invalid(
                "Scry frame extent differs from Cue viewport".into(),
            ));
        }
        self.revision = self.revision.checked_add(1).ok_or(Error::Exhausted)?;
        self.last_transfer = Some(FrameTransfer::GpuOnly);
        if self.report.evidence != Evidence::Observed {
            self.report.evidence = Evidence::Observed;
            self.report_dirty = true;
        }
        let (alpha, encoding) = match self.mode {
            WkFrames::Native { alpha, encoding } => (alpha, encoding),
            WkFrames::Snapshot => unreachable!(),
        };
        Ok(Rendered::Changed(TextureFrame {
            texture: imported.texture,
            stamp: FrameStamp {
                scope: self.scope(),
                // The public importer returns a fresh wgpu Texture wrapper
                // for each captured IOSurface sample. Cue's retained
                // presenter therefore requires a strictly advancing
                // allocation epoch for each import, even while the producer
                // allocation generation remains unchanged.
                allocation_epoch: self.revision,
                content_revision: self.revision,
            },
            device_epoch: context.device_epoch,
            alpha,
            encoding,
        }))
    }

    fn supports_transfer(&self, transfer: FrameTransfer) -> bool {
        self.transfer == transfer
    }

    fn actual_transfer(&self) -> Option<FrameTransfer> {
        self.last_transfer
    }
}
