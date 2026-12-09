// SPDX-License-Identifier: MPL-2.0
#[path = "weld_engine.rs"]
mod weld_engine;
use weld_engine::PreparedWeldEngine;
#[path = "compositor.rs"]
mod compositor;
#[path = "page.rs"]
mod page;
use compositor::{Blit, readback_surface, verifies_embedded_page};
use page::{frame_transfer, page_address};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use webcue::*;
use wgpu_cue::{Engine, FrameTransfer, GpuHost, NativeImporter, Presenter, RenderContext};
use wgpu_cue_scry::{WkFrames, WkSurface};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    platform::pump_events::EventLoopExtPumpEvents,
    window::{Window, WindowId},
};

struct RejectNativeImport;
impl NativeImporter for RejectNativeImport {
    fn try_import(
        &mut self,
        _: &RenderContext<'_>,
        _: wgpu_cue::webcue::NativeFrame,
    ) -> Result<wgpu_cue::Imported> {
        Err(Error::Unsupported(
            "this macOS comparison uses Scry snapshots or Weld host-device frames".into(),
        ))
    }
}

/// Owns CEF's asynchronous startup and then presents like any other Engine.
/// The host tick only calls Engine::advance, present_engine, and retire.
struct App {
    choice: String,
    weld_runtime: Option<welding::CefRuntime>,
    window: Option<Arc<Window>>,
    instance: Option<wgpu::Instance>,
    surface: Option<wgpu::Surface<'static>>,
    config: Option<wgpu::SurfaceConfiguration>,
    host: Option<GpuHost>,
    composite: Option<wgpu::Texture>,
    engine: Option<Box<dyn Engine>>,
    presenter: Presenter,
    blit: Option<Blit>,
    importer: RejectNativeImport,
    started: Option<Instant>,
    measure_duration: Option<Duration>,
    max_fps: u32,
    next_frame_at: Option<Instant>,
    measure_output: Option<std::path::PathBuf>,
    last_content_revision: Option<u64>,
    distinct_frames: u64,
    verified_page_frame_samples: u64,
    composited_frames: u64,
    presented_frames: u64,
    surface_timeouts: u64,
    surface_occluded: u64,
    surface_lost: u64,
    output_readback: Option<String>,
    last_readback_attempt: Option<String>,
    last_readback_revision: u64,
    readback_path: Option<std::path::PathBuf>,
    should_exit: bool,
    scope: Scope,
}

impl App {
    fn viewport(&self, size: winit::dpi::PhysicalSize<u32>) -> Viewport {
        Viewport {
            width: size.width.max(1),
            height: size.height.max(1),
            scale: self.window.as_ref().unwrap().scale_factor() as f32,
        }
    }

    fn redraw(&mut self) {
        let now = Instant::now();
        if self.next_frame_at.is_some_and(|deadline| now < deadline) {
            return;
        }
        self.next_frame_at = Some(now + Duration::from_secs_f64(1.0 / f64::from(self.max_fps)));
        let Some(window) = &self.window else { return };
        let size = window.inner_size();
        let scale = window.scale_factor() as f32;
        let viewport = Viewport {
            width: size.width.max(1),
            height: size.height.max(1),
            scale,
        };
        let (
            Some(_window),
            Some(host),
            Some(engine),
            Some(surface),
            Some(config),
            Some(blit),
            Some(composite),
        ) = (
            &self.window,
            &self.host,
            &mut self.engine,
            &self.surface,
            &self.config,
            &self.blit,
            &self.composite,
        )
        else {
            return;
        };
        let frame =
            match self
                .presenter
                .present_engine(host, engine.as_mut(), viewport, &mut self.importer)
            {
                Ok(frame) => frame,
                Err(error) => {
                    eprintln!("Cue presentation failed: {error}");
                    if let Some(engine) = &mut self.engine {
                        let _ = engine.retire();
                    }
                    self.should_exit = true;
                    return;
                }
            };
        if let Some(frame) = &frame {
            if self.last_content_revision != Some(frame.stamp.content_revision) {
                self.last_content_revision = Some(frame.stamp.content_revision);
                self.distinct_frames += 1;
            }
        }
        blit.draw(
            host.device(),
            host.queue(),
            composite,
            frame.as_ref().map(|frame| &frame.view),
        );
        self.composited_frames += 1;
        if frame.as_ref().is_some_and(|frame| {
            frame.stamp.content_revision >= self.last_readback_revision.saturating_add(30)
        }) {
            self.last_readback_revision = frame.as_ref().unwrap().stamp.content_revision;
            match readback_surface(
                host.device(),
                host.queue(),
                composite,
                config.width,
                config.height,
            ) {
                Ok((summary, rgba)) => {
                    self.last_readback_attempt = Some(summary.clone());
                    if verifies_embedded_page(&summary) {
                        self.verified_page_frame_samples += 1;
                        if self.output_readback.is_none() {
                            self.output_readback = Some(summary.clone());
                        }
                        if self.verified_page_frame_samples == 1 {
                            if let Some(path) = &self.readback_path {
                                let mut ppm =
                                    format!("P6\n{} {}\n255\n", config.width, config.height)
                                        .into_bytes();
                                for pixel in rgba.chunks_exact(4) {
                                    ppm.extend_from_slice(&pixel[..3]);
                                }
                                if let Err(error) = std::fs::write(path, ppm) {
                                    self.output_readback = Some(format!(
                                        "{} readback-write-error={error}",
                                        self.output_readback.as_deref().unwrap_or("")
                                    ));
                                }
                            }
                        }
                    }
                }
                Err(error) => self.last_readback_attempt = Some(format!("readback-error={error}")),
            }
        }
        let output = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface_lost += 1;
                surface.configure(host.device(), config);
                return;
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                self.surface_timeouts += 1;
                return;
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                self.surface_occluded += 1;
                return;
            }
            wgpu::CurrentSurfaceTexture::Validation => panic!("window surface validation failed"),
        };
        if config.usage.contains(wgpu::TextureUsages::COPY_DST) {
            let mut encoder =
                host.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("Cue present host-compositor output"),
                    });
            encoder.copy_texture_to_texture(
                composite.as_image_copy(),
                output.texture.as_image_copy(),
                wgpu::Extent3d {
                    width: config.width,
                    height: config.height,
                    depth_or_array_layers: 1,
                },
            );
            host.queue().submit([encoder.finish()]);
        } else {
            blit.draw(
                host.device(),
                host.queue(),
                &output.texture,
                frame.as_ref().map(|frame| &frame.view),
            );
        }
        host.queue().present(output);
        self.presented_frames += 1;
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("Cue same page")
                        .with_inner_size(winit::dpi::LogicalSize::new(900., 620.)),
                )
                .unwrap(),
        );
        window.set_visible(true);
        window.focus_window();
        let size = window.inner_size();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let surface = instance.create_surface(window.clone()).unwrap();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let capabilities = surface.get_capabilities(&adapter);
        let can_copy_to_surface = capabilities.usages.contains(wgpu::TextureUsages::COPY_DST);
        let format = capabilities.formats[0];
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .unwrap();
        config.format = format;
        if can_copy_to_surface {
            config.usage |= wgpu::TextureUsages::COPY_DST;
        }
        eprintln!(
            "Cue output surface usages={:?} copy_dst_present={can_copy_to_surface}",
            capabilities.usages
        );
        surface.configure(&device, &config);
        let composite = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Cue host compositor output"),
            size: wgpu::Extent3d {
                width: config.width,
                height: config.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let transfer = frame_transfer();
        let host = GpuHost::new_with_transfer(device, queue, transfer).unwrap();
        let viewport = Viewport {
            width: size.width.max(1),
            height: size.height.max(1),
            scale: window.scale_factor() as f32,
        };
        let address = page_address();
        let engine: Option<Box<dyn Engine>> = match self.choice.as_str() {
            "scry" => {
                let RawWindowHandle::AppKit(handle) = window.window_handle().unwrap().as_raw()
                else {
                    panic!("AppKit window required")
                };
                // SAFETY: called on winit's main thread; `self.window` keeps this NSView
                // alive and `App`'s `Drop` retires the engine before the window.
                let producer = unsafe {
                    scrying::WkWebViewProducer::new(
                        handle.ns_view.as_ptr(),
                        scrying::WkWebViewProducerConfig::new(
                            dpi::PhysicalSize::new(size.width, size.height),
                            std::path::PathBuf::new(),
                        )
                        .non_persistent(),
                    )
                }
                .unwrap();
                let frames = if transfer == FrameTransfer::CpuOnly {
                    WkFrames::Snapshot
                } else {
                    WkFrames::Native {
                        alpha: Alpha::Premultiplied,
                        encoding: Encoding::Srgb,
                    }
                };
                let mut surface =
                    WkSurface::new_with_transfer(producer, self.scope, viewport, frames, transfer)
                        .unwrap();
                surface
                    .request(
                        RequestId(1),
                        Command::Navigate {
                            address: address.clone(),
                        },
                    )
                    .unwrap();
                if transfer != FrameTransfer::CpuOnly {
                    surface
                        .start_capture_async(&host)
                        .expect("start Scry native capture");
                }
                Some(Box::new(surface) as Box<dyn Engine>)
            }
            "weld" => {
                let runtime = self
                    .weld_runtime
                    .take()
                    .expect("Weld runtime is initialized before the winit event loop");
                let mut surface = welding::CefSurfaceConfig::default();
                surface.initial_url = address;
                surface.initial_size = dpi::PhysicalSize::new(size.width, size.height);
                surface.scale_factor = viewport.scale;
                let producer_config = welding::macos_cef::MacosCefConfig { surface };
                let weld_transfer = match transfer {
                    FrameTransfer::PreferGpu => welding::FrameTransfer::PreferGpu,
                    FrameTransfer::GpuOnly => welding::FrameTransfer::GpuOnly,
                    FrameTransfer::CpuOnly => welding::FrameTransfer::CpuOnly,
                };
                let host_context =
                    welding::HostWgpuContext::new(host.device().clone(), host.queue().clone());
                let profile = welding::macos_cef::MacosCefProducer::prepare_profile_with_transfer(
                    &runtime,
                    &producer_config,
                    Some(&host_context),
                    weld_transfer,
                )
                .unwrap();
                Some(Box::new(PreparedWeldEngine::new(
                    runtime,
                    producer_config,
                    profile,
                    host_context,
                    self.scope,
                    viewport,
                    transfer,
                )) as Box<dyn Engine>)
            }
            _ => panic!("engine must be 'scry' or 'weld'"),
        };
        self.blit = Some(Blit::new(host.device(), format));
        self.composite = Some(composite);
        self.host = Some(host);
        self.engine = engine;
        self.config = Some(config);
        self.surface = Some(surface);
        self.instance = Some(instance);
        self.window = Some(window);
        if self.engine.is_some() {
            self.started = Some(Instant::now());
        }
        eprintln!("Rendering the same page through {}", self.choice);
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                self.should_exit = true;
            }
            WindowEvent::Resized(size) => {
                if let (Some(surface), Some(config), Some(host)) =
                    (&self.surface, &mut self.config, &self.host)
                {
                    config.width = size.width.max(1);
                    config.height = size.height.max(1);
                    surface.configure(host.device(), config);
                    self.composite = Some(host.device().create_texture(&wgpu::TextureDescriptor {
                        label: Some("Cue host compositor output"),
                        size: wgpu::Extent3d {
                            width: config.width,
                            height: config.height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: config.format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::COPY_SRC,
                        view_formats: &[],
                    }));
                    let viewport = self.viewport(size);
                    if let Some(engine) = &mut self.engine {
                        engine.set_viewport(viewport).unwrap();
                    }
                }
            }
            WindowEvent::RedrawRequested => {}
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.finish_measurement();
        if self.should_exit {
            return;
        }
        event_loop.set_control_flow(ControlFlow::Poll);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // The engine borrows the window's native view and the CEF runtime; retire it
        // before field order drops `window` and `weld_runtime`.
        self.engine.take();
    }
}

impl App {
    fn advance_engine(&mut self) {
        let Some(started) = self.started else { return };
        if let Some(engine) = &mut self.engine {
            if let Err(error) = engine.advance(started.elapsed()) {
                eprintln!("Cue engine advance failed: {error}");
                self.should_exit = true;
                return;
            }
            while let Some(event) = engine.poll_event() {
                if let Event::Diagnostic(message) = event.event {
                    eprintln!("Cue: {message}");
                }
            }
        }
    }

    fn finish_measurement(&mut self) {
        if self.should_exit {
            return;
        }
        let (Some(limit), Some(started)) = (self.measure_duration, self.started) else {
            return;
        };
        let elapsed = started.elapsed();
        if elapsed < limit {
            return;
        }
        let seconds = elapsed.as_secs_f64();
        let visible = self.window.as_ref().and_then(|window| window.is_visible());
        let focused = self.window.as_ref().map(|window| window.has_focus());
        let report = format!(
            "Cue measurement engine={} elapsed_seconds={seconds:.3} max_fps={} distinct_source_frames={} fresh_fps={:.2} verified_page_frame_samples={} verified_page_sample_fps={:.2} host_composited_frames={} host_composited_fps={:.2} window_presents={} present_fps={:.2} surface_timeouts={} surface_occluded={} surface_lost={} window_visible={visible:?} window_focused={focused:?} page_readback_verified={} compositor_readback={} last_readback_attempt={}\n",
            self.choice,
            self.max_fps,
            self.distinct_frames,
            self.distinct_frames as f64 / seconds,
            self.verified_page_frame_samples,
            self.verified_page_frame_samples as f64 / seconds,
            self.composited_frames,
            self.composited_frames as f64 / seconds,
            self.presented_frames,
            self.presented_frames as f64 / seconds,
            self.surface_timeouts,
            self.surface_occluded,
            self.surface_lost,
            self.output_readback.is_some(),
            self.output_readback.as_deref().unwrap_or("unavailable"),
            self.last_readback_attempt.as_deref().unwrap_or("none")
        );
        eprint!("{report}");
        if let Some(path) = &self.measure_output {
            let _ = std::fs::write(path, &report);
        }
        self.should_exit = true;
    }
}

pub fn run() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let choice = args.first().cloned().unwrap_or_else(|| "scry".into());
    assert!(
        choice == "scry" || choice == "weld",
        "engine must be 'scry' or 'weld'"
    );
    let max_fps = std::env::var("CUE_MAX_FPS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(60);
    assert!(
        (1..=240).contains(&max_fps),
        "CUE_MAX_FPS must be between 1 and 240"
    );
    let weld_runtime = (choice == "weld").then(weld_engine::initialize_runtime);
    let mut event_loop = EventLoop::new().unwrap();
    let mut app = App {
        choice,
        weld_runtime,
        window: None,
        instance: None,
        surface: None,
        config: None,
        host: None,
        composite: None,
        engine: None,
        presenter: Presenter::default(),
        blit: None,
        importer: RejectNativeImport,
        started: None,
        measure_duration: args
            .get(1)
            .and_then(|value| value.parse::<u64>().ok())
            .or_else(|| {
                std::env::var("CUE_MEASURE_SECONDS")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
            })
            .filter(|seconds| *seconds > 0)
            .map(Duration::from_secs),
        max_fps,
        next_frame_at: Some(Instant::now()),
        measure_output: args.get(2).map(std::path::PathBuf::from),
        last_content_revision: None,
        distinct_frames: 0,
        verified_page_frame_samples: 0,
        composited_frames: 0,
        presented_frames: 0,
        should_exit: false,
        surface_timeouts: 0,
        surface_occluded: 0,
        surface_lost: 0,
        output_readback: None,
        last_readback_attempt: None,
        last_readback_revision: 0,
        readback_path: std::env::var_os("CUE_READBACK_PATH").map(std::path::PathBuf::from),
        scope: Scope {
            owner: 0x435545,
            generation: 1,
        },
    };
    while !app.should_exit {
        let _ = event_loop.pump_app_events(Some(Duration::from_millis(16)), &mut app);
        if app.should_exit {
            break;
        }
        // Engine work and rendering happen between winit dispatches. CEF's
        // macOS pump drains NSApplication events itself and must not run
        // from inside a winit callback.
        app.advance_engine();
        app.redraw();
    }
    if let Some(engine) = &mut app.engine {
        let _ = engine.retire();
    }
}
