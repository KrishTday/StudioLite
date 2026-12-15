use crate::compositor::{shaders, SharedGpuContext};
use crate::ui::KestrelApp;
use anyhow::{anyhow, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible,
    SetWindowDisplayAffinity, GWL_EXSTYLE, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WS_EX_LAYERED,
    WS_EX_TRANSPARENT,
};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::platform::windows::WindowAttributesExtWindows;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Fullscreen, Icon, Theme, Window, WindowAttributes, WindowId, WindowLevel};

pub const MAIN_WINDOW_TITLE: &str = "Kestrel — Lightweight Rust AV1 Studio Recorder";

const EMBEDDED_ICON_PNG: &[u8] = include_bytes!("../../assets/kestrel_icon_64.png");

fn load_app_icon() -> Option<Icon> {
    let img = image::load_from_memory(EMBEDDED_ICON_PNG).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

/// Returns true if an opaque foreground window (e.g., a fullscreen/maximized game or browser)
/// completely covers Kestrel's window so we can pause hidden DX12 swapchain presents & activate
/// Direct-to-NVENC / zero-D3D12 gaming mode automatically (keeps preview live on 2nd monitors!).
fn window_is_fully_occluded(window: &Window) -> bool {
    let Ok(handle) = window.window_handle() else {
        return false;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return false;
    };
    let our_hwnd = HWND(win32.hwnd.get() as *mut _);
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null()
            || fg == our_hwnd
            || !IsWindowVisible(fg).as_bool()
            || IsIconic(fg).as_bool()
        {
            return false;
        }
        let ex_style = GetWindowLongW(fg, GWL_EXSTYLE) as u32;
        if (ex_style & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0)) != 0 {
            return false;
        }
        let mut our_rc = RECT::default();
        let mut fg_rc = RECT::default();
        if GetWindowRect(our_hwnd, &mut our_rc).is_err()
            || GetWindowRect(fg, &mut fg_rc).is_err()
        {
            return false;
        }
        if our_rc.right <= our_rc.left || our_rc.bottom <= our_rc.top {
            return false;
        }
        // 4px tolerance accounts for Windows 11 invisible resize shadow borders on maximized windows
        fg_rc.left <= our_rc.left + 4
            && fg_rc.top <= our_rc.top + 4
            && fg_rc.right >= our_rc.right - 4
            && fg_rc.bottom >= our_rc.bottom - 4
    }
}

/// Sets Windows 10/11 capture exclusion on Preview Projector windows so single-monitor users
/// never experience infinite hall-of-mirrors self-capture recursion while tweaking filters!
fn set_window_capture_excluded(window: &Window, excluded: bool) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(win32.hwnd.get() as *mut _);
    unsafe {
        let affinity = if excluded {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        };
        let _ = SetWindowDisplayAffinity(hwnd, affinity);
    }
}

#[derive(Debug, Clone)]
pub enum ProjectorTarget {
    Windowed,
    Monitor {
        name: String,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
}

#[derive(Debug, Clone)]
pub enum HostEvent {
    /// A new GPU-composited preview frame is ready in VRAM — replay cached UI mesh without re-running egui!
    PreviewFrameReady,
    /// UI widgets/telemetry/status changed — run a full egui layout & tessellation pass.
    UiDirty,
    /// Open (or retarget) the zero-copy DX12 Preview Projector window.
    OpenProjector(ProjectorTarget),
}

/// Lock-free coalescing event notifier so background threads never flood the Win32 message queue.
#[derive(Clone)]
pub struct HostNotifier {
    proxy: EventLoopProxy<HostEvent>,
    preview_pending: Arc<AtomicBool>,
    ui_pending: Arc<AtomicBool>,
}

impl HostNotifier {
    fn new(proxy: EventLoopProxy<HostEvent>) -> Self {
        Self {
            proxy,
            preview_pending: Arc::new(AtomicBool::new(false)),
            ui_pending: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn notify_preview(&self) {
        if !self.preview_pending.swap(true, Ordering::AcqRel) {
            let _ = self.proxy.send_event(HostEvent::PreviewFrameReady);
        }
    }

    pub fn notify_ui_dirty(&self) {
        if !self.ui_pending.swap(true, Ordering::AcqRel) {
            let _ = self.proxy.send_event(HostEvent::UiDirty);
        }
    }

    pub fn open_projector(&self, target: ProjectorTarget) {
        let _ = self.proxy.send_event(HostEvent::OpenProjector(target));
    }
}

/// Dedicated zero-copy DX12 Preview Projector window sharing the main `wgpu::Device` & live `canvas_tex`.
/// Zero CPU copies, zero egui overhead — updates live at 60 FPS even while dragging filter sliders!
struct ProjectorState {
    window_id: WindowId,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
    bind_group: Option<(u64, wgpu::BindGroup)>,
    canvas_dims: (u32, u32),
    last_scale: [f32; 4],
    is_fullscreen: bool,
    always_on_top: bool,
    exclude_from_capture: bool,
    dirty: bool,
    redraw_in_flight: bool,
    redraw_requested_at: Option<Instant>,
    last_click_at: Option<Instant>,
    last_present: Instant,
    // Keep window LAST so `surface` drops before `window`!
    window: Arc<Window>,
}

impl ProjectorState {
    fn update_title(&self) {
        let pin = if self.always_on_top { " • On Top" } else { "" };
        let cap = if self.exclude_from_capture {
            " • Hidden from Capture"
        } else {
            ""
        };
        let mode = if self.is_fullscreen {
            "Fullscreen"
        } else {
            "Windowed"
        };
        self.window.set_title(&format!(
            "Kestrel — Preview Projector ({mode}{pin}{cap})  [Esc: Close • F11: Fullscreen • T: On Top • H: Hide from Capture]"
        ));
    }
}

/// Owns the DX12 surface, shared GPU device, and egui renderer.
/// Drop order is strictly enforced: renderer -> surface -> queue -> device -> adapter -> instance -> window.
struct GpuSurfaceState {
    renderer: Arc<egui::mutex::RwLock<egui_wgpu::Renderer>>,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    queue: wgpu::Queue,
    device: wgpu::Device,
    adapter: wgpu::Adapter,
    instance: wgpu::Instance,
    window: Arc<Window>,
}

impl Drop for GpuSurfaceState {
    fn drop(&mut self) {
        self.device.poll(wgpu::Maintain::Wait);
    }
}

/// Custom zero-spin DX12 window host for Kestrel:
/// - Never enters `ControlFlow::Poll` (fixes eframe 0.31's 100%-core busy spin on mouse/repaint events).
/// - Coalesces 500–8000 Hz gaming-mouse `CursorMoved` events in O(1) and caps hover UI passes at 30 Hz (60 Hz while dragging).
/// - Replays cached `egui_wgpu` GPU meshes at full 60 FPS when only the live video preview updates (0 egui CPU work!).
struct KestrelHost {
    app: Option<KestrelApp>,
    gpu: Option<GpuSurfaceState>,
    projector: Option<ProjectorState>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    notifier: HostNotifier,
    app_icon: Option<Icon>,

    cached_primitives: Vec<egui::ClippedPrimitive>,
    cached_screen_desc: egui_wgpu::ScreenDescriptor,

    ui_dirty: bool,
    hover_dirty: bool,
    preview_dirty: bool,
    pending_cursor_event: Option<WindowEvent>,
    pressed_buttons: u8,
    is_minimized: bool,
    is_occluded: bool,
    is_focused: bool,
    redraw_in_flight: bool,
    redraw_requested_at: Option<Instant>,
    last_telemetry_seq: u64,

    last_ui_draw: Instant,
    last_present: Instant,
    last_telemetry_tick: Instant,
    last_occlusion_check: Instant,
    egui_repaint_at: Option<Instant>,
    init_error: Option<anyhow::Error>,
}

impl KestrelHost {
    fn new(notifier: HostNotifier) -> Self {
        let now = Instant::now();
        Self {
            app: None,
            gpu: None,
            projector: None,
            egui_ctx: egui::Context::default(),
            egui_state: None,
            notifier,
            app_icon: load_app_icon(),
            cached_primitives: Vec::new(),
            cached_screen_desc: egui_wgpu::ScreenDescriptor {
                size_in_pixels: [1, 1],
                pixels_per_point: 1.0,
            },
            ui_dirty: true,
            hover_dirty: false,
            preview_dirty: false,
            pending_cursor_event: None,
            pressed_buttons: 0,
            is_minimized: false,
            is_occluded: false,
            is_focused: true,
            redraw_in_flight: false,
            redraw_requested_at: None,
            last_telemetry_seq: 0,
            last_ui_draw: now - Duration::from_secs(1),
            last_present: now - Duration::from_secs(1),
            last_telemetry_tick: now,
            last_occlusion_check: now,
            egui_repaint_at: None,
            init_error: None,
        }
    }

    fn init_window_and_gpu(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let app_icon = self.app_icon.clone();
        let attrs = WindowAttributes::default()
            .with_title(MAIN_WINDOW_TITLE)
            .with_inner_size(LogicalSize::new(1280.0_f64, 780.0_f64))
            .with_min_inner_size(LogicalSize::new(960.0_f64, 620.0_f64))
            .with_theme(Some(Theme::Dark))
            .with_window_icon(app_icon.clone())
            .with_taskbar_icon(app_icon);

        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .map_err(|e| anyhow!("Failed to create Kestrel window: {e}"))?,
        );

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            // Force DX12 on Windows to avoid NVIDIA Vulkan VSync CPU busy-spinning
            // and share one single GPU device with the compositor.
            backends: wgpu::Backends::DX12,
            ..Default::default()
        });

        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| anyhow!("Failed to create DX12 surface: {e}"))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or_else(|| anyhow!("No compatible DX12 GPU adapter found"))?;

        let info = adapter.get_info();
        let adapter_name = format!("{} ({:?})", info.name, info.backend);

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("kestrel-shared-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
            },
            None,
        ))
        .map_err(|e| anyhow!("Failed to create DX12 device: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
        let surface_format = egui_wgpu::preferred_framebuffer_format(&caps.formats)
            .map_err(|e| anyhow!("No compatible swapchain format: {e}"))?;
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            caps.present_modes
                .first()
                .copied()
                .unwrap_or(wgpu::PresentMode::Fifo)
        };

        let size = window.inner_size();
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &surface_config);

        let renderer = Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
            &device,
            surface_format,
            None,
            1,
            false,
        )));

        let max_tex_side = device.limits().max_texture_dimension_2d as usize;
        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &*window,
            Some(window.scale_factor() as f32),
            Some(Theme::Dark),
            Some(max_tex_side),
        );

        let shared_gpu = SharedGpuContext {
            adapter_name,
            device: device.clone(),
            queue: queue.clone(),
            renderer: renderer.clone(),
        };

        let app = KestrelApp::new(&self.egui_ctx, shared_gpu, self.notifier.clone());

        self.gpu = Some(GpuSurfaceState {
            renderer,
            surface,
            surface_config,
            queue,
            device,
            adapter,
            instance,
            window,
        });
        self.egui_state = Some(egui_state);
        self.app = Some(app);
        self.ui_dirty = true;
        self.cached_primitives.clear();
        Ok(())
    }

    fn flush_pending_cursor(&mut self) {
        if let Some(ev) = self.pending_cursor_event.take() {
            if let (Some(ref mut egui_state), Some(ref gpu)) = (&mut self.egui_state, &self.gpu) {
                let _ = egui_state.on_window_event(&gpu.window, &ev);
            }
        }
    }

    fn sync_ui_visibility(&self) {
        let visible = !self.is_minimized && !self.is_occluded;
        if let Some(ref app) = self.app {
            app.runtime().ui_visible.store(visible, Ordering::Relaxed);
        }
    }

    fn telemetry_interval(&self) -> Duration {
        let Some(ref app) = self.app else {
            return Duration::from_millis(500);
        };
        let rt = app.runtime();
        let active = app.is_encoder_active() || rt.has_audible_signal.load(Ordering::Relaxed);
        if !self.is_focused {
            // Unfocused background window (e.g. behind a game/browser): light 4 Hz active / 0.5 Hz idle
            if active {
                Duration::from_millis(250)
            } else {
                Duration::from_millis(2000)
            }
        } else if active {
            Duration::from_millis(100) // 10 Hz smooth VU meters & recording clock when focused
        } else {
            Duration::from_millis(500) // 2 Hz idle FPS readout when focused
        }
    }

    fn open_projector(&mut self, event_loop: &ActiveEventLoop, target: ProjectorTarget) {
        // Close any existing projector cleanly before opening a new target
        self.close_projector();

        let Some(ref gpu) = self.gpu else {
            return;
        };

        let app_icon = self.app_icon.clone();
        let (attrs, is_fullscreen, mon_target) = match target {
            ProjectorTarget::Windowed => (
                WindowAttributes::default()
                    .with_title("Kestrel — Preview Projector (Windowed)")
                    .with_inner_size(LogicalSize::new(960.0_f64, 540.0_f64))
                    .with_min_inner_size(LogicalSize::new(320.0_f64, 180.0_f64))
                    .with_theme(Some(Theme::Dark))
                    .with_window_icon(app_icon.clone())
                    .with_taskbar_icon(app_icon),
                false,
                None,
            ),
            ProjectorTarget::Monitor {
                name,
                x,
                y,
                width,
                height,
            } => {
                // Match exact winit MonitorHandle by (x, y) so Borderless Fullscreen is cleanly tracked!
                let mon_handle = event_loop.available_monitors().find(|m| {
                    let pos = m.position();
                    pos.x == x && pos.y == y
                });
                let mut a = WindowAttributes::default()
                    .with_title(format!("Kestrel — Preview Projector ({})", name))
                    .with_decorations(false)
                    .with_position(PhysicalPosition::new(x, y))
                    .with_inner_size(PhysicalSize::new(
                        width.max(320) as u32,
                        height.max(240) as u32,
                    ))
                    .with_theme(Some(Theme::Dark))
                    .with_window_icon(app_icon.clone())
                    .with_taskbar_icon(app_icon);
                if let Some(mh) = mon_handle {
                    a = a.with_fullscreen(Some(Fullscreen::Borderless(Some(mh))));
                }
                (a, true, Some((x, y, width, height)))
            }
        };

        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                log::warn!("Failed to create Preview Projector window: {e}");
                return;
            }
        };

        if let Some((x, y, w, h)) = mon_target {
            if window.fullscreen().is_none() {
                window.set_outer_position(PhysicalPosition::new(x, y));
                let _ = window
                    .request_inner_size(PhysicalSize::new(w.max(320) as u32, h.max(240) as u32));
            }
        }

        // Match OBS Studio default (`WDA_NONE`): keeps maximized & fullscreen projectors live at 60 FPS
        // on single-monitor setups (press `H` anytime in the projector to toggle Hide-from-Capture).
        set_window_capture_excluded(&window, false);

        let surface = match gpu.instance.create_surface(window.clone()) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("Failed to create Preview Projector DX12 surface: {e}");
                return;
            }
        };

        let caps = surface.get_capabilities(&gpu.adapter);
        let surface_format = if caps.formats.contains(&wgpu::TextureFormat::Bgra8UnormSrgb) {
            wgpu::TextureFormat::Bgra8UnormSrgb
        } else {
            gpu.surface_config.format
        };
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            caps.present_modes
                .first()
                .copied()
                .unwrap_or(wgpu::PresentMode::Fifo)
        };

        let size = window.inner_size();
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&gpu.device, &surface_config);

        let shader = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("projector-blit-shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::PROJECTOR_BLIT_WGSL.into()),
        });
        let bgl = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("projector-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pl = gpu.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("projector-pl"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let pipeline = gpu.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("projector-blit-pipeline"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("projector-linear-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let init_scale: [f32; 4] = [1.0, 1.0, 0.0, 0.0];
        let uniform_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("projector-uniforms"),
            size: std::mem::size_of::<[f32; 4]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        uniform_buf
            .slice(..)
            .get_mapped_range_mut()
            .copy_from_slice(bytemuck::bytes_of(&init_scale));
        uniform_buf.unmap();

        let window_id = window.id();
        let mut proj = ProjectorState {
            window_id,
            surface,
            surface_config,
            pipeline,
            bgl,
            sampler,
            uniform_buf,
            bind_group: None,
            canvas_dims: (1920, 1080),
            last_scale: init_scale,
            is_fullscreen,
            always_on_top: false,
            exclude_from_capture: false,
            dirty: true,
            redraw_in_flight: false,
            redraw_requested_at: None,
            last_click_at: None,
            last_present: Instant::now() - Duration::from_secs(1),
            window,
        };
        proj.update_title();
        proj.redraw_in_flight = true;
        proj.redraw_requested_at = Some(Instant::now());
        proj.window.request_redraw();
        self.projector = Some(proj);

        if let Some(ref app) = self.app {
            app.runtime().projector_open.store(true, Ordering::Relaxed);
            app.runtime().set_status(
                "Preview Projector open (Esc: Close • F11: Fullscreen • T: On Top • H: Hide from Capture)",
                false,
            );
        }
    }

    fn close_projector(&mut self) {
        if self.projector.is_some() {
            if let Some(ref gpu) = self.gpu {
                gpu.device.poll(wgpu::Maintain::Wait);
            }
            self.projector = None;
            if let Some(ref app) = self.app {
                app.runtime().projector_open.store(false, Ordering::Relaxed);
            }
        }
    }

    fn toggle_projector_fullscreen(&mut self) {
        let (Some(ref gpu), Some(ref mut proj)) = (&self.gpu, &mut self.projector) else {
            return;
        };
        // Wait for prior DX12 swapchain work to retire BEFORE changing HWND style / fullscreen mode!
        gpu.device.poll(wgpu::Maintain::Wait);

        proj.is_fullscreen = !proj.is_fullscreen;
        if proj.is_fullscreen {
            proj.window
                .set_fullscreen(Some(Fullscreen::Borderless(None)));
        } else {
            proj.window.set_fullscreen(None);
            proj.window.set_decorations(true);
            let _ = proj
                .window
                .request_inner_size(LogicalSize::new(960.0_f64, 540.0_f64));
        }
        // Re-apply DWM capture affinity after HWND style change (Windows can reset it on fullscreen toggle)
        set_window_capture_excluded(&proj.window, proj.exclude_from_capture);

        let sz = proj.window.inner_size();
        if sz.width > 0 && sz.height > 0 {
            proj.surface_config.width = sz.width;
            proj.surface_config.height = sz.height;
            proj.surface.configure(&gpu.device, &proj.surface_config);
        }
        proj.update_title();
        proj.redraw_in_flight = false;
        proj.redraw_requested_at = None;
        proj.dirty = true;
        proj.window.request_redraw();
    }

    fn render_projector(&mut self) {
        let (Some(ref gpu), Some(ref app), Some(ref mut proj)) =
            (&self.gpu, &self.app, &mut self.projector)
        else {
            return;
        };
        if proj.window.is_minimized().unwrap_or(false) {
            return;
        }

        // Keep DX12 swapchain strictly synced with live window size (prevents fullscreen ResizeBuffers freeze!)
        let cur_sz = proj.window.inner_size();
        if cur_sz.width == 0 || cur_sz.height == 0 {
            return;
        }
        if cur_sz.width != proj.surface_config.width || cur_sz.height != proj.surface_config.height
        {
            gpu.device.poll(wgpu::Maintain::Wait);
            proj.surface_config.width = cur_sz.width;
            proj.surface_config.height = cur_sz.height;
            proj.surface.configure(&gpu.device, &proj.surface_config);
        }

        // Refresh bind group whenever compositor creates or resizes `canvas_tex`
        {
            let guard = app.runtime().projector_canvas_view.read();
            if let Some((gen_id, ref view, cw, ch)) = *guard {
                let needs_bg = proj
                    .bind_group
                    .as_ref()
                    .map(|(g, _)| *g != gen_id)
                    .unwrap_or(true);
                if needs_bg {
                    let bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("projector-bg"),
                        layout: &proj.bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::Sampler(&proj.sampler),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: proj.uniform_buf.as_entire_binding(),
                            },
                        ],
                    });
                    proj.bind_group = Some((gen_id, bg));
                    proj.canvas_dims = (cw.max(1), ch.max(1));
                }
            }
        }

        let Some((_, ref bg)) = proj.bind_group else {
            return;
        };

        let win_aspect =
            (proj.surface_config.width as f32) / (proj.surface_config.height.max(1) as f32);
        let canvas_aspect = (proj.canvas_dims.0 as f32) / (proj.canvas_dims.1.max(1) as f32);
        let scale = if win_aspect > canvas_aspect {
            [canvas_aspect / win_aspect, 1.0, 0.0, 0.0]
        } else {
            [1.0, win_aspect / canvas_aspect, 0.0, 0.0]
        };
        if scale != proj.last_scale {
            gpu.queue
                .write_buffer(&proj.uniform_buf, 0, bytemuck::bytes_of(&scale));
            proj.last_scale = scale;
        }

        let output_frame = match proj.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                let sz = proj.window.inner_size();
                if sz.width > 0 && sz.height > 0 {
                    gpu.device.poll(wgpu::Maintain::Wait);
                    proj.surface_config.width = sz.width;
                    proj.surface_config.height = sz.height;
                    proj.surface.configure(&gpu.device, &proj.surface_config);
                }
                proj.dirty = true;
                return;
            }
            Err(e) => {
                log::warn!("Projector swapchain acquire warning: {e:?}");
                proj.dirty = true;
                return;
            }
        };

        // When canvas aspect fills 100% of the projector (e.g. 16:9 canvas on 16:9 4K fullscreen),
        // skip LoadOp::Clear to save 33 MB/frame (2.0 GB/s at 4K60) of ROP clear bandwidth!
        let covers_full = (scale[0] - 1.0).abs() < 1e-4 && (scale[1] - 1.0).abs() < 1e-4;
        let load_op = if covers_full {
            wgpu::LoadOp::Load
        } else {
            wgpu::LoadOp::Clear(wgpu::Color::BLACK)
        };

        let view = output_frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kestrel-projector-encoder"),
            });
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kestrel-projector-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: load_op,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rpass.set_pipeline(&proj.pipeline);
            rpass.set_bind_group(0, bg, &[]);
            rpass.draw(0..6, 0..1);
        }
        gpu.queue.submit(std::iter::once(encoder.finish()));
        output_frame.present();

        proj.dirty = false;
        proj.last_present = Instant::now();
    }

    fn shutdown(&mut self) {
        // Strict teardown order:
        // 1. Close Projector window & drop its DX12 surface FIRST while device is still alive.
        // 2. Drop KestrelApp -> saves config, stops hotkeys, joins engine thread (drains GpuCompositor DX12 caches/fences).
        // 3. Drop cached meshes & egui state.
        // 4. Drop GpuSurfaceState -> waits for GPU idle, drops Renderer -> Surface -> Queue -> Device -> Adapter -> Instance -> Window.
        self.close_projector();
        self.app = None;
        self.cached_primitives.clear();
        self.egui_state = None;
        self.gpu = None;
    }

    fn render_frame(&mut self) {
        if self.is_minimized || self.is_occluded {
            return;
        }
        let Some(ref mut gpu) = self.gpu else {
            return;
        };
        if gpu.surface_config.width == 0
            || gpu.surface_config.height == 0
            || gpu.window.is_minimized().unwrap_or(false)
        {
            return;
        }

        // Acquire the swapchain frame BEFORE running egui so a transient Outdated/Lost error
        // never drops input events or font-atlas textures_delta updates.
        let output_frame = match gpu.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                let size = gpu.window.inner_size();
                if size.width > 0 && size.height > 0 {
                    gpu.surface_config.width = size.width;
                    gpu.surface_config.height = size.height;
                    gpu.surface.configure(&gpu.device, &gpu.surface_config);
                    self.cached_primitives.clear();
                    self.ui_dirty = true;
                }
                return;
            }
            Err(wgpu::SurfaceError::Timeout) => return,
            Err(wgpu::SurfaceError::OutOfMemory) => {
                log::error!("DX12 swapchain OutOfMemory");
                return;
            }
            Err(e) => {
                log::warn!("DX12 swapchain acquire warning: {e:?}");
                return;
            }
        };

        let clear_color = wgpu::Color {
            r: 13.0 / 255.0,
            g: 15.0 / 255.0,
            b: 20.0 / 255.0,
            a: 1.0,
        };

        let now = Instant::now();
        let need_full_ui = self.ui_dirty || self.cached_primitives.is_empty();

        if need_full_ui {
            // Flush the single latest coalesced cursor position right before taking egui input.
            self.flush_pending_cursor();

            let (Some(ref mut gpu), Some(ref mut egui_state), Some(ref mut app)) =
                (&mut self.gpu, &mut self.egui_state, &mut self.app)
            else {
                return;
            };

            let raw_input = egui_state.take_egui_input(&gpu.window);
            let full_output = self.egui_ctx.run(raw_input, |ctx| {
                app.update(ctx);
            });
            egui_state.handle_platform_output(&gpu.window, full_output.platform_output);

            let clipped_primitives = self
                .egui_ctx
                .tessellate(full_output.shapes, full_output.pixels_per_point);
            let screen_desc = egui_wgpu::ScreenDescriptor {
                size_in_pixels: [gpu.surface_config.width, gpu.surface_config.height],
                pixels_per_point: full_output.pixels_per_point,
            };

            let surface_view = output_frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());

            {
                let mut renderer = gpu.renderer.write();
                for (id, image_delta) in &full_output.textures_delta.set {
                    renderer.update_texture(&gpu.device, &gpu.queue, *id, image_delta);
                }

                let mut encoder =
                    gpu.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("kestrel-ui-encoder"),
                        });

                let extra_cmds = renderer.update_buffers(
                    &gpu.device,
                    &gpu.queue,
                    &mut encoder,
                    &clipped_primitives,
                    &screen_desc,
                );

                {
                    let rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("kestrel-ui-pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &surface_view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(clear_color),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                    });
                    renderer.render(
                        &mut rpass.forget_lifetime(),
                        &clipped_primitives,
                        &screen_desc,
                    );
                }

                gpu.queue
                    .submit(extra_cmds.into_iter().chain(std::iter::once(encoder.finish())));

                for id in &full_output.textures_delta.free {
                    renderer.free_texture(id);
                }
            }

            output_frame.present();

            self.cached_primitives = clipped_primitives;
            self.cached_screen_desc = screen_desc;
            self.ui_dirty = false;
            self.hover_dirty = false;
            self.preview_dirty = false;
            self.last_ui_draw = now;
            self.last_present = now;

            // Honor egui's internal animation/tooltip/blink timers (clamped >= 16ms + 5ms timer cushion)
            self.egui_repaint_at = full_output
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .and_then(|vo| {
                    if vo.repaint_delay < Duration::from_secs(60) {
                        let wait = vo
                            .repaint_delay
                            .saturating_add(Duration::from_millis(5))
                            .max(Duration::from_millis(16));
                        now.checked_add(wait)
                    } else {
                        None
                    }
                });
        } else {
            // ZERO-CPU PREVIEW-ONLY REPLAY:
            // The live preview texture in VRAM was updated by kestrel-engine.
            // Replay the cached egui GPU meshes in one render pass with ZERO egui CPU work!
            let Some(ref gpu) = self.gpu else {
                return;
            };
            let surface_view = output_frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());

            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kestrel-preview-replay-encoder"),
                });
            {
                let renderer = gpu.renderer.read();
                let rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("kestrel-preview-replay-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &surface_view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(clear_color),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                renderer.render(
                    &mut rpass.forget_lifetime(),
                    &self.cached_primitives,
                    &self.cached_screen_desc,
                );
            }

            gpu.queue.submit(std::iter::once(encoder.finish()));
            output_frame.present();

            self.preview_dirty = false;
            self.last_present = now;
        }
    }
}

impl Drop for KestrelHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl ApplicationHandler<HostEvent> for KestrelHost {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        if let Err(e) = self.init_window_and_gpu(event_loop) {
            log::error!("Kestrel host initialization failed: {e:#}");
            self.init_error = Some(e);
            event_loop.exit();
            return;
        }
        if let Some(ref gpu) = self.gpu {
            self.redraw_in_flight = true;
            gpu.window.request_redraw();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: HostEvent) {
        match event {
            HostEvent::PreviewFrameReady => {
                self.notifier.preview_pending.store(false, Ordering::Release);
                if !self.is_minimized && !self.is_occluded {
                    self.preview_dirty = true;
                }
                if let Some(ref mut proj) = self.projector {
                    proj.dirty = true;
                }
            }
            HostEvent::UiDirty => {
                self.notifier.ui_pending.store(false, Ordering::Release);
                if !self.is_minimized && !self.is_occluded {
                    self.ui_dirty = true;
                }
            }
            HostEvent::OpenProjector(target) => {
                self.open_projector(event_loop, target);
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // Route Preview Projector window events independently so closing/toggling it never closes Kestrel!
        if self
            .projector
            .as_ref()
            .is_some_and(|p| p.window_id == window_id)
        {
            match event {
                WindowEvent::CloseRequested => {
                    self.close_projector();
                }
                WindowEvent::Resized(size) => {
                    if let (Some(ref gpu), Some(ref mut proj)) = (&self.gpu, &mut self.projector) {
                        if size.width > 0 && size.height > 0 {
                            gpu.device.poll(wgpu::Maintain::Wait);
                            proj.surface_config.width = size.width;
                            proj.surface_config.height = size.height;
                            proj.surface.configure(&gpu.device, &proj.surface_config);
                            proj.dirty = true;
                            proj.redraw_in_flight = true;
                            proj.redraw_requested_at = Some(Instant::now());
                            proj.window.request_redraw();
                        }
                    }
                }
                WindowEvent::Occluded(false) => {
                    if let Some(ref mut proj) = self.projector {
                        proj.redraw_in_flight = false;
                        proj.redraw_requested_at = None;
                        proj.dirty = true;
                        proj.window.request_redraw();
                    }
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    if let (Some(ref gpu), Some(ref mut proj)) = (&self.gpu, &mut self.projector) {
                        let size = proj.window.inner_size();
                        if size.width > 0 && size.height > 0 {
                            gpu.device.poll(wgpu::Maintain::Wait);
                            proj.surface_config.width = size.width;
                            proj.surface_config.height = size.height;
                            proj.surface.configure(&gpu.device, &proj.surface_config);
                            proj.redraw_in_flight = false;
                            proj.redraw_requested_at = None;
                            proj.dirty = true;
                        }
                    }
                }
                WindowEvent::RedrawRequested => {
                    if let Some(ref mut proj) = self.projector {
                        proj.redraw_in_flight = false;
                        proj.redraw_requested_at = None;
                    }
                    self.render_projector();
                }
                WindowEvent::KeyboardInput { event: key_ev, .. }
                    if key_ev.state == ElementState::Pressed =>
                {
                    match key_ev.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.close_projector();
                        }
                        Key::Named(NamedKey::F11) => {
                            self.toggle_projector_fullscreen();
                        }
                        Key::Character(ref ch) if ch.eq_ignore_ascii_case("t") => {
                            if let Some(ref mut proj) = self.projector {
                                proj.always_on_top = !proj.always_on_top;
                                proj.window.set_window_level(if proj.always_on_top {
                                    WindowLevel::AlwaysOnTop
                                } else {
                                    WindowLevel::Normal
                                });
                                proj.update_title();
                            }
                        }
                        Key::Character(ref ch) if ch.eq_ignore_ascii_case("h") => {
                            if let Some(ref mut proj) = self.projector {
                                proj.exclude_from_capture = !proj.exclude_from_capture;
                                set_window_capture_excluded(
                                    &proj.window,
                                    proj.exclude_from_capture,
                                );
                                proj.update_title();
                                proj.dirty = true;
                            }
                        }
                        _ => {}
                    }
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                    ..
                } => {
                    let is_dbl = if let Some(ref mut proj) = self.projector {
                        let now = Instant::now();
                        let d = proj
                            .last_click_at
                            .is_some_and(|t| now.duration_since(t) <= Duration::from_millis(350));
                        proj.last_click_at = if d { None } else { Some(now) };
                        d
                    } else {
                        false
                    };
                    if is_dbl {
                        self.toggle_projector_fullscreen();
                    }
                }
                _ => {}
            }
            return;
        }

        match event {
            WindowEvent::CloseRequested => {
                // Watchdog ensures a hung OS audio/WGC/DX12 teardown call can NEVER leave a
                // windowless zombie holding the single-instance mutex and blocking future launches!
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(6));
                    std::process::exit(0);
                });
                self.shutdown();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                self.flush_pending_cursor();
                let mut vis_changed = false;
                if let (Some(ref mut egui_state), Some(ref mut gpu)) =
                    (&mut self.egui_state, &mut self.gpu)
                {
                    let _ = egui_state.on_window_event(&gpu.window, &event);
                    if size.width == 0 || size.height == 0 {
                        self.is_minimized = true;
                        vis_changed = true;
                    } else {
                        self.is_minimized = false;
                        self.is_occluded = false;
                        vis_changed = true;
                        if gpu.surface_config.width != size.width
                            || gpu.surface_config.height != size.height
                        {
                            gpu.device.poll(wgpu::Maintain::Wait);
                            gpu.surface_config.width = size.width;
                            gpu.surface_config.height = size.height;
                            gpu.surface.configure(&gpu.device, &gpu.surface_config);
                            self.cached_primitives.clear();
                        }
                        self.ui_dirty = true;
                    }
                }
                if vis_changed {
                    self.sync_ui_visibility();
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.flush_pending_cursor();
                if let (Some(ref mut egui_state), Some(ref mut gpu)) =
                    (&mut self.egui_state, &mut self.gpu)
                {
                    let _ = egui_state.on_window_event(&gpu.window, &event);
                    let size = gpu.window.inner_size();
                    if size.width > 0 && size.height > 0 {
                        gpu.device.poll(wgpu::Maintain::Wait);
                        gpu.surface_config.width = size.width;
                        gpu.surface_config.height = size.height;
                        gpu.surface.configure(&gpu.device, &gpu.surface_config);
                        self.cached_primitives.clear();
                        self.ui_dirty = true;
                    }
                }
            }
            WindowEvent::CursorMoved { .. } => {
                // Coalesce high-polling-rate mouse moves (500–8000 Hz) in O(1):
                // keep only the latest position and redraw UI at <= 30 Hz hover / 60 Hz drag.
                self.pending_cursor_event = Some(event);
                self.hover_dirty = true;
            }
            WindowEvent::CursorLeft { .. } => {
                self.pending_cursor_event = None;
                if let (Some(ref mut egui_state), Some(ref gpu)) = (&mut self.egui_state, &self.gpu)
                {
                    let _ = egui_state.on_window_event(&gpu.window, &event);
                }
                self.ui_dirty = true;
            }
            WindowEvent::MouseInput { state, .. } => {
                self.flush_pending_cursor();
                match state {
                    ElementState::Pressed => {
                        self.pressed_buttons = self.pressed_buttons.saturating_add(1);
                    }
                    ElementState::Released => {
                        self.pressed_buttons = self.pressed_buttons.saturating_sub(1);
                    }
                }
                if let (Some(ref mut egui_state), Some(ref gpu)) = (&mut self.egui_state, &self.gpu)
                {
                    let _ = egui_state.on_window_event(&gpu.window, &event);
                }
                self.ui_dirty = true;
            }
            WindowEvent::MouseWheel { .. } => {
                self.flush_pending_cursor();
                if let (Some(ref mut egui_state), Some(ref gpu)) = (&mut self.egui_state, &self.gpu)
                {
                    let _ = egui_state.on_window_event(&gpu.window, &event);
                }
                self.ui_dirty = true;
            }
            WindowEvent::Focused(focused) => {
                self.is_focused = focused;
                if !focused {
                    self.pressed_buttons = 0;
                    if let Some(ref gpu) = self.gpu {
                        self.is_occluded = window_is_fully_occluded(&gpu.window);
                        self.last_occlusion_check = Instant::now();
                    }
                } else {
                    self.is_occluded = false;
                    self.preview_dirty = true;
                }
                self.sync_ui_visibility();
                if let (Some(ref mut egui_state), Some(ref gpu)) = (&mut self.egui_state, &self.gpu)
                {
                    let _ = egui_state.on_window_event(&gpu.window, &event);
                }
                if !self.is_occluded {
                    self.ui_dirty = true;
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw_in_flight = false;
                self.redraw_requested_at = None;
                self.render_frame();
            }
            other => {
                if let (Some(ref mut egui_state), Some(ref gpu)) = (&mut self.egui_state, &self.gpu)
                {
                    let resp = egui_state.on_window_event(&gpu.window, &other);
                    if resp.repaint {
                        self.ui_dirty = true;
                    }
                }
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_none() || self.app.is_none() {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }

        let now = Instant::now();
        let target_fps = self.app.as_ref().map(|a| a.target_fps()).unwrap_or(60).max(1);
        let mut next_deadline: Option<Instant> = None;
        let mut add_deadline = |t: Instant| {
            next_deadline = Some(match next_deadline {
                Some(cur) => cur.min(t),
                None => t,
            });
        };

        // Drive Preview Projector at full live FPS even when the main Kestrel window is minimized/occluded!
        // Includes a 120ms watchdog so style/fullscreen transitions can NEVER strand `redraw_in_flight`.
        if let Some(ref mut proj) = self.projector {
            if proj.redraw_in_flight
                && proj
                    .redraw_requested_at
                    .is_some_and(|t| now.duration_since(t) > Duration::from_millis(120))
            {
                proj.redraw_in_flight = false;
                proj.redraw_requested_at = None;
                proj.dirty = true;
            }
            if proj.dirty && !proj.redraw_in_flight {
                let min_gap = Duration::from_secs_f64(0.75 / (target_fps as f64));
                let next_proj = proj.last_present + min_gap;
                if now >= next_proj {
                    proj.redraw_in_flight = true;
                    proj.redraw_requested_at = Some(now);
                    proj.window.request_redraw();
                } else {
                    add_deadline(next_proj);
                }
            } else if proj.redraw_in_flight {
                add_deadline(now + Duration::from_millis(125));
            }
        }

        if self.is_minimized {
            match next_deadline {
                Some(t) if t > now => event_loop.set_control_flow(ControlFlow::WaitUntil(t)),
                _ => event_loop.set_control_flow(ControlFlow::Wait),
            }
            return;
        }

        // When unfocused (e.g. behind a fullscreen/maximized game), check occlusion every 500ms.
        // While fully occluded, skip all main DX12 swapchain presents & egui passes (0% UI GPU/CPU!).
        if !self.is_focused {
            let check_interval = Duration::from_millis(500);
            if now.duration_since(self.last_occlusion_check) >= check_interval {
                self.last_occlusion_check = now;
                if let Some(ref gpu) = self.gpu {
                    let occluded = window_is_fully_occluded(&gpu.window);
                    if occluded != self.is_occluded {
                        self.is_occluded = occluded;
                        self.sync_ui_visibility();
                        if !occluded {
                            self.ui_dirty = true;
                            self.preview_dirty = true;
                        }
                    }
                }
            }
            if self.is_occluded {
                add_deadline(self.last_occlusion_check + check_interval);
                match next_deadline {
                    Some(t) if t > now => event_loop.set_control_flow(ControlFlow::WaitUntil(t)),
                    _ => event_loop.set_control_flow(ControlFlow::Wait),
                }
                return;
            }
            add_deadline(self.last_occlusion_check + check_interval);
        }

        // 1. Periodic telemetry / VU meter refresh (skips DX12 presents completely when idle & unchanged!)
        let telemetry_interval = self.telemetry_interval();
        let next_telemetry = self.last_telemetry_tick + telemetry_interval;
        if now >= next_telemetry {
            let (is_active, cur_tel_seq) = self
                .app
                .as_ref()
                .map(|a| {
                    let rt = a.runtime();
                    let active =
                        a.is_encoder_active() || rt.has_audible_signal.load(Ordering::Relaxed);
                    (active, rt.telemetry_seq.load(Ordering::Relaxed))
                })
                .unwrap_or((false, 0));
            if is_active || cur_tel_seq != self.last_telemetry_seq {
                self.ui_dirty = true;
                self.last_telemetry_seq = cur_tel_seq;
            }
            self.last_telemetry_tick = now;
            add_deadline(now + telemetry_interval);
        } else {
            add_deadline(next_telemetry);
        }

        // 2. Pending egui animation / popup / caret-blink timer
        if let Some(at) = self.egui_repaint_at {
            if now >= at {
                self.ui_dirty = true;
                self.egui_repaint_at = None;
            } else {
                add_deadline(at);
            }
        }

        // 3. Coalesced mouse hover / drag UI refresh
        if self.hover_dirty {
            let is_dragging = self.pressed_buttons > 0 || self.egui_ctx.is_using_pointer();
            let hover_interval = if is_dragging {
                Duration::from_millis(16) // 60 Hz responsive drag / slider / resize
            } else {
                Duration::from_millis(33) // 30 Hz snappy hover (cuts 144 Hz / 1000 Hz CPU spikes)
            };
            let next_hover = self.last_ui_draw + hover_interval;
            if now >= next_hover {
                self.ui_dirty = true;
                self.hover_dirty = false;
            } else {
                add_deadline(next_hover);
            }
        }

        // 4. Request redraw if UI is dirty OR a new preview frame is due (full FPS focused, 30 FPS unfocused)
        let mut want_redraw_now = self.ui_dirty || self.cached_primitives.is_empty();
        if !want_redraw_now && self.preview_dirty {
            let effective_preview_fps = if self.is_focused {
                target_fps
            } else {
                target_fps.min(30)
            };
            let min_preview_gap = Duration::from_secs_f64(0.75 / (effective_preview_fps as f64));
            let next_preview = self.last_present + min_preview_gap;
            if now >= next_preview {
                want_redraw_now = true;
            } else {
                add_deadline(next_preview);
            }
        }

        if self.redraw_in_flight
            && self
                .redraw_requested_at
                .is_some_and(|t| now.duration_since(t) > Duration::from_millis(120))
        {
            self.redraw_in_flight = false;
            self.redraw_requested_at = None;
        }

        if want_redraw_now && !self.redraw_in_flight {
            if let Some(ref gpu) = self.gpu {
                self.redraw_in_flight = true;
                self.redraw_requested_at = Some(now);
                gpu.window.request_redraw();
            }
        }

        // Strictly sleep in kernel via MsgWaitForMultipleObjectsEx — NEVER ControlFlow::Poll!
        match next_deadline {
            Some(t) if t > now => event_loop.set_control_flow(ControlFlow::WaitUntil(t)),
            _ => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}

pub fn run_kestrel_gui() -> Result<()> {
    let event_loop = EventLoop::<HostEvent>::with_user_event()
        .build()
        .map_err(|e| anyhow!("Failed to create winit event loop: {e}"))?;
    let notifier = HostNotifier::new(event_loop.create_proxy());
    let mut host = KestrelHost::new(notifier);

    event_loop
        .run_app(&mut host)
        .map_err(|e| anyhow!("winit event loop error: {e}"))?;

    if let Some(err) = host.init_error.take() {
        return Err(err);
    }
    Ok(())
}
