// SPDX-License-Identifier: MPL-2.0
//! CEF browser surfaces through Welding, the shared Webcue control contract,
//! and the host-device presenter.
#![forbid(unsafe_code)]

use std::{collections::VecDeque, time::Duration};
use webcue::*;
use welding::{
    CefSurfaceEvent, CefSurfaceMode, CefSurfaceProducer, EventModifiers, FocusDirection,
    HostWgpuContext, KeyEvent, KeyEventKind, MouseAction, MouseButton, MouseEvent, NavigationEvent,
    WebRequestId,
};
use wgpu_cue::{Engine, FrameTransfer, RenderContext, Rendered, TextureFrame, TextureSource};

/// A Cue control surface wrapping one platform-specific Welding CEF producer.
/// Welding owns CEF callbacks and native texture import; Cue exposes the common
/// control protocol and returns imported textures through its retained presenter.
pub struct WeldSurface {
    producer: Box<dyn CefSurfaceProducer>,
    protocol: Protocol,
    report: CapabilityReport,
    viewport: Viewport,
    visible: bool,
    commands: VecDeque<(RequestKey, Command)>,
    outgoing: VecDeque<Event>,
    revision: u64,
    last_transfer: Option<FrameTransfer>,
    observed: bool,
    retired: bool,
}

fn backend(error: impl std::fmt::Display) -> Error {
    Error::Backend(error.to_string())
}

fn cue_transfer(transfer: welding::FrameTransfer) -> FrameTransfer {
    match transfer {
        welding::FrameTransfer::PreferGpu => FrameTransfer::PreferGpu,
        welding::FrameTransfer::GpuOnly => FrameTransfer::GpuOnly,
        welding::FrameTransfer::CpuOnly => FrameTransfer::CpuOnly,
    }
}

fn modifier_flags(modifiers: SessionModifiers) -> EventModifiers {
    EventModifiers {
        shift: modifiers.shift,
        ctrl: modifiers.control,
        alt: modifiers.alt,
        meta: modifiers.meta,
        ..Default::default()
    }
}

fn canonical_key(key: SessionKey) -> (i32, Option<char>) {
    match key {
        SessionKey::Character(text) => (
            text.chars()
                .next()
                .map_or(0, |ch| ch.to_ascii_uppercase() as i32),
            text.chars().next(),
        ),
        SessionKey::Enter => (13, None),
        SessionKey::Tab => (9, None),
        SessionKey::Backspace => (8, None),
        SessionKey::Delete => (46, None),
        SessionKey::Escape => (27, None),
        SessionKey::Space => (32, Some(' ')),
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

impl WeldSurface {
    /// Wrap a platform producer. This constructor is the only engine-specific
    /// choice needed by a host that uses `Engine` and `Presenter::present_engine`.
    pub fn new(
        mut producer: impl CefSurfaceProducer + 'static,
        scope: Scope,
        viewport: Viewport,
    ) -> Result<Self> {
        let viewport = viewport.validate()?;
        producer
            .resize(dpi::PhysicalSize::new(viewport.width, viewport.height))
            .map_err(backend)?;
        producer.set_scale_factor(viewport.scale).map_err(backend)?;
        producer.set_visible(true).map_err(backend)?;
        let supplier = producer.capabilities();
        let status = |supported, reason: &'static str| {
            if supported {
                Support::Supported
            } else {
                Support::Unsupported(reason.into())
            }
        };
        let runtime = supplier.preferred_mode != CefSurfaceMode::Unsupported;
        let features = Feature::ALL.map(|feature| {
            let value = match feature {
                Feature::Navigation | Feature::Reload | Feature::Stop | Feature::History
                | Feature::ScriptResult | Feature::Mouse | Feature::Scroll
                | Feature::NativeKeyboard | Feature::Text | Feature::Ime
                | Feature::Focus => status(runtime, "Welding CEF runtime is unavailable"),
                Feature::InlineHtml => if runtime { Support::Partial("the shared contract cannot provide an HTML base address to Welding".into()) } else { Support::Unsupported("Welding CEF runtime is unavailable".into()) },
                Feature::Find => status(runtime, "Welding CEF runtime is unavailable"),
                Feature::Zoom => status(runtime, "Welding CEF runtime is unavailable"),
                Feature::Capture | Feature::Touch | Feature::Pen | Feature::Drag
                | Feature::Downloads | Feature::Permissions | Feature::Authentication
                | Feature::CookieRead | Feature::Devtools => Support::Unsupported("Welding exposes this capability, but Cue has not mapped it into the shared command/event contract".into()),
                Feature::Popups => if runtime { Support::Partial("CEF popup browsers are surfaced as host navigation requests; widget surfaces remain accessible through producer_mut".into()) } else { Support::Unsupported("Welding CEF runtime is unavailable".into()) },
                Feature::Keyboard => if runtime { Support::Partial("canonical keys map to common virtual-key codes; use NativeKeyboard for platform codes".into()) } else { Support::Unsupported("Welding CEF runtime is unavailable".into()) },
                Feature::Semantics | Feature::SemanticActions => Support::Unsupported("CEF accessibility is not mapped to Cue semantic publications".into()),
                Feature::ResourceInterception => Support::Unsupported("resource interception remains owned by the CEF host".into()),
            };
            (feature, value)
        });
        // Welding returns a host-device texture for both GPU imports and CPU
        // paint uploads. The transfer path is reported separately per frame.
        let presentation = PresentationMode::HostDevice;
        let report = CapabilityReport::new(
            BackendIdentity {
                engine: "weld.cef".into(),
                version: Some("welding 0.15.1".into()),
                platform: std::env::consts::OS.into(),
                build_features: vec![
                    "wgpu-30".into(),
                    if cfg!(feature = "cef-runtime") {
                        "cef-runtime"
                    } else {
                        "cef-runtime-disabled"
                    }
                    .into(),
                ],
            },
            presentation,
            if runtime {
                Evidence::Constructed
            } else {
                Evidence::BuildAvailable
            },
            SemanticProtocol::Unavailable,
            features,
        )?;
        Ok(Self {
            producer: Box::new(producer),
            protocol: Protocol::new(scope, 256)?,
            report,
            viewport,
            visible: true,
            commands: VecDeque::new(),
            outgoing: VecDeque::new(),
            revision: 0,
            last_transfer: None,
            observed: false,
            retired: false,
        })
    }

    /// Access Welding's full platform API for operations outside Webcue's
    /// common command vocabulary, such as cookies, downloads, permission
    /// decisions, popup widgets, printing, and DevTools protocol messages.
    pub fn producer_mut(&mut self) -> &mut dyn CefSurfaceProducer {
        self.producer.as_mut()
    }

    /// Whether CEF has delivered its final browser-close callback.
    pub fn is_closed(&self) -> bool {
        self.producer.is_closed()
    }

    fn execute(&mut self, key: RequestKey, command: Command) -> Result<Option<Reply>> {
        let dispatched = match command {
            Command::Navigate { address } => self.producer.navigate_to_url(&address),
            Command::LoadHtml { html, .. } => self.producer.navigate_to_string(&html, "text/html"),
            Command::Reload => self.producer.reload(),
            Command::Stop => self.producer.stop(),
            Command::Back => self.producer.go_back(),
            Command::Forward => self.producer.go_forward(),
            Command::Script(script) => {
                self.producer
                    .request_script_result(WebRequestId::new(key.id.0), &script)
                    .map_err(backend)?;
                return Ok(None);
            }
            Command::Find { text, backwards } => {
                self.producer.find(&text, !backwards, false, false)
            }
            Command::Zoom(factor) => self
                .producer
                .set_zoom_level(f64::from(factor).ln() / 1.2_f64.ln()),
            Command::SetSemantics(_) | Command::ReadCookies { .. } | Command::Capture => {
                return Err(Error::Unsupported(
                    "operation is not mapped by Cue Weld".into(),
                ));
            }
        };
        dispatched.map(|_| Some(Reply::Dispatched)).map_err(backend)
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
        for _ in 0..32 {
            let Some(event) = self.producer.poll_web_event() else {
                break;
            };
            match event {
                CefSurfaceEvent::ScriptCompleted { id, result } => {
                    self.protocol.settle(
                        RequestKey {
                            scope: self.scope(),
                            id: RequestId(id.get()),
                        },
                        result.map(Reply::Text).map_err(Error::Backend),
                    )?;
                }
                CefSurfaceEvent::Navigation(NavigationEvent::LoadStart { url }) => {
                    self.emit(Event::NavigationStarted { address: url });
                }
                CefSurfaceEvent::Navigation(NavigationEvent::LoadEnd { url, http_status }) => {
                    self.emit(Event::NavigationFinished {
                        address: url,
                        success: (200..400).contains(&http_status),
                    });
                }
                CefSurfaceEvent::Navigation(NavigationEvent::LoadError {
                    url, error_text, ..
                }) => {
                    self.emit(Event::NavigationFinished {
                        address: url,
                        success: false,
                    });
                    self.emit(Event::Diagnostic(error_text));
                }
                CefSurfaceEvent::Navigation(NavigationEvent::AddressChanged { url }) => {
                    self.emit(Event::AddressChanged(url));
                }
                CefSurfaceEvent::Navigation(NavigationEvent::TitleChanged { title }) => {
                    self.emit(Event::TitleChanged(title));
                }
                CefSurfaceEvent::Navigation(NavigationEvent::NewWindowRequested {
                    url, ..
                }) => {
                    self.emit(Event::NavigationRequested { address: url });
                }
                CefSurfaceEvent::WebMessage(message) => {
                    self.emit(Event::Message(message));
                }
                other => {
                    self.emit(Event::Diagnostic(format!(
                        "Welding event not mapped: {other:?}"
                    )));
                }
            }
        }
        Ok(())
    }
}

impl Surface for WeldSurface {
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
            .map_err(backend)?;
        if viewport.scale != self.viewport.scale {
            self.producer
                .set_scale_factor(viewport.scale)
                .map_err(backend)?;
        }
        self.viewport = viewport;
        Ok(())
    }
    fn set_visible(&mut self, visible: bool) -> Result<()> {
        self.protocol.ensure_live()?;
        self.producer.set_visible(visible).map_err(backend)?;
        self.visible = visible;
        Ok(())
    }
    fn input(&mut self, input: Input) -> Result<()> {
        self.protocol.ensure_live()?;
        match input {
            Input::NativeKey(key) => {
                let event = KeyEvent {
                    kind: if key.pressed {
                        KeyEventKind::KeyDown
                    } else {
                        KeyEventKind::KeyUp
                    },
                    windows_key_code: key.key_code as i32,
                    native_key_code: key.scan_code as i32,
                    character: key.characters.chars().next(),
                    modifiers: modifier_flags(key.modifiers),
                };
                self.producer.send_keyboard_input(event).map_err(backend)?;
                if key.pressed {
                    for character in key.characters.chars() {
                        self.producer
                            .send_keyboard_input(KeyEvent {
                                kind: KeyEventKind::Char,
                                windows_key_code: key.key_code as i32,
                                native_key_code: key.scan_code as i32,
                                character: Some(character),
                                modifiers: modifier_flags(key.modifiers),
                            })
                            .map_err(backend)?;
                    }
                }
                Ok(())
            }
            Input::Scroll {
                x,
                y,
                dx,
                dy,
                modifiers,
            } => self
                .producer
                .send_mouse_input(MouseEvent {
                    x: (x * self.viewport.scale) as i32,
                    y: (y * self.viewport.scale) as i32,
                    button: MouseButton::Left,
                    action: MouseAction::WheelScrolled {
                        delta_x: dx as i32,
                        delta_y: dy as i32,
                    },
                    modifiers: modifier_flags(modifiers),
                })
                .map_err(backend),
            Input::Document(input) => match input {
                SessionInput::PointerMoved { x, y, modifiers } => self
                    .producer
                    .send_mouse_input(MouseEvent {
                        x: (x * self.viewport.scale) as i32,
                        y: (y * self.viewport.scale) as i32,
                        button: MouseButton::Left,
                        action: MouseAction::Moved,
                        modifiers: modifier_flags(modifiers),
                    })
                    .map_err(backend),
                SessionInput::PointerButton {
                    x,
                    y,
                    button,
                    state,
                    modifiers,
                } => self
                    .producer
                    .send_mouse_input(MouseEvent {
                        x: (x * self.viewport.scale) as i32,
                        y: (y * self.viewport.scale) as i32,
                        button: match button {
                            SessionPointerButton::Primary => MouseButton::Left,
                            SessionPointerButton::Secondary => MouseButton::Right,
                            SessionPointerButton::Auxiliary => MouseButton::Middle,
                        },
                        action: if state == SessionButtonState::Pressed {
                            MouseAction::Pressed
                        } else {
                            MouseAction::Released
                        },
                        modifiers: modifier_flags(modifiers),
                    })
                    .map_err(backend),
                SessionInput::Key {
                    key,
                    state,
                    modifiers,
                    ..
                } => {
                    let (key_code, character) = canonical_key(key);
                    self.producer
                        .send_keyboard_input(KeyEvent {
                            kind: if state == SessionButtonState::Pressed {
                                KeyEventKind::KeyDown
                            } else {
                                KeyEventKind::KeyUp
                            },
                            windows_key_code: key_code,
                            native_key_code: 0,
                            character,
                            modifiers: modifier_flags(modifiers),
                        })
                        .map_err(backend)
                }
                SessionInput::KeyboardText(text) | SessionInput::Text(text) => {
                    for character in text.chars() {
                        self.producer
                            .send_keyboard_input(KeyEvent {
                                kind: KeyEventKind::Char,
                                windows_key_code: character as i32,
                                native_key_code: 0,
                                character: Some(character),
                                modifiers: EventModifiers::default(),
                            })
                            .map_err(backend)?;
                    }
                    Ok(())
                }
                SessionInput::Ime(ime) => match ime {
                    SessionIme::Enabled => Ok(()),
                    SessionIme::Preedit { text, selection } => self
                        .producer
                        .ime_set_composition(
                            &text,
                            selection.map(|(a, b)| (a as u32, b as u32)).unwrap_or((
                                text.chars().count() as u32,
                                text.chars().count() as u32,
                            )),
                        )
                        .map_err(backend),
                    SessionIme::Commit(text) => {
                        self.producer.ime_commit_text(&text).map_err(backend)
                    }
                    SessionIme::Disabled => {
                        self.producer.ime_finish_composing(true).map_err(backend)
                    }
                },
                SessionInput::Focus(true) => self
                    .producer
                    .move_focus(FocusDirection::Forward)
                    .map_err(backend),
                SessionInput::Focus(false) => Err(Error::Unsupported(
                    "CEF does not expose an explicit focus-release operation".into(),
                )),
                SessionInput::FocusMove(direction) => self
                    .producer
                    .move_focus(if direction == SessionFocusDirection::Forward {
                        FocusDirection::Forward
                    } else {
                        FocusDirection::Backward
                    })
                    .map_err(backend),
                SessionInput::Cancel => self.producer.ime_cancel_composition().map_err(backend),
            },
        }
    }
    fn request(&mut self, id: RequestId, command: Command) -> Result<RequestKey> {
        self.report.require(command.feature())?;
        if let Command::Zoom(factor) = command
            && (!factor.is_finite() || factor <= 0.0)
        {
            return Err(Error::Invalid("zoom must be finite and positive".into()));
        }
        let key = self.protocol.accept(id)?;
        self.commands.push_back((key, command));
        Ok(key)
    }
    fn semantic_action(&mut self, _: SemanticAction) -> Result<()> {
        Err(Error::Unsupported(
            "CEF semantic actions are not mapped by Cue Weld".into(),
        ))
    }
    fn advance(&mut self, _: Duration) -> Result<()> {
        self.protocol.ensure_live()?;
        self.flush()?;
        self.observe()?;
        while let Some((key, command)) = self.commands.pop_front() {
            match self.execute(key, command) {
                Ok(Some(reply)) => self.protocol.settle(key, Ok(reply))?,
                Ok(None) => {}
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
        let stopped = self.producer.close().map_err(backend);
        self.protocol.retire()?;
        self.retired = true;
        stopped
    }
}

impl TextureSource for WeldSurface {
    fn render(&mut self, context: &RenderContext<'_>, needs_frame: bool) -> Result<Rendered> {
        self.protocol.ensure_live()?;
        let native = HostWgpuContext::new(context.device.clone(), context.queue.clone());
        let Some((imported, mode)) = self
            .producer
            .acquire_frame_with_mode(&native)
            .map_err(backend)?
        else {
            return Ok(if needs_frame {
                Rendered::Pending
            } else {
                Rendered::Unchanged
            });
        };
        self.last_transfer = Some(match mode {
            CefSurfaceMode::AcceleratedPaint => FrameTransfer::GpuOnly,
            #[cfg(feature = "cef-runtime")]
            CefSurfaceMode::CpuPaint => FrameTransfer::CpuOnly,
            CefSurfaceMode::Unsupported => {
                return Err(Error::Unsupported(
                    "Welding returned a frame without a supported transfer mode".into(),
                ));
            }
            _ => {
                return Err(Error::Unsupported(
                    "Welding returned an unknown frame transfer mode".into(),
                ));
            }
        });
        if imported.size.width != context.viewport.width
            || imported.size.height != context.viewport.height
        {
            return Err(Error::Invalid(
                "Welding frame extent differs from Cue viewport".into(),
            ));
        }
        self.revision = self.revision.checked_add(1).ok_or(Error::Exhausted)?;
        if !self.observed {
            self.report.evidence = Evidence::Observed;
            self.emit(Event::CapabilitiesChanged(self.report.clone()));
            self.observed = true;
        }
        Ok(Rendered::Changed(TextureFrame {
            texture: imported.texture,
            stamp: FrameStamp {
                scope: self.scope(),
                allocation_epoch: imported.generation.max(1),
                content_revision: self.revision,
            },
            device_epoch: context.device_epoch,
            alpha: Alpha::Premultiplied,
            encoding: if imported.format.is_srgb() {
                Encoding::Srgb
            } else {
                Encoding::LinearSrgb
            },
        }))
    }

    fn supports_transfer(&self, transfer: FrameTransfer) -> bool {
        cue_transfer(self.producer.frame_transfer()) == transfer
    }

    fn actual_transfer(&self) -> Option<FrameTransfer> {
        self.last_transfer
    }
}

impl Engine for WeldSurface {
    fn source(&mut self) -> wgpu_cue::Source<'_> {
        wgpu_cue::Source::HostDevice(self)
    }

    fn source_for_transfer(&mut self, transfer: FrameTransfer) -> Result<wgpu_cue::Source<'_>> {
        let selected = cue_transfer(self.producer.frame_transfer());
        if selected != transfer {
            return Err(Error::Unsupported(format!(
                "requested {transfer:?} transfer but Welding was constructed with {selected:?}"
            )));
        }
        Ok(wgpu_cue::Source::HostDevice(self))
    }
}
