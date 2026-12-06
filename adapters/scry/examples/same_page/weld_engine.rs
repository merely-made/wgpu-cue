// SPDX-License-Identifier: MPL-2.0
use std::{collections::VecDeque, time::Duration};
use webcue::*;
use wgpu_cue::{Engine, FrameTransfer, RenderContext, TextureSource};
use wgpu_cue_weld::WeldSurface;

struct CefCloseLogger;
impl log::Log for CefCloseLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Debug && metadata.target().contains("macos_cef")
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) && record.args().to_string() == "CEF on_before_close" {
            eprintln!("CEF close callback: {}", record.args());
        }
    }
    fn flush(&self) {}
}
static CEF_CLOSE_LOGGER: CefCloseLogger = CefCloseLogger;

pub(super) fn initialize_runtime() -> welding::CefRuntime {
    let _ = log::set_logger(&CEF_CLOSE_LOGGER);
    log::set_max_level(log::LevelFilter::Debug);
    let executable = std::env::current_exe().expect("app executable path");
    let frameworks = executable
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "MacOS"))
        .expect("run the example from its macOS app bundle")
        .parent()
        .expect("Contents directory")
        .join("Frameworks");
    let framework = frameworks.join("Chromium Embedded Framework.framework");
    assert!(
        framework.exists(),
        "CEF framework is missing: {}",
        framework.display()
    );
    let mut config = welding::CefRuntimeConfig::new(frameworks, welding::CefSandboxMode::Sandboxed);
    config.cache_path = Some(
        std::env::var_os("CUE_CEF_CACHE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("wgpu-cue-same-page-cef-cache")),
    );
    config
        .command_line_switches
        .push(("use-mock-keychain".into(), None));
    eprintln!("Cue Weld: initialize CEF before creating the winit event loop");
    welding::CefRuntime::initialize(config).expect("CEF initialization failed")
}

pub(super) struct PreparedWeldEngine {
    runtime: Option<welding::CefRuntime>,
    config: welding::macos_cef::MacosCefConfig,
    profile: Option<welding::macos_cef::PreparedMacosCefProfile>,
    _host_context: welding::HostWgpuContext,
    scope: Scope,
    viewport: Viewport,
    transfer: FrameTransfer,
    report: CapabilityReport,
    inner: Option<WeldSurface>,
    pending: VecDeque<(RequestKey, Command)>,
    protocol: Protocol,
    retired: bool,
}

impl PreparedWeldEngine {
    pub(super) fn new(
        runtime: welding::CefRuntime,
        config: welding::macos_cef::MacosCefConfig,
        profile: welding::macos_cef::PreparedMacosCefProfile,
        host_context: welding::HostWgpuContext,
        scope: Scope,
        viewport: Viewport,
        transfer: FrameTransfer,
    ) -> Self {
        let report = CapabilityReport::new(
            BackendIdentity {
                engine: "welding.cef".into(),
                version: Some("welding 0.15.1 / CEF 156".into()),
                platform: "macos".into(),
                build_features: vec!["wgpu-30".into(), "sandboxed-cef".into()],
            },
            PresentationMode::HostDevice,
            Evidence::Constructed,
            SemanticProtocol::Unavailable,
            Feature::ALL.map(|feature| {
                let support = match feature {
                    Feature::Navigation
                    | Feature::Reload
                    | Feature::Stop
                    | Feature::History
                    | Feature::ScriptResult
                    | Feature::Mouse
                    | Feature::Scroll
                    | Feature::NativeKeyboard
                    | Feature::Text
                    | Feature::Ime
                    | Feature::Focus
                    | Feature::Find
                    | Feature::Zoom => Support::Supported,
                    Feature::InlineHtml => {
                        Support::Partial("Welding loads HTML with a base address".into())
                    }
                    Feature::Keyboard => {
                        Support::Partial("canonical keys map to common virtual-key codes".into())
                    }
                    Feature::Popups => {
                        Support::Partial("CEF popup browsers are host navigation requests".into())
                    }
                    _ => Support::Unsupported("not mapped by the Cue Welding adapter".into()),
                };
                (feature, support)
            }),
        )
        .expect("complete CEF capability report");
        let protocol = Protocol::new(scope, 256).unwrap();
        Self {
            runtime: Some(runtime),
            config,
            profile: Some(profile),
            _host_context: host_context,
            scope,
            viewport,
            transfer,
            report,
            inner: None,
            pending: VecDeque::new(),
            protocol,
            retired: false,
        }
    }

    fn create_inner(&mut self) -> Result<()> {
        if self.runtime.is_none() {
            return Err(Error::Retired);
        }
        let Some(profile) = self.profile.as_mut() else {
            return Err(Error::Retired);
        };
        if let Some(producer) = welding::macos_cef::MacosCefProducer::try_new_with_prepared_profile(
            &self.config,
            profile,
        )
        .map_err(|error| Error::Backend(error.to_string()))?
        {
            self.profile.take();
            let mut inner = WeldSurface::new(producer, self.scope, self.viewport)?;
            inner.set_visible(true)?;
            while let Some((key, command)) = self.pending.pop_front() {
                inner.request(key.id, command)?;
            }
            self.inner = Some(inner);
        }
        Ok(())
    }
}

impl Surface for PreparedWeldEngine {
    fn scope(&self) -> Scope {
        self.scope
    }
    fn capabilities(&self) -> &CapabilityReport {
        self.inner
            .as_ref()
            .map_or(&self.report, Surface::capabilities)
    }
    fn set_viewport(&mut self, viewport: Viewport) -> Result<()> {
        let viewport = viewport.validate()?;
        self.viewport = viewport;
        if let Some(inner) = &mut self.inner {
            inner.set_viewport(viewport)?;
        }
        Ok(())
    }
    fn set_visible(&mut self, visible: bool) -> Result<()> {
        if let Some(inner) = &mut self.inner {
            inner.set_visible(visible)?;
        }
        Ok(())
    }
    fn input(&mut self, input: Input) -> Result<()> {
        self.inner.as_mut().ok_or(Error::Backpressure)?.input(input)
    }
    fn request(&mut self, id: RequestId, command: Command) -> Result<RequestKey> {
        self.report.require(command.feature())?;
        let key = self.protocol.accept(id)?;
        if let Some(inner) = &mut self.inner {
            inner.request(id, command)?;
        } else {
            self.pending.push_back((key, command));
        }
        Ok(key)
    }
    fn semantic_action(&mut self, action: SemanticAction) -> Result<()> {
        self.inner
            .as_mut()
            .ok_or(Error::Backpressure)?
            .semantic_action(action)
    }
    fn advance(&mut self, now: Duration) -> Result<()> {
        if self.retired {
            return Err(Error::Retired);
        }
        if let Some(runtime) = &self.runtime {
            runtime.do_message_loop_work();
        }
        if self.inner.is_none() {
            self.create_inner()?;
        }
        if let Some(inner) = &mut self.inner {
            inner.advance(now)?;
            while let Some(envelope) = inner.poll_event() {
                match envelope.event {
                    Event::Completed { request, result } => {
                        self.protocol.settle(request, result)?
                    }
                    event => self.protocol.emit(event)?,
                }
            }
        }
        Ok(())
    }
    fn poll_event(&mut self) -> Option<Envelope> {
        self.protocol.poll()
    }
    fn retire(&mut self) -> Result<()> {
        if self.retired {
            return Ok(());
        }
        eprintln!("Cue Weld shutdown: closing producer");
        if let Some(inner) = &mut self.inner {
            eprintln!(
                "Cue Weld shutdown: producer is_closed before close = {}",
                inner.is_closed()
            );
            inner.retire()?;
            eprintln!(
                "Cue Weld shutdown: producer is_closed after close = {}",
                inner.is_closed()
            );
        }
        eprintln!("Cue Weld shutdown: producer close requested");
        self.protocol.retire()?;
        if let Some(runtime) = &self.runtime {
            if let Some(inner) = &self.inner {
                let mut pumps = 0_u64;
                while !inner.is_closed() {
                    runtime.do_message_loop_work();
                    pumps += 1;
                    if pumps % 50 == 0 {
                        eprintln!("Cue Weld shutdown: waiting for CEF close ({pumps} pumps)");
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                eprintln!("Cue Weld shutdown: CEF close confirmed after {pumps} pumps");
                runtime.do_message_loop_work();
                eprintln!("Cue Weld shutdown: final CEF message-loop pump complete");
            }
        }
        self.inner.take();
        eprintln!("Cue Weld shutdown: producer dropped");
        self.profile.take();
        eprintln!("Cue Weld shutdown: prepared profile dropped");
        self.runtime.take();
        eprintln!("Cue Weld shutdown: runtime dropped");
        self.retired = true;
        Ok(())
    }
}

impl TextureSource for PreparedWeldEngine {
    fn render(
        &mut self,
        context: &RenderContext<'_>,
        needs_frame: bool,
    ) -> Result<wgpu_cue::Rendered> {
        match &mut self.inner {
            Some(inner) => TextureSource::render(inner, context, needs_frame),
            None => Ok(wgpu_cue::Rendered::Pending),
        }
    }
    fn supports_transfer(&self, transfer: FrameTransfer) -> bool {
        if self.transfer != transfer {
            return false;
        }
        self.inner
            .as_ref()
            .is_none_or(|inner| TextureSource::supports_transfer(inner, transfer))
    }
    fn actual_transfer(&self) -> Option<FrameTransfer> {
        self.inner.as_ref().and_then(TextureSource::actual_transfer)
    }
}

impl Engine for PreparedWeldEngine {
    fn source(&mut self) -> wgpu_cue::Source<'_> {
        wgpu_cue::Source::HostDevice(self)
    }
    fn source_for_transfer(&mut self, transfer: FrameTransfer) -> Result<wgpu_cue::Source<'_>> {
        if self.transfer != transfer {
            return Err(Error::Unsupported(format!(
                "Welding uses {:?}, requested {transfer:?}",
                self.transfer
            )));
        }
        Ok(wgpu_cue::Source::HostDevice(self))
    }
}
