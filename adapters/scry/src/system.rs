// SPDX-License-Identifier: MPL-2.0
use std::time::Duration;
use webcue::*;
use wgpu_cue::{
    Engine, FrameTransfer, GpuHost, RenderContext, Rendered, Source, TextureFrame, TextureSource,
};

/// Adapter for Scry native-frame and CPU-snapshot producers.
pub struct ScryNativeSurface<P: scrying::WebSurfaceProducer> {
    producer: P,
    protocol: Protocol,
    report: CapabilityReport,
    viewport: Viewport,
    importer: Option<scrying::native_frame::WgpuTextureImporter>,
    selected_transfer: FrameTransfer,
    last_transfer: Option<FrameTransfer>,
    revision: u64,
    completion: Option<(RequestKey, Result<Reply>)>,
}

fn cpu_pixels(
    frame: scrying::WebSurfaceFrame,
) -> Result<(dpi::PhysicalSize<u32>, image::RgbaImage)> {
    match frame {
        scrying::WebSurfaceFrame::CpuRgba { size, pixels, .. } => Ok((size, pixels)),
        scrying::WebSurfaceFrame::PngSnapshot { size, bytes, .. } => {
            let pixels = image::load_from_memory(&bytes)
                .map_err(|error| Error::Backend(error.to_string()))?
                .into_rgba8();
            if pixels.dimensions() != (size.width, size.height) {
                return Err(Error::Invalid(
                    "Scry PNG dimensions differ from frame metadata".into(),
                ));
            }
            Ok((size, pixels))
        }
        _ => Err(Error::Unsupported("Scry did not provide CPU pixels".into())),
    }
}

fn available(status: &scrying::CapabilityStatus) -> bool {
    !matches!(status, scrying::CapabilityStatus::Unsupported(_))
}

impl<P: scrying::WebSurfaceProducer> ScryNativeSurface<P> {
    pub fn new(producer: P, scope: Scope, viewport: Viewport) -> Result<Self> {
        let viewport = viewport.validate()?;
        let caps = producer.capabilities();
        if !available(&caps.imported_texture) && !available(&caps.cpu_snapshot) {
            return Err(Error::Unsupported(format!(
                "{} provides neither native frames nor CPU snapshots",
                caps.backend as u8
            )));
        }
        let presentation = if available(&caps.imported_texture) {
            PresentationMode::HostDevice
        } else {
            PresentationMode::CpuRgba
        };
        let report = CapabilityReport::new(
            BackendIdentity {
                engine: format!("scry.{:?}", caps.backend).to_lowercase(),
                version: Some("scrying 0.7.3".into()),
                platform: std::env::consts::OS.into(),
                build_features: vec!["wgpu-30".into(), "native-frame-import".into()],
            },
            presentation,
            Evidence::Constructed,
            SemanticProtocol::Unavailable,
            Feature::ALL.map(|feature| {
                let support = match feature {
                    Feature::Navigation | Feature::InlineHtml => Support::Supported,
                    _ => Support::Unsupported("not exposed by this Cue adapter".into()),
                };
                (feature, support)
            }),
        )?;
        Ok(Self {
            producer,
            protocol: Protocol::new(scope, 256)?,
            report,
            viewport,
            importer: None,
            selected_transfer: FrameTransfer::PreferGpu,
            last_transfer: None,
            revision: 0,
            completion: None,
        })
    }

    pub fn start_import(&mut self, host: &GpuHost) -> Result<()> {
        self.protocol.ensure_live()?;
        let context = scrying::HostWgpuContext::new(host.device().clone(), host.queue().clone());
        self.importer = Some(scrying::native_frame::WgpuTextureImporter::new(context));
        Ok(())
    }

    /// Install an importer configured for the producer's native synchronization.
    /// Windows WebView2 must use the same `Dx12FenceSynchronizer` instance in
    /// its producer config and this importer; the default importer is not a
    /// substitute for that shared fence.
    pub fn set_native_importer(
        &mut self,
        importer: scrying::native_frame::WgpuTextureImporter,
    ) -> Result<()> {
        self.protocol.ensure_live()?;
        self.importer = Some(importer);
        Ok(())
    }

    pub fn producer(&self) -> &P {
        &self.producer
    }
}

impl<P: scrying::WebSurfaceProducer> Surface for ScryNativeSurface<P> {
    fn scope(&self) -> Scope {
        self.protocol.scope()
    }
    fn capabilities(&self) -> &CapabilityReport {
        &self.report
    }
    fn set_viewport(&mut self, viewport: Viewport) -> Result<()> {
        self.protocol.ensure_live()?;
        let viewport = viewport.validate()?;
        self.producer
            .resize(dpi::PhysicalSize::new(viewport.width, viewport.height))
            .map_err(|e| Error::Backend(e.to_string()))?;
        self.viewport = viewport;
        Ok(())
    }
    fn set_visible(&mut self, visible: bool) -> Result<()> {
        self.protocol.ensure_live()?;
        self.producer
            .set_visible(visible)
            .map_err(|e| Error::Backend(e.to_string()))
    }
    fn input(&mut self, _: Input) -> Result<()> {
        self.protocol.ensure_live()?;
        Err(Error::Unsupported(
            "input forwarding is not exposed by this adapter".into(),
        ))
    }
    fn request(&mut self, id: RequestId, command: Command) -> Result<RequestKey> {
        self.protocol.ensure_live()?;
        self.report.require(command.feature())?;
        if self.completion.is_some() {
            return Err(Error::Backpressure);
        }
        let key = self.protocol.accept(id)?;
        let result = match command {
            Command::Navigate { address } => self.producer.load_url(&address),
            Command::LoadHtml { html, .. } => self.producer.load_html(&html),
            _ => unreachable!("capability validation rejects unsupported commands"),
        }
        .map(|_| Reply::Dispatched)
        .map_err(|e| Error::Backend(e.to_string()));
        self.completion = Some((key, result));
        Ok(key)
    }
    fn semantic_action(&mut self, _: SemanticAction) -> Result<()> {
        self.protocol.ensure_live()?;
        Err(Error::Unsupported(
            "semantic transport is unavailable".into(),
        ))
    }
    fn advance(&mut self, _: Duration) -> Result<()> {
        self.protocol.ensure_live()?;
        if let Some((key, result)) = self.completion.take() {
            self.protocol.settle(key, result)?;
        }
        while let Some(event) = self.producer.poll_web_surface_event() {
            match event {
                scrying::WebSurfaceEvent::Navigation(scrying::NavigationEvent::Starting {
                    url,
                }) => {
                    self.protocol
                        .emit(Event::NavigationStarted { address: url })?;
                }
                scrying::WebSurfaceEvent::Navigation(scrying::NavigationEvent::Completed {
                    url,
                    success,
                }) => {
                    self.protocol.emit(Event::NavigationFinished {
                        address: url,
                        success,
                    })?;
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn poll_event(&mut self) -> Option<Envelope> {
        self.protocol.poll()
    }
    fn retire(&mut self) -> Result<()> {
        self.completion = None;
        self.protocol.retire()
    }
}

impl<P: scrying::WebSurfaceProducer> TextureSource for ScryNativeSurface<P> {
    fn render(&mut self, context: &RenderContext<'_>, needs_frame: bool) -> Result<Rendered> {
        self.protocol.ensure_live()?;
        let importer = self.importer.as_ref().ok_or_else(|| {
            Error::Invalid("call start_import with the host device before presenting".into())
        })?;
        let transfer = match self.selected_transfer {
            FrameTransfer::PreferGpu => scrying::FrameTransfer::PreferGpu,
            FrameTransfer::GpuOnly => scrying::FrameTransfer::GpuOnly,
            FrameTransfer::CpuOnly => {
                return Err(Error::Invalid(
                    "CpuOnly Scry frames use the CPU frame source".into(),
                ));
            }
        };
        let Some((imported, transfer_path)) = importer
            .try_import_from_producer_with_path(&mut self.producer, transfer)
            .map_err(|error| Error::Backend(error.to_string()))?
        else {
            return Ok(if needs_frame {
                Rendered::Pending
            } else {
                Rendered::Unchanged
            });
        };
        if imported.size.width != self.viewport.width
            || imported.size.height != self.viewport.height
        {
            return Err(Error::Invalid(
                "Scry frame extent differs from Cue viewport".into(),
            ));
        }
        self.last_transfer = Some(match transfer_path {
            scrying::TransferPath::Gpu => FrameTransfer::GpuOnly,
            scrying::TransferPath::Cpu => FrameTransfer::CpuOnly,
        });
        self.revision = self.revision.checked_add(1).ok_or(Error::Exhausted)?;
        Ok(Rendered::Changed(TextureFrame {
            texture: imported.texture,
            stamp: FrameStamp {
                scope: self.scope(),
                allocation_epoch: self.revision,
                content_revision: self.revision,
            },
            device_epoch: context.device_epoch,
            alpha: Alpha::Straight,
            encoding: Encoding::Srgb,
        }))
    }

    fn supports_transfer(&self, transfer: FrameTransfer) -> bool {
        self.selected_transfer == transfer
            && available(&self.producer.capabilities().imported_texture)
            && self.importer.is_some()
    }

    fn actual_transfer(&self) -> Option<FrameTransfer> {
        self.last_transfer
    }
}

impl<P: scrying::WebSurfaceProducer> FrameSource for ScryNativeSurface<P> {
    fn try_acquire_frame(&mut self) -> Result<Option<Frame>> {
        self.protocol.ensure_live()?;
        if self.selected_transfer == FrameTransfer::GpuOnly {
            return Err(Error::Unsupported(
                "Scry has no native transfer for this CPU frame source".into(),
            ));
        }
        let Some(frame) = self
            .producer
            .try_acquire_frame_with_transfer(scrying::FrameTransfer::CpuOnly)
            .map_err(|error| Error::Backend(error.to_string()))?
        else {
            return Ok(None);
        };
        let (size, pixels) = cpu_pixels(frame)?;
        if size.width != self.viewport.width || size.height != self.viewport.height {
            return Err(Error::Invalid(
                "Scry frame extent differs from Cue viewport".into(),
            ));
        }
        self.revision = self.revision.checked_add(1).ok_or(Error::Exhausted)?;
        let stamp = FrameStamp {
            scope: self.scope(),
            allocation_epoch: self.revision,
            content_revision: self.revision,
        };
        self.last_transfer = Some(FrameTransfer::CpuOnly);
        Ok(Some(Frame::Cpu(CpuFrame {
            stamp,
            size: FrameSize::new(size.width, size.height),
            stride: size.width.checked_mul(4).ok_or(Error::Exhausted)?,
            rgba: pixels.into_raw(),
            alpha: Alpha::Straight,
            encoding: Encoding::Srgb,
        })))
    }
}

impl<P: scrying::WebSurfaceProducer> Engine for ScryNativeSurface<P> {
    fn source(&mut self) -> Source<'_> {
        if self.selected_transfer == FrameTransfer::CpuOnly
            || !available(&self.producer.capabilities().imported_texture)
        {
            Source::Native(self)
        } else {
            Source::HostDevice(self)
        }
    }
    fn source_for_transfer(&mut self, transfer: FrameTransfer) -> Result<Source<'_>> {
        let caps = self.producer.capabilities();
        match transfer {
            FrameTransfer::GpuOnly if available(&caps.imported_texture) => {
                self.report.presentation = PresentationMode::HostDevice;
                self.selected_transfer = transfer;
                Ok(Source::HostDevice(self))
            }
            FrameTransfer::CpuOnly if available(&caps.cpu_snapshot) => {
                self.report.presentation = PresentationMode::CpuRgba;
                self.selected_transfer = transfer;
                Ok(Source::Native(self))
            }
            FrameTransfer::PreferGpu if available(&caps.imported_texture) => {
                self.report.presentation = PresentationMode::HostDevice;
                self.selected_transfer = transfer;
                Ok(Source::HostDevice(self))
            }
            FrameTransfer::PreferGpu if available(&caps.cpu_snapshot) => {
                self.report.presentation = PresentationMode::CpuRgba;
                self.selected_transfer = transfer;
                Ok(Source::Native(self))
            }
            _ => Err(Error::Unsupported(format!(
                "Scry {:?} does not support {transfer:?}",
                caps.backend
            ))),
        }
    }
}
