// SPDX-License-Identifier: MPL-2.0
//! Both presentation directions, with renderer-free controls re-exported.
#![forbid(unsafe_code)]
use std::sync::atomic::{AtomicU64, Ordering};
pub use webcue;
use webcue::*;
pub use wgpu;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceEpoch(u64);
/// Controls whether frame pixels may cross into host memory before display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameTransfer {
    /// Use the engine's GPU path when available; CPU frames remain a valid fallback.
    #[default]
    PreferGpu,
    /// Require a host-device texture or an importable native GPU frame.
    GpuOnly,
    /// Require a CPU-owned frame. Uploading that frame to the display GPU is allowed.
    CpuOnly,
}
impl FrameTransfer {
    /// Whether this choice accepts the engine's advertised presentation path.
    pub fn accepts(self, mode: PresentationMode) -> bool {
        match self {
            Self::PreferGpu => matches!(
                mode,
                PresentationMode::NativeFrame
                    | PresentationMode::HostDevice
                    | PresentationMode::CpuRgba
            ),
            Self::GpuOnly => matches!(
                mode,
                PresentationMode::NativeFrame | PresentationMode::HostDevice
            ),
            Self::CpuOnly => mode == PresentationMode::CpuRgba,
        }
    }
    /// Whether an observed frame crossed into host memory before display.
    pub fn accepts_path(self, path: FrameTransfer) -> bool {
        matches!(self, Self::PreferGpu) || self == path
    }
    fn validate(self, mode: PresentationMode) -> Result<()> {
        if self.accepts(mode) {
            Ok(())
        } else {
            let requested = match self {
                Self::PreferGpu => "GPU-preferred",
                Self::GpuOnly => "GPU-only",
                Self::CpuOnly => "CPU-only",
            };
            Err(Error::Unsupported(format!(
                "{requested} frame transfer is incompatible with {mode:?} presentation"
            )))
        }
    }
}
/// Owns the identity of a device lifetime. Rebuilding a device means a new host.
/// Queue and device must belong together; implementations never manufacture them.
pub struct GpuHost {
    device: wgpu::Device,
    queue: wgpu::Queue,
    epoch: DeviceEpoch,
    frame_transfer: FrameTransfer,
}
impl GpuHost {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Result<Self> {
        Self::new_with_transfer(device, queue, FrameTransfer::PreferGpu)
    }
    /// Construct a host with an explicit frame-transfer policy.
    pub fn new_with_transfer(
        device: wgpu::Device,
        queue: wgpu::Queue,
        frame_transfer: FrameTransfer,
    ) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        #[allow(deprecated)] // MSRV-compatible spelling.
        let epoch = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_add(1))
            .map_err(|_| Error::Exhausted)?;
        Ok(Self {
            device,
            queue,
            epoch: DeviceEpoch(epoch),
            frame_transfer,
        })
    }
    pub fn context(&self, viewport: Viewport) -> Result<RenderContext<'_>> {
        let viewport = viewport.validate()?;
        let limit = self.device.limits().max_texture_dimension_2d;
        if viewport.width > limit || viewport.height > limit {
            return Err(Error::Invalid(
                "viewport exceeds the device texture limit".into(),
            ));
        }
        Ok(RenderContext {
            device: &self.device,
            queue: &self.queue,
            device_epoch: self.epoch,
            viewport: viewport.validate()?,
        })
    }
    pub fn epoch(&self) -> DeviceEpoch {
        self.epoch
    }
    /// The host-owned device used by engine adapters and the compositor.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    /// The queue paired with this host's device.
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    /// The policy passed to the selected engine before every presentation.
    pub fn frame_transfer(&self) -> FrameTransfer {
        self.frame_transfer
    }
    /// Change the frame-transfer policy. The presenter discards cached pixels
    /// when the policy changes, so a rejected strict mode cannot show an older
    /// frame produced under a different choice.
    pub fn set_frame_transfer(&mut self, frame_transfer: FrameTransfer) {
        self.frame_transfer = frame_transfer;
    }
}
pub struct RenderContext<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub device_epoch: DeviceEpoch,
    pub viewport: Viewport,
}
pub struct TextureFrame {
    pub texture: wgpu::Texture,
    pub stamp: FrameStamp,
    pub device_epoch: DeviceEpoch,
    pub alpha: Alpha,
    pub encoding: Encoding,
}
pub enum Rendered {
    Changed(TextureFrame),
    Unchanged,
    Pending,
}
/// Renderer adapters can retain private renderer/core state; that state is not
/// required of other implementations. Render submits work and may poll without waiting
/// for GPU completion. Ordinary event and semantic reads do not trigger rendering.
pub trait TextureSource: Surface {
    fn render(&mut self, context: &RenderContext<'_>, needs_frame: bool) -> Result<Rendered>;
    /// Whether this source was constructed to honor the requested transfer.
    /// Host-device presentation alone does not prove how its pixels arrived.
    fn supports_transfer(&self, transfer: FrameTransfer) -> bool {
        transfer.accepts(self.capabilities().presentation)
    }
    /// Transfer path used for the most recently returned `Changed` texture.
    /// Strict requests reject sources that cannot report this fact.
    fn actual_transfer(&self) -> Option<FrameTransfer> {
        None
    }
}
pub enum Imported {
    Ready(TextureFrame),
    Pending(NativeFrame),
}
/// Imports and synchronization remain with Graft/platform adapters. Pending must
/// return the entire move-owned frame; no consumed handle can be retried.
pub trait NativeImporter {
    fn try_import(&mut self, context: &RenderContext<'_>, frame: NativeFrame) -> Result<Imported>;
}
pub enum Source<'a> {
    Native(&'a mut dyn FrameSource),
    HostDevice(&'a mut dyn TextureSource),
}
/// One engine-facing object for host control and frame presentation. Concrete
/// adapters choose whether their frames are imported or rendered on the host
/// device; hosts keep the same control and presentation loop when changing the
/// engine constructor.
pub trait Engine: Surface {
    fn source(&mut self) -> Source<'_>;
    /// Select a frame source for the host's current policy. Platform adapters
    /// may override this to choose a preferred route; the default validates
    /// their advertised route and refuses unsupported strict policies.
    fn source_for_transfer(&mut self, transfer: FrameTransfer) -> Result<Source<'_>> {
        let source = self.source();
        transfer.validate(source.mode())?;
        Ok(source)
    }
}
impl Source<'_> {
    fn scope(&self) -> Scope {
        match self {
            Self::Native(s) => s.scope(),
            Self::HostDevice(s) => s.scope(),
        }
    }
    fn mode(&self) -> PresentationMode {
        match self {
            Self::Native(s) => s.capabilities().presentation,
            Self::HostDevice(s) => s.capabilities().presentation,
        }
    }
}
pub struct Presented<'a> {
    pub view: wgpu::TextureView,
    pub texture: &'a wgpu::Texture,
    pub stamp: FrameStamp,
    pub alpha: Alpha,
    pub encoding: Encoding,
}
#[derive(Default)]
pub struct Presenter {
    current: Option<TextureFrame>,
    pending: Option<NativeFrame>,
    last: Option<FrameStamp>,
    pending_epoch: Option<DeviceEpoch>,
    frame_transfer: Option<FrameTransfer>,
    current_transfer: Option<FrameTransfer>,
}
impl Presenter {
    pub fn retire(&mut self) {
        self.current = None;
        self.pending = None;
        self.last = None;
        self.pending_epoch = None;
        self.frame_transfer = None;
        self.current_transfer = None;
    }
    pub fn present<'a>(
        &'a mut self,
        host: &GpuHost,
        source: Source<'_>,
        viewport: Viewport,
        importer: &mut dyn NativeImporter,
    ) -> Result<Option<Presented<'a>>> {
        self.present_with_transfer(host, source, viewport, importer, host.frame_transfer())
    }
    /// Present a source under an explicit transfer policy.
    pub fn present_with_transfer<'a>(
        &'a mut self,
        host: &GpuHost,
        mut source: Source<'_>,
        viewport: Viewport,
        importer: &mut dyn NativeImporter,
        transfer: FrameTransfer,
    ) -> Result<Option<Presented<'a>>> {
        if self.frame_transfer.is_some_and(|last| last != transfer) {
            self.retire();
        }
        self.frame_transfer = Some(transfer);
        let compatible = match &source {
            Source::HostDevice(s) => s.supports_transfer(transfer),
            Source::Native(s) => transfer.accepts(s.capabilities().presentation),
        };
        if !compatible {
            self.retire();
            return Err(Error::Unsupported(format!(
                "requested {transfer:?} frame transfer is incompatible with {:?} presentation",
                source.mode()
            )));
        }
        let context = host.context(viewport)?;
        let scope = source.scope();
        if self
            .pending_epoch
            .is_some_and(|epoch| epoch != host.epoch())
        {
            self.pending = None;
            self.pending_epoch = None;
        }
        if self.last.is_some_and(|last| last.scope != scope) {
            self.retire();
        }
        if self.current.as_ref().is_some_and(|f| {
            f.stamp.scope != scope
                || f.device_epoch != host.epoch()
                || f.texture.width() != viewport.width
                || f.texture.height() != viewport.height
        }) {
            self.current = None;
            self.current_transfer = None;
            self.pending = None;
        }
        if self.pending.as_ref().is_some_and(|f| {
            f.stamp.scope != scope
                || f.frame.metadata().size != FrameSize::new(viewport.width, viewport.height)
        }) {
            self.pending = None;
        }
        let needs_frame = self.current.is_none();
        let mut changed_transfer = None;
        let mut changed_frame = false;
        let frame = match &mut source {
            Source::HostDevice(s) => {
                if s.capabilities().presentation != PresentationMode::HostDevice {
                    return Err(Error::Invalid("host-device capability mismatch".into()));
                }
                match s.render(&context, needs_frame)? {
                    Rendered::Changed(f) => {
                        changed_frame = true;
                        changed_transfer = s.actual_transfer();
                        Some(f)
                    }
                    Rendered::Pending => None,
                    Rendered::Unchanged if needs_frame => {
                        return Err(Error::Invalid("unchanged without a reusable frame".into()));
                    }
                    Rendered::Unchanged => None,
                }
            }
            Source::Native(s) => {
                if !matches!(
                    s.capabilities().presentation,
                    PresentationMode::NativeFrame | PresentationMode::CpuRgba
                ) {
                    return Err(Error::Unsupported(
                        "presentation is not a compositable frame".into(),
                    ));
                }
                let next = match s.try_acquire_frame()? {
                    Some(frame) => {
                        self.pending = None;
                        Some(frame)
                    }
                    None => self.pending.take().map(Frame::Native),
                };
                match next {
                    Some(Frame::Native(f)) => {
                        if source.mode() != PresentationMode::NativeFrame {
                            return Err(Error::Invalid("unadvertised native frame".into()));
                        }
                        if f.stamp.scope != scope {
                            return Err(Error::Stale);
                        }
                        if f.frame.metadata().size
                            != FrameSize::new(viewport.width, viewport.height)
                        {
                            return Err(Error::Invalid(
                                "native extent differs from viewport".into(),
                            ));
                        }
                        changed_frame = true;
                        changed_transfer = Some(FrameTransfer::GpuOnly);
                        match importer.try_import(&context, f)? {
                            Imported::Ready(f) => Some(f),
                            Imported::Pending(f) => {
                                self.pending = Some(f);
                                self.pending_epoch = Some(host.epoch());
                                None
                            }
                        }
                    }
                    Some(Frame::Cpu(f)) => {
                        if transfer == FrameTransfer::GpuOnly {
                            self.retire();
                            return Err(Error::Unsupported(
                                "GPU-only transfer received a CPU frame".into(),
                            ));
                        }
                        if source.mode() != PresentationMode::CpuRgba {
                            return Err(Error::Invalid("unadvertised CPU frame".into()));
                        }
                        if f.stamp.scope != scope {
                            return Err(Error::Stale);
                        }
                        if f.size != FrameSize::new(viewport.width, viewport.height) {
                            return Err(Error::Invalid("CPU extent differs from viewport".into()));
                        }
                        changed_frame = true;
                        changed_transfer = Some(FrameTransfer::CpuOnly);
                        Some(upload_cpu(&context, f)?)
                    }
                    Some(Frame::Overlay) => {
                        return Err(Error::Unsupported(
                            "native overlays require a native host".into(),
                        ));
                    }
                    None => None,
                }
            }
        };
        if let Some(frame) = frame {
            if changed_frame {
                match changed_transfer {
                    Some(actual) if transfer.accepts_path(actual) => {
                        self.current_transfer = Some(actual);
                    }
                    Some(actual) => {
                        self.retire();
                        return Err(Error::Unsupported(format!(
                            "requested {transfer:?} transfer but source returned {actual:?}"
                        )));
                    }
                    None if transfer == FrameTransfer::PreferGpu => {
                        self.current_transfer = None;
                    }
                    None => {
                        self.retire();
                        return Err(Error::Unsupported(format!(
                            "{transfer:?} transfer requested from a source that did not report its actual path"
                        )));
                    }
                }
            }
            if transfer != FrameTransfer::PreferGpu
                && !self
                    .current_transfer
                    .is_some_and(|actual| transfer.accepts_path(actual))
            {
                self.retire();
                return Err(Error::Unsupported(format!(
                    "cached texture does not satisfy {transfer:?} transfer"
                )));
            }
            validate_texture(&context, scope, &frame)?;
            if let Some(last) = self.last {
                if frame.stamp.content_revision <= last.content_revision
                    || frame.stamp.allocation_epoch < last.allocation_epoch
                {
                    return Err(Error::Stale);
                }
                if self.current.is_none() && frame.stamp.allocation_epoch <= last.allocation_epoch {
                    return Err(Error::Invalid(
                        "replacement after invalidation must advance allocation epoch".into(),
                    ));
                }
            }
            if let Some(old) = &self.current {
                if frame.stamp.content_revision <= old.stamp.content_revision {
                    return Err(Error::Stale);
                }
                if frame.texture != old.texture
                    && frame.stamp.allocation_epoch <= old.stamp.allocation_epoch
                {
                    return Err(Error::Invalid(
                        "replacement texture must advance allocation epoch".into(),
                    ));
                }
            }
            self.last = Some(frame.stamp);
            self.current = Some(frame);
        }
        if self.current.is_some()
            && transfer != FrameTransfer::PreferGpu
            && !self
                .current_transfer
                .is_some_and(|actual| transfer.accepts_path(actual))
        {
            self.retire();
            return Err(Error::Unsupported(format!(
                "cached texture does not satisfy {transfer:?} transfer"
            )));
        }
        Ok(self.current.as_ref().map(|f| Presented {
            view: f.texture.create_view(&Default::default()),
            texture: &f.texture,
            stamp: f.stamp,
            alpha: f.alpha,
            encoding: f.encoding,
        }))
    }

    /// Present any concrete engine through the same host-facing entry point.
    pub fn present_engine<'a>(
        &'a mut self,
        host: &GpuHost,
        engine: &mut dyn Engine,
        viewport: Viewport,
        importer: &mut dyn NativeImporter,
    ) -> Result<Option<Presented<'a>>> {
        let source = match engine.source_for_transfer(host.frame_transfer()) {
            Ok(source) => source,
            Err(error) => {
                self.retire();
                return Err(error);
            }
        };
        self.present_with_transfer(host, source, viewport, importer, host.frame_transfer())
    }
}
fn validate_texture(cx: &RenderContext<'_>, scope: Scope, f: &TextureFrame) -> Result<()> {
    if f.stamp.scope != scope || f.device_epoch != cx.device_epoch {
        return Err(Error::Stale);
    }
    if f.texture.dimension() != wgpu::TextureDimension::D2
        || f.texture.depth_or_array_layers() != 1
        || f.texture.sample_count() != 1
        || f.texture.width() != cx.viewport.width
        || f.texture.height() != cx.viewport.height
        || !f
            .texture
            .usage()
            .contains(wgpu::TextureUsages::TEXTURE_BINDING)
    {
        return Err(Error::Invalid(
            "texture must be a sampleable single-layer target matching the viewport".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod frame_transfer_tests {
    use super::*;

    #[test]
    fn strict_transfer_choices_distinguish_gpu_cpu_and_overlay_paths() {
        assert!(FrameTransfer::PreferGpu.accepts(PresentationMode::HostDevice));
        assert!(FrameTransfer::PreferGpu.accepts(PresentationMode::NativeFrame));
        assert!(FrameTransfer::PreferGpu.accepts(PresentationMode::CpuRgba));
        assert!(!FrameTransfer::PreferGpu.accepts(PresentationMode::NativeOverlay));

        assert!(FrameTransfer::GpuOnly.accepts(PresentationMode::HostDevice));
        assert!(FrameTransfer::GpuOnly.accepts(PresentationMode::NativeFrame));
        assert!(!FrameTransfer::GpuOnly.accepts(PresentationMode::CpuRgba));
        assert!(!FrameTransfer::GpuOnly.accepts(PresentationMode::NativeOverlay));

        assert!(FrameTransfer::CpuOnly.accepts(PresentationMode::CpuRgba));
        assert!(!FrameTransfer::CpuOnly.accepts(PresentationMode::HostDevice));
        assert!(!FrameTransfer::CpuOnly.accepts(PresentationMode::NativeFrame));
        assert!(!FrameTransfer::CpuOnly.accepts(PresentationMode::NativeOverlay));
    }

    #[test]
    fn strict_transfer_choices_validate_the_observed_crossing_path() {
        assert!(FrameTransfer::GpuOnly.accepts_path(FrameTransfer::GpuOnly));
        assert!(!FrameTransfer::GpuOnly.accepts_path(FrameTransfer::CpuOnly));
        assert!(FrameTransfer::CpuOnly.accepts_path(FrameTransfer::CpuOnly));
        assert!(!FrameTransfer::CpuOnly.accepts_path(FrameTransfer::GpuOnly));
        assert!(FrameTransfer::PreferGpu.accepts_path(FrameTransfer::CpuOnly));
        assert!(FrameTransfer::PreferGpu.accepts_path(FrameTransfer::GpuOnly));
    }
}
fn upload_cpu(cx: &RenderContext<'_>, f: CpuFrame) -> Result<TextureFrame> {
    f.validate()?;
    let texture = cx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("webcue CPU frame"),
        size: wgpu::Extent3d {
            width: f.size.width,
            height: f.size.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    cx.queue.write_texture(
        texture.as_image_copy(),
        &f.rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(f.stride),
            rows_per_image: Some(f.size.height),
        },
        texture.size(),
    );
    Ok(TextureFrame {
        texture,
        stamp: f.stamp,
        device_epoch: cx.device_epoch,
        alpha: f.alpha,
        encoding: f.encoding,
    })
}

#[cfg(target_os = "macos")]
mod metal;
#[cfg(target_os = "macos")]
pub use metal::{GraftIoSurfaceImporter, GraftMetalImporter};

#[cfg(target_os = "linux")]
mod vulkan;
#[cfg(target_os = "linux")]
pub use vulkan::{GraftVulkanImporter, GraftVulkanSurfaceImporter};

#[cfg(target_os = "windows")]
mod dx12;
#[cfg(target_os = "windows")]
pub use dx12::GraftDx12SurfaceImporter;
