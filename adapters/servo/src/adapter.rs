use grafting_servo::{
    ServoEvent, ServoFactory, ServoKeyEvent, ServoModifiers, ServoMouseButton, ServoMouseEvent,
    ServoMouseKind, ServoProducerConfig, ServoSurface as ServoView, ServoViewRequest,
};
use grafting::servo as grafting_servo;
use std::{collections::VecDeque, sync::Arc, time::Duration};
use webcue::*;
use wgpu_cue::{Engine, FrameTransfer, RenderContext, Rendered, TextureFrame, TextureSource};

pub use grafting_servo::{A11yFocusPolicy, ServoProducerError};

fn backend(error: impl std::fmt::Display) -> Error {
    Error::Backend(error.to_string())
}

/// Process-scoped Servo factory. Construct it on the host UI thread and open
/// one or more Cue surfaces from it. The supplied device and queue must be the
/// same pair later passed to `GpuHost`.
pub struct ServoEngineFactory {
    inner: ServoFactory,
    transfer: FrameTransfer,
}

impl ServoEngineFactory {
    pub fn new(
        config: ServoProducerConfig,
        device: wgpu_cue::wgpu::Device,
        queue: wgpu_cue::wgpu::Queue,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        Self::new_with_transfer(config, device, queue, wake, FrameTransfer::PreferGpu)
    }

    pub fn new_with_transfer(
        config: ServoProducerConfig,
        device: wgpu_cue::wgpu::Device,
        queue: wgpu_cue::wgpu::Queue,
        wake: Arc<dyn Fn() + Send + Sync>,
        transfer: FrameTransfer,
    ) -> Result<Self> {
        let transfer = match transfer {
            FrameTransfer::PreferGpu => grafting::FrameTransfer::PreferGpu,
            FrameTransfer::GpuOnly => grafting::FrameTransfer::GpuOnly,
            FrameTransfer::CpuOnly => grafting::FrameTransfer::CpuOnly,
        };
        Ok(Self {
            inner: ServoFactory::new_with_transfer(config, device, queue, wake, transfer)
                .map_err(backend)?,
            transfer: match transfer {
                grafting::FrameTransfer::PreferGpu => FrameTransfer::PreferGpu,
                grafting::FrameTransfer::GpuOnly => FrameTransfer::GpuOnly,
                grafting::FrameTransfer::CpuOnly => FrameTransfer::CpuOnly,
            },
        })
    }

    pub fn open(
        &self,
        request: &ServoViewRequest,
        scope: Scope,
        viewport: Viewport,
    ) -> Result<ServoEngineSurface> {
        ServoEngineSurface::new_with_transfer(
            self.inner.build(request).map_err(backend)?,
            scope,
            viewport,
            self.transfer,
        )
    }
}

/// One real Servo view adapted to Cue's common control and presentation APIs.
/// Servo remains UI-thread-only; no `Send` or `Sync` promise is added here.
pub struct ServoEngineSurface {
    view: Option<ServoView>,
    protocol: Protocol,
    report: CapabilityReport,
    viewport: Viewport,
    visible: bool,
    commands: VecDeque<(RequestKey, Command)>,
    outgoing: VecDeque<Event>,
    frame_revision: u64,
    observed: bool,
    semantics: bool,
    semantic_initial: bool,
    semantic_revision: u64,
    publications: PublicationTracker,
    retired: bool,
    transfer: FrameTransfer,
    last_transfer: Option<FrameTransfer>,
}

impl ServoEngineSurface {
    pub fn new(view: ServoView, scope: Scope, viewport: Viewport) -> Result<Self> {
        Self::new_with_transfer(view, scope, viewport, FrameTransfer::PreferGpu)
    }

    pub fn new_with_transfer(
        mut view: ServoView,
        scope: Scope,
        viewport: Viewport,
        transfer: FrameTransfer,
    ) -> Result<Self> {
        let viewport = viewport.validate()?;
        view.resize(viewport.width, viewport.height);
        let report = CapabilityReport::new(
            BackendIdentity {
                engine: "servo.webview".into(),
                version: Some("servo 0.8.0 / grafting::servo".into()),
                platform: std::env::consts::OS.into(),
                build_features: vec!["wgpu-30".into(), "servo".into()],
            },
            PresentationMode::HostDevice,
            Evidence::Constructed,
            SemanticProtocol::AccesskitTree,
            Feature::ALL.map(|feature| {
                let status = match feature {
                    Feature::Navigation
                    | Feature::Reload
                    | Feature::History
                    | Feature::Zoom
                    | Feature::Mouse
                    | Feature::Scroll
                    | Feature::Keyboard
                    | Feature::NativeKeyboard
                    | Feature::Text
                    | Feature::Focus
                    | Feature::Semantics => Support::Supported,
                    Feature::Stop
                    | Feature::InlineHtml
                    | Feature::Find
                    | Feature::Capture
                    | Feature::ScriptResult
                    | Feature::CookieRead
                    | Feature::Ime
                    | Feature::Touch
                    | Feature::Pen
                    | Feature::Drag
                    | Feature::SemanticActions
                    | Feature::ResourceInterception
                    | Feature::Downloads
                    | Feature::Permissions
                    | Feature::Authentication
                    | Feature::Popups
                    | Feature::Devtools => Support::Unsupported(
                        "this Servo/Graft control is not exposed by the Cue adapter".into(),
                    ),
                };
                (feature, status)
            }),
        )?;
        Ok(Self {
            view: Some(view),
            protocol: Protocol::new(scope, 256)?,
            report,
            viewport,
            visible: true,
            commands: VecDeque::new(),
            outgoing: VecDeque::new(),
            frame_revision: 0,
            observed: false,
            semantics: false,
            semantic_initial: false,
            semantic_revision: 0,
            publications: PublicationTracker::new(scope),
            retired: false,
            transfer,
            last_transfer: None,
        })
    }

    fn view(&mut self) -> Result<&mut ServoView> {
        self.view.as_mut().ok_or(Error::Retired)
    }

    fn emit(&mut self, event: Event) {
        self.outgoing.push_back(event);
    }

    fn flush(&mut self) -> Result<()> {
        while let Some(event) = self.outgoing.front() {
            match self.protocol.emit(event.clone()) {
                Ok(()) => {
                    self.outgoing.pop_front();
                }
                Err(Error::Backpressure) => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn observe(&mut self) -> Result<()> {
        loop {
            let event = self.view()?.poll_event();
            let Some(event) = event else { break };
            match event {
                ServoEvent::AddressChanged { url } => self.emit(Event::AddressChanged(url)),
                ServoEvent::TitleChanged { title } => self.emit(Event::TitleChanged(title)),
                ServoEvent::NavigationStarted { url } => {
                    self.emit(Event::NavigationStarted { address: url })
                }
                ServoEvent::NavigationCommitted { url } => self.emit(Event::AddressChanged(url)),
                ServoEvent::NavigationFinished { url, title } => {
                    if let Some(title) = title {
                        self.emit(Event::TitleChanged(title));
                    }
                    self.emit(Event::NavigationFinished {
                        address: url,
                        success: true,
                    });
                }
                ServoEvent::NavigationFailed { url, reason } => {
                    self.emit(Event::NavigationFinished {
                        address: url,
                        success: false,
                    });
                    self.emit(Event::Diagnostic(reason));
                }
                ServoEvent::NavigationStopped { url } => {
                    self.emit(Event::NavigationFinished {
                        address: url,
                        success: false,
                    });
                    self.emit(Event::Diagnostic("Servo navigation stopped".into()));
                }
            }
        }
        if self.semantics {
            loop {
                let update = self.view()?.poll_accessibility_update();
                let Some(value) = update else { break };
                let tree: accesskit::TreeUpdate = match serde_json::from_value(value) {
                    Ok(tree) => tree,
                    Err(error) => {
                        if let Some(key) = self.publications.retire() {
                            self.emit(Event::SemanticsRetired(key));
                        }
                        self.semantics = false;
                        self.emit(Event::Diagnostic(format!(
                            "Servo accessibility update could not be decoded: {error}"
                        )));
                        break;
                    }
                };
                self.semantic_revision = self
                    .semantic_revision
                    .checked_add(1)
                    .ok_or(Error::Exhausted)?;
                let publication = self.publications.publish(self.semantic_revision)?;
                self.emit(Event::Semantics {
                    publication,
                    payload: SemanticPayload::Tree {
                        initialization: !self.semantic_initial,
                        update: tree,
                    },
                });
                self.semantic_initial = true;
            }
        }
        Ok(())
    }

    fn execute(&mut self, key: RequestKey, command: Command) -> Result<Reply> {
        match command {
            Command::Navigate { address } => self.view()?.load_url(&address).map_err(backend)?,
            Command::Reload => self.view()?.reload(),
            Command::Back => self.view()?.go_back(),
            Command::Forward => self.view()?.go_forward(),
            Command::Zoom(factor) => {
                self.view()?.set_page_zoom(factor);
            }
            Command::SetSemantics(enabled) => {
                if !enabled {
                    if let Some(key) = self.publications.retire() {
                        self.emit(Event::SemanticsRetired(key));
                    }
                    self.semantics = false;
                    self.semantic_initial = false;
                    self.view()?
                        .set_accessibility_active(false)
                        .map_err(backend)?;
                } else {
                    self.view()?
                        .set_accessibility_active(true)
                        .map_err(backend)?;
                    self.semantics = true;
                    self.semantic_initial = false;
                }
            }
            _ => {
                return Err(Error::Unsupported(
                    "operation is not exposed by the Servo adapter".into(),
                ));
            }
        }
        let _ = key;
        Ok(Reply::Dispatched)
    }

    fn update_report_observed(&mut self) {
        if self.observed {
            return;
        }
        self.report.evidence = Evidence::Observed;
        self.emit(Event::CapabilitiesChanged(self.report.clone()));
        self.observed = true;
    }
}

fn modifiers(value: SessionModifiers) -> ServoModifiers {
    ServoModifiers {
        shift: value.shift,
        ctrl: value.control,
        alt: value.alt,
        meta: value.meta,
    }
}

fn key_code(key: SessionKey) -> (u32, Option<String>) {
    match key {
        SessionKey::Character(text) => (
            text.chars()
                .next()
                .map_or(0, |ch| ch.to_ascii_uppercase() as u32),
            Some(text),
        ),
        SessionKey::Enter => (13, None),
        SessionKey::Tab => (9, None),
        SessionKey::Backspace => (8, None),
        SessionKey::Delete => (46, None),
        SessionKey::Escape => (27, None),
        SessionKey::Space => (32, Some(" ".into())),
        SessionKey::ArrowLeft => (37, None),
        SessionKey::ArrowUp => (38, None),
        SessionKey::ArrowRight => (39, None),
        SessionKey::ArrowDown => (40, None),
        SessionKey::Home => (36, None),
        SessionKey::End => (35, None),
        SessionKey::PageUp => (33, None),
        SessionKey::PageDown => (34, None),
        SessionKey::Unidentified => (0, None),
    }
}

impl Surface for ServoEngineSurface {
    fn scope(&self) -> Scope {
        self.protocol.scope()
    }
    fn capabilities(&self) -> &CapabilityReport {
        &self.report
    }
    fn set_viewport(&mut self, viewport: Viewport) -> Result<()> {
        self.protocol.ensure_live()?;
        let viewport = viewport.validate()?;
        self.view()?.resize(viewport.width, viewport.height);
        self.viewport = viewport;
        Ok(())
    }
    fn set_visible(&mut self, visible: bool) -> Result<()> {
        self.protocol.ensure_live()?;
        self.visible = visible;
        Ok(())
    }
    fn input(&mut self, input: Input) -> Result<()> {
        self.protocol.ensure_live()?;
        let scale = self.viewport.scale;
        let mouse = |x: f32, y: f32, kind| ServoMouseEvent {
            x: x * scale,
            y: y * scale,
            kind,
        };
        let view = self.view()?;
        match input {
            Input::NativeKey(key) => view.send_key(&ServoKeyEvent {
                key_code: key.key_code,
                modifiers: modifiers(key.modifiers),
                pressed: key.pressed,
                text: (!key.characters.is_empty()).then_some(key.characters),
            }),
            Input::Scroll { x, y, dx, dy, .. } => view.send_mouse(mouse(
                x,
                y,
                ServoMouseKind::ScrollPixels {
                    dx: dx * scale,
                    dy: dy * scale,
                },
            )),
            Input::Document(input) => match input {
                SessionInput::PointerMoved { x, y, .. } => {
                    view.send_mouse(mouse(x, y, ServoMouseKind::Moved))
                }
                SessionInput::PointerButton {
                    x,
                    y,
                    button,
                    state,
                    ..
                } => view.send_mouse(mouse(
                    x,
                    y,
                    ServoMouseKind::Button {
                        button: match button {
                            SessionPointerButton::Primary => ServoMouseButton::Left,
                            SessionPointerButton::Secondary => ServoMouseButton::Right,
                            SessionPointerButton::Auxiliary => ServoMouseButton::Middle,
                        },
                        pressed: state == SessionButtonState::Pressed,
                    },
                )),
                SessionInput::Key {
                    key,
                    state,
                    modifiers: key_modifiers,
                    ..
                } => {
                    let (key_code, text) = key_code(key);
                    view.send_key(&ServoKeyEvent {
                        key_code,
                        modifiers: modifiers(key_modifiers),
                        pressed: state == SessionButtonState::Pressed,
                        text,
                    });
                }
                SessionInput::KeyboardText(text) | SessionInput::Text(text) => {
                    if let Some(character) = text.chars().next() {
                        view.send_key(&ServoKeyEvent {
                            key_code: character.to_ascii_uppercase() as u32,
                            modifiers: ServoModifiers::default(),
                            pressed: true,
                            text: Some(text),
                        });
                    }
                }
                SessionInput::Focus(focused) => view.set_focused(focused),
                SessionInput::FocusMove(_) => {
                    return Err(Error::Unsupported(
                        "Servo focus traversal is not exposed by Graft".into(),
                    ));
                }
                SessionInput::Ime(_) => {
                    return Err(Error::Unsupported(
                        "Servo IME composition is not exposed by Graft".into(),
                    ));
                }
                SessionInput::Cancel => {
                    return Err(Error::Unsupported(
                        "Servo input cancellation is not exposed by Graft".into(),
                    ));
                }
            },
        }
        Ok(())
    }
    fn request(&mut self, id: RequestId, command: Command) -> Result<RequestKey> {
        self.report.require(command.feature())?;
        if let Command::Zoom(value) = command
            && (!value.is_finite() || value <= 0.0)
        {
            return Err(Error::Invalid("zoom must be finite and positive".into()));
        }
        let key = self.protocol.accept(id)?;
        self.commands.push_back((key, command));
        Ok(key)
    }
    fn semantic_action(&mut self, _: SemanticAction) -> Result<()> {
        Err(Error::Unsupported(
            "Graft Servo semantic actions are not exposed".into(),
        ))
    }
    fn advance(&mut self, _: Duration) -> Result<()> {
        self.protocol.ensure_live()?;
        self.flush()?;
        grafting_servo::pump().map_err(backend)?;
        self.observe()?;
        while let Some((key, command)) = self.commands.pop_front() {
            match self.execute(key, command) {
                Ok(reply) => self.protocol.settle(key, Ok(reply))?,
                Err(error) => self.protocol.settle(key, Err(error))?,
            }
        }
        self.observe()?;
        self.flush()
    }
    fn poll_event(&mut self) -> Option<Envelope> {
        self.protocol.poll()
    }
    fn retire(&mut self) -> Result<()> {
        if self.retired {
            return Ok(());
        }
        if let Some(key) = self.publications.retire() {
            self.emit(Event::SemanticsRetired(key));
        }
        self.view.take();
        self.protocol.retire()?;
        self.retired = true;
        self.flush()
    }
}

impl TextureSource for ServoEngineSurface {
    fn render(&mut self, context: &RenderContext<'_>, needs_frame: bool) -> Result<Rendered> {
        self.protocol.ensure_live()?;
        if !self.visible {
            return Ok(Rendered::Pending);
        }
        let Some(frame) = self.view()?.acquire_host_frame().map_err(backend)? else {
            return Ok(if needs_frame {
                Rendered::Pending
            } else {
                Rendered::Unchanged
            });
        };
        let path = self
            .view()?
            .last_transfer_path()
            .ok_or_else(|| Error::Backend("Servo frame did not report its transfer path".into()))?;
        let path_allowed = match self.transfer {
            FrameTransfer::PreferGpu => true,
            FrameTransfer::GpuOnly => path == grafting::TransferPath::Gpu,
            FrameTransfer::CpuOnly => path == grafting::TransferPath::Cpu,
        };
        if !path_allowed {
            return Err(Error::Unsupported(format!(
                "Servo used {path:?} transfer for {:?} request",
                self.transfer
            )));
        }
        self.last_transfer = Some(match path {
            grafting::TransferPath::Gpu => FrameTransfer::GpuOnly,
            grafting::TransferPath::Cpu => FrameTransfer::CpuOnly,
        });
        if frame.imported.size.width != context.viewport.width
            || frame.imported.size.height != context.viewport.height
        {
            return Err(Error::Invalid(
                "Servo frame extent differs from Cue viewport".into(),
            ));
        }
        self.frame_revision = self.frame_revision.checked_add(1).ok_or(Error::Exhausted)?;
        self.update_report_observed();
        Ok(Rendered::Changed(TextureFrame {
            texture: frame.imported.texture,
            stamp: FrameStamp {
                scope: self.scope(),
                allocation_epoch: frame.resource_epoch.max(1),
                content_revision: self.frame_revision,
            },
            device_epoch: context.device_epoch,
            alpha: Alpha::Premultiplied,
            encoding: Encoding::Srgb,
        }))
    }

    fn supports_transfer(&self, transfer: FrameTransfer) -> bool {
        self.transfer == transfer
    }

    fn actual_transfer(&self) -> Option<FrameTransfer> {
        self.last_transfer
    }
}

impl Engine for ServoEngineSurface {
    fn source(&mut self) -> wgpu_cue::Source<'_> {
        wgpu_cue::Source::HostDevice(self)
    }

    fn source_for_transfer(&mut self, transfer: FrameTransfer) -> Result<wgpu_cue::Source<'_>> {
        if transfer != self.transfer {
            return Err(Error::Unsupported(format!(
                "Servo was constructed with {:?} transfer, not {transfer:?}",
                self.transfer
            )));
        }
        self.report.presentation = PresentationMode::HostDevice;
        Ok(wgpu_cue::Source::HostDevice(self))
    }
}
