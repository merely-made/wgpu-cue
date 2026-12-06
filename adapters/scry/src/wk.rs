// SPDX-License-Identifier: MPL-2.0
use scrying::{
    NavigationEvent, WebSurfaceEvent, WebSurfaceFrame, WebSurfaceProducer, WkWebViewProducer,
};
use std::collections::VecDeque;
use webcue::*;
use wgpu_cue::{FrameTransfer, GpuHost, RenderContext, Rendered, TextureFrame};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WkFrames {
    Snapshot,
    /// Caller-declared conventions of the configured capture pipeline.
    Native {
        alpha: Alpha,
        encoding: Encoding,
    },
}
/// Takes exclusive ownership of a concrete WKWebView producer. Its parent NSView
/// must outlive this wrapper, as required by Scry's constructor. Construction,
/// calls and destruction stay on the platform main thread.
pub struct WkSurface {
    producer: WkWebViewProducer,
    protocol: Protocol,
    report: CapabilityReport,
    viewport: Viewport,
    mode: WkFrames,
    transfer: FrameTransfer,
    native_importer: Option<scrying::native_frame::WgpuTextureImporter>,
    cpu_upload: Option<wgpu_cue::wgpu::Texture>,
    cpu_upload_size: Option<FrameSize>,
    cpu_upload_epoch: u64,
    last_transfer: Option<FrameTransfer>,
    snapshot_pending: bool,
    revision: u64,
    commands: VecDeque<(RequestKey, Command)>,
    outgoing: Option<Event>,
    completion: Option<(RequestKey, Result<Reply>)>,
    report_dirty: bool,
}
fn backend(e: impl std::fmt::Display) -> Error {
    Error::Backend(e.to_string())
}
impl WkSurface {
    /// Native mode requires capture already started with `start_capture_async`.
    /// An unready capture yields no frame; it never falls back silently.
    pub fn new(
        producer: WkWebViewProducer,
        scope: Scope,
        viewport: Viewport,
        mode: WkFrames,
    ) -> Result<Self> {
        let transfer = match mode {
            WkFrames::Snapshot => FrameTransfer::CpuOnly,
            WkFrames::Native { .. } => FrameTransfer::PreferGpu,
        };
        Self::new_with_transfer(producer, scope, viewport, mode, transfer)
    }

    pub fn new_with_transfer(
        producer: WkWebViewProducer,
        scope: Scope,
        viewport: Viewport,
        mode: WkFrames,
        transfer: FrameTransfer,
    ) -> Result<Self> {
        let viewport = viewport.validate()?;
        if transfer == FrameTransfer::GpuOnly && matches!(mode, WkFrames::Snapshot) {
            return Err(Error::Unsupported(
                "GpuOnly requires Scry's native WK capture mode".into(),
            ));
        }
        let report=CapabilityReport::new(BackendIdentity {engine:"scry.wkwebview".into(),version:Some("system WebKit / scrying 0.7.3".into()),platform:"macos".into(),build_features:vec!["wgpu-30".into()]},
            if transfer == FrameTransfer::CpuOnly || matches!(mode, WkFrames::Snapshot) { PresentationMode::CpuRgba } else { PresentationMode::HostDevice },Evidence::Constructed,SemanticProtocol::Unavailable,
            Feature::ALL.map(|f|(f,match f {
                Feature::InlineHtml|Feature::ScriptResult=>Support::Supported,
                Feature::NativeKeyboard=>Support::Partial("AppKit keyCode and associated characters; scan_code is not used".into()),
                Feature::Mouse=>Support::Partial("move and primary/secondary/auxiliary buttons; control/shift modifiers only".into()),
                Feature::Navigation|Feature::Reload|Feature::Stop|Feature::History=>Support::Partial("request completion acknowledges dispatch; navigation outcomes remain ordered observations without supplier navigation IDs".into()),
                Feature::Focus=>Support::Partial("focus acquisition only; host owns release and key-loop traversal".into()),
                Feature::Keyboard=>Support::Unsupported("send native key codes with associated characters".into()),
                Feature::Ime=>Support::Unsupported("caret/focus observation is preserved, but explicit composition forwarding is not exposed by Scry".into()),
                Feature::Semantics|Feature::SemanticActions=>Support::Unsupported("system WebKit semantic transport is not exposed by Scry".into()),
                Feature::Capture=>Support::Unsupported("snapshot frames are exposed through FrameSource, not a correlated capture command".into()),
                Feature::Text=>Support::Unsupported("independent text/IME insertion is not exposed; native key characters are separate".into()),
                Feature::Scroll|Feature::CookieRead|Feature::Find|Feature::Zoom|Feature::Touch|Feature::Pen|Feature::Drag|Feature::ResourceInterception|Feature::Downloads|Feature::Permissions|Feature::Authentication|Feature::Popups|Feature::Devtools=>Support::Unsupported("not implemented in this concrete adapter".into()),
            })))?;
        Ok(Self {
            producer,
            protocol: Protocol::new(scope, 256)?,
            report,
            viewport,
            mode,
            transfer,
            native_importer: None,
            cpu_upload: None,
            cpu_upload_size: None,
            cpu_upload_epoch: 0,
            last_transfer: None,
            snapshot_pending: false,
            revision: 0,
            commands: VecDeque::new(),
            outgoing: None,
            completion: None,
            report_dirty: false,
        })
    }
    /// Start Scry's asynchronous ScreenCaptureKit producer on the same wgpu
    /// device Cue uses to present its imported texture.
    pub fn start_capture_async(&mut self, host: &GpuHost) -> Result<()> {
        self.protocol.ensure_live()?;
        if !matches!(self.mode, WkFrames::Native { .. }) || self.transfer == FrameTransfer::CpuOnly
        {
            return Err(Error::Unsupported(
                "native capture is unavailable in Scry snapshot mode".into(),
            ));
        }
        let context = scrying::HostWgpuContext::new(host.device().clone(), host.queue().clone());
        self.native_importer = Some(scrying::native_frame::WgpuTextureImporter::new(
            context.clone(),
        ));
        self.producer.start_capture_async(context).map_err(backend)
    }

    fn poll_cpu_snapshot(&mut self) -> Result<Option<WebSurfaceFrame>> {
        match self.producer.poll_snapshot() {
            Some(result) => {
                self.snapshot_pending = false;
                Ok(Some(result.map_err(backend)?))
            }
            None => {
                if !self.snapshot_pending {
                    self.producer.request_snapshot().map_err(backend)?;
                    self.snapshot_pending = true;
                }
                Ok(None)
            }
        }
    }

    fn render_cpu_fallback(
        &mut self,
        context: &RenderContext<'_>,
        needs_frame: bool,
    ) -> Result<Rendered> {
        match self.poll_cpu_snapshot()? {
            Some(frame) => self.upload_cpu_snapshot(context, frame),
            None if needs_frame => Ok(Rendered::Pending),
            None => Ok(Rendered::Unchanged),
        }
    }

    fn upload_cpu_snapshot(
        &mut self,
        context: &RenderContext<'_>,
        frame: WebSurfaceFrame,
    ) -> Result<Rendered> {
        let WebSurfaceFrame::CpuRgba { size, pixels, .. } = frame else {
            return Err(Error::Unsupported(
                "Scry CPU transfer returned a non-CPU frame".into(),
            ));
        };
        if size.width != context.viewport.width || size.height != context.viewport.height {
            return Err(Error::Invalid(
                "Scry CPU frame extent differs from Cue viewport".into(),
            ));
        }
        let frame_size = FrameSize::new(size.width, size.height);
        if self.cpu_upload_size != Some(frame_size) {
            self.revision = self.revision.checked_add(1).ok_or(Error::Exhausted)?;
            self.cpu_upload_epoch = self.revision;
            self.cpu_upload = Some(context.device.create_texture(
                &wgpu_cue::wgpu::TextureDescriptor {
                    label: Some("Cue Scry CPU snapshot upload"),
                    size: wgpu_cue::wgpu::Extent3d {
                        width: size.width,
                        height: size.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu_cue::wgpu::TextureDimension::D2,
                    format: wgpu_cue::wgpu::TextureFormat::Rgba8UnormSrgb,
                    usage: wgpu_cue::wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu_cue::wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                },
            ));
            self.cpu_upload_size = Some(frame_size);
        }
        let texture = self.cpu_upload.as_ref().expect("CPU texture allocated");
        context.queue.write_texture(
            wgpu_cue::wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu_cue::wgpu::Origin3d::ZERO,
                aspect: wgpu_cue::wgpu::TextureAspect::All,
            },
            pixels.as_raw(),
            wgpu_cue::wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.width * 4),
                rows_per_image: Some(size.height),
            },
            wgpu_cue::wgpu::Extent3d {
                width: size.width,
                height: size.height,
                depth_or_array_layers: 1,
            },
        );
        self.revision = self.revision.checked_add(1).ok_or(Error::Exhausted)?;
        self.last_transfer = Some(FrameTransfer::CpuOnly);
        if self.report.evidence != Evidence::Observed {
            self.report.evidence = Evidence::Observed;
            self.report_dirty = true;
        }
        Ok(Rendered::Changed(TextureFrame {
            texture: texture.clone(),
            stamp: FrameStamp {
                scope: self.scope(),
                allocation_epoch: self.cpu_upload_epoch,
                content_revision: self.revision,
            },
            device_epoch: context.device_epoch,
            alpha: Alpha::Straight,
            encoding: Encoding::Srgb,
        }))
    }
    fn flush_supplier(&mut self) -> Result<bool> {
        if let Some(event) = self.outgoing.take() {
            match self.protocol.emit(event.clone()) {
                Ok(()) => {}
                Err(Error::Backpressure) => {
                    self.outgoing = Some(event);
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        }
        // Bounded turn. The producer's authoritative queue is the only queue drained.
        for _ in 0..32 {
            let Some(event) = self.producer.poll_web_surface_event() else {
                return Ok(true);
            };
            if let WebSurfaceEvent::ScriptCompleted { id, result } = event {
                self.protocol.settle(
                    RequestKey {
                        scope: self.scope(),
                        id: RequestId(id.get()),
                    },
                    result.map(Reply::Text).map_err(Error::Backend),
                )?;
                continue;
            }
            let event = match event {
                WebSurfaceEvent::Navigation(NavigationEvent::Starting { url }) => {
                    Event::NavigationStarted { address: url }
                }
                WebSurfaceEvent::Navigation(NavigationEvent::SourceChanged { url }) => {
                    Event::AddressChanged(url)
                }
                WebSurfaceEvent::Navigation(NavigationEvent::Completed { url, success }) => {
                    Event::NavigationFinished {
                        address: url,
                        success,
                    }
                }
                WebSurfaceEvent::Navigation(NavigationEvent::TitleChanged { title }) => {
                    Event::TitleChanged(title)
                }
                WebSurfaceEvent::Navigation(NavigationEvent::NewWindowRequested { url }) => {
                    Event::NavigationRequested { address: url }
                }
                WebSurfaceEvent::Navigation(
                    NavigationEvent::TextInputFocused { state }
                    | NavigationEvent::TextInputChanged { state },
                ) => Event::TextInput(Some(TextInputState {
                    element_kind: state.element_kind,
                    input_type: state.input_type,
                    input_mode: state.input_mode,
                    autocomplete: state.autocomplete,
                    multiline: state.is_multiline,
                    password: state.is_password,
                    selection_utf16: (state.selection_start, state.selection_end),
                    caret: LogicalRect {
                        x: state.caret_rect.x,
                        y: state.caret_rect.y,
                        width: state.caret_rect.width,
                        height: state.caret_rect.height,
                    },
                })),
                WebSurfaceEvent::Navigation(NavigationEvent::TextInputBlurred) => {
                    Event::TextInput(None)
                }
                WebSurfaceEvent::WebMessage(message) => Event::Message(message),
                other => Event::Diagnostic(format!("{other:?}")),
            };
            match self.protocol.emit(event.clone()) {
                Ok(()) => {}
                Err(Error::Backpressure) => {
                    self.outgoing = Some(event);
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }
    fn execute(&mut self, key: RequestKey, command: Command) -> Option<Result<Reply>> {
        let result = match command {
            Command::Navigate { address } => self.producer.load_url(&address),
            Command::LoadHtml { address, html } => {
                self.producer.load_html_with_base_url(&html, &address)
            }
            Command::Reload => self.producer.reload(),
            Command::Stop => self.producer.stop(),
            Command::Back => self.producer.go_back().map(|_| ()),
            Command::Forward => self.producer.go_forward().map(|_| ()),
            Command::Script(script) => {
                return match self
                    .producer
                    .request_script_result(scrying::WebRequestId::new(key.id.0), &script)
                {
                    Ok(()) => None,
                    Err(e) => Some(Err(backend(e))),
                };
            }
            _ => return Some(Err(Error::Unsupported("operation is not exposed".into()))),
        };
        Some(result.map(|_| Reply::Dispatched).map_err(backend))
    }
}

mod engine;
mod frames;
mod surface;
mod texture;
