pub mod shaders;

use crate::audio::AudioMixerEngine;
use crate::capture::CaptureManager;
use crate::config::{AppConfig, SourceConfig, SourceKind, NUM_AUDIO_TRACKS};
use crate::encoder::nvenc_d3d11::{GpuEncodeMsg, ZeroCopyEncExport};
use crate::encoder::pipes::ByteBufferPool;
use crate::encoder::EncoderController;
use crate::state::{CapturedFrame, SharedGpuSurface, SharedRuntime, SourceFrame, WgcSurfaceGuard};
use anyhow::{anyhow, Result};
use bytemuck::{Pod, Zeroable};
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::{ID3D12Fence, ID3D12Resource};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, GetCurrentThread, SetThreadPriority, SetWaitableTimer,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    THREAD_PRIORITY_ABOVE_NORMAL, TIMER_ALL_ACCESS,
};

#[repr(C)]
#[derive(Copy, Clone, PartialEq, Pod, Zeroable)]
struct SourceUniforms {
    rect: [f32; 4],
    crop: [f32; 4],
    sharpen: [f32; 4],
    cc_ctrl: [f32; 4],
    cc_row0: [f32; 4],
    cc_row1: [f32; 4],
    cc_row2: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct ConvParams {
    width: u32,
    height: u32,
    y_plane_u32s: u32,
    _pad: u32,
}

struct CachedCpuTex {
    texture: wgpu::Texture,
    _view: wgpu::TextureView,
    width: u32,
    height: u32,
    last_seq: u64,
    uniform_buf: wgpu::Buffer,
    last_uniforms: Option<SourceUniforms>,
    bind_group: wgpu::BindGroup,
}

struct ImportedSharedTex {
    texture: wgpu::Texture,
    _view: wgpu::TextureView,
    _surface_keepalive: Arc<SharedGpuSurface>,
    uniform_buf: wgpu::Buffer,
    last_uniforms: Option<SourceUniforms>,
    bind_group: wgpu::BindGroup,
}

struct Nv12ReadbackSlot {
    buffer: wgpu::Buffer,
    in_flight: bool,
    ready: Arc<AtomicBool>,
}

struct Nv12Resources {
    gpu_buf: wgpu::Buffer,
    slots: [Nv12ReadbackSlot; 2],
    write_idx: usize,
    _params_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    byte_size: usize,
}

struct ZeroCopyEncImport {
    session_id: u64,
    width: u32,
    height: u32,
    textures: Vec<wgpu::Texture>,
    views: Vec<wgpu::TextureView>,
    slot_canvas_gen: Vec<u64>,
    to_d3d11_fence: ID3D12Fence,
    signal_seq: u64,
}

enum DrawItem {
    Shared(u64),
    Cpu(usize),
}

#[derive(Clone)]
pub struct SharedGpuContext {
    pub adapter_name: String,
    pub adapter_vendor: u32,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub renderer: Arc<egui::mutex::RwLock<egui_wgpu::Renderer>>,
}

pub struct GpuCompositor {
    pub adapter_name: String,

    egui_renderer: Option<Arc<egui::mutex::RwLock<egui_wgpu::Renderer>>>,
    registered_preview_id: Option<egui::TextureId>,

    sampler: wgpu::Sampler,
    source_bgl: wgpu::BindGroupLayout,
    source_pipeline: wgpu::RenderPipeline,
    source_pipeline_opaque: wgpu::RenderPipeline,
    source_pipeline_1to1_opaque: wgpu::RenderPipeline,

    nv12_pipeline_state: Option<(wgpu::BindGroupLayout, wgpu::ComputePipeline)>,

    canvas_w: u32,
    canvas_h: u32,
    canvas_tex_w: u32,
    canvas_tex_h: u32,
    canvas_tex: wgpu::Texture,
    canvas_view: wgpu::TextureView,
    preview_srgb_view: wgpu::TextureView,
    canvas_view_gen: u64,
    canvas_valid: bool,
    canvas_gen: u64,

    nv12: Option<Nv12Resources>,
    enc_import: Option<ZeroCopyEncImport>,
    cpu_cache: HashMap<String, CachedCpuTex>,
    shared_tex_cache: HashMap<u64, ImportedSharedTex>,
    shared_fence_cache: HashMap<u64, ID3D12Fence>,
    source_surface_ids: HashMap<String, Vec<u64>>,

    // Reusable per-frame scratch buffers (zero heap allocs in render_frame!)
    draw_order_scratch: Vec<DrawItem>,
    fence_waits_scratch: Vec<(u64, u64)>,
    first_draw_opaque_full: bool,
    first_draw_1to1_opaque: bool,
    /// Cached CPU-computed 3x3 affine uniforms keyed by `(src_idx, fw, fh)` -> `(u, opaque_full, is_1to1)`
    uniform_cache: Vec<(usize, u32, u32, SourceUniforms, bool, bool)>,

    // Keep queue & device LAST so all GPU resources and raw COM fences drop while ID3D12Device is still alive
    queue: wgpu::Queue,
    device: wgpu::Device,
}

fn sanitize_even_dims(w: u32, h: u32) -> (u32, u32) {
    let cw = (w.max(64) / 4) * 4;
    let ch = (h.max(64) / 2) * 2;
    (cw, ch)
}

#[inline]
fn is_source_opaque_full(src: &SourceConfig, cw: f32, ch: f32) -> bool {
    let cc = &src.filters.color_correction;
    let t = &src.transform;
    (!cc.enabled || cc.opacity >= 0.999)
        && t.x <= 0.5
        && t.y <= 0.5
        && (t.x + t.width) >= (cw - 0.5)
        && (t.y + t.height) >= (ch - 0.5)
        && matches!(
            src.kind,
            SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Color { rgba: [_, _, _, 255] }
        )
}

/// Returns the deepest source index that needs rendering (`sources[0..=bottom_idx]`):
/// any layer strictly below a topmost opaque full-canvas live source is 100% occluded and culled!
#[inline]
fn visible_bottom_layer_idx(
    sources: &[SourceConfig],
    frames: &[(usize, SourceFrame)],
    canvas_w: u32,
    canvas_h: u32,
) -> Option<usize> {
    if sources.is_empty() {
        return None;
    }
    let cw = canvas_w as f32;
    let ch = canvas_h as f32;
    for (idx, src) in sources.iter().enumerate() {
        if src.visible
            && is_source_opaque_full(src, cw, ch)
            && frames.iter().any(|(i, _)| *i == idx)
        {
            return Some(idx);
        }
    }
    Some(sources.len() - 1)
}

/// Acquires inline RAII guards for up to 2 visible, non-occluded WGC surfaces referenced by a D3D12
/// render pass (zero heap allocation; released in `kestrel-nvenc` the instant `to_d3d11_fence` retires).
#[inline]
fn acquire_used_wgc_guards(
    sources: &[SourceConfig],
    frames: &[(usize, SourceFrame)],
    canvas_w: u32,
    canvas_h: u32,
) -> [Option<WgcSurfaceGuard>; 2] {
    let mut guards: [Option<WgcSurfaceGuard>; 2] = [None, None];
    let Some(bottom_idx) = visible_bottom_layer_idx(sources, frames, canvas_w, canvas_h) else {
        return guards;
    };
    let mut count = 0usize;
    for &(src_idx, ref frame) in frames {
        if count >= 2 {
            break;
        }
        if src_idx <= bottom_idx && sources.get(src_idx).is_some_and(|s| s.visible) {
            if let SourceFrame::GpuShared { surface, .. } = frame {
                guards[count] = Some(WgcSurfaceGuard::acquire(surface.clone()));
                count += 1;
            }
        }
    }
    guards
}

impl GpuCompositor {
    pub fn new(
        canvas_w: u32,
        canvas_h: u32,
        shared_gpu: Option<SharedGpuContext>,
    ) -> Result<Self> {
        let (canvas_w, canvas_h) = sanitize_even_dims(canvas_w, canvas_h);

        let (device, queue, adapter_name, egui_renderer) = if let Some(gpu) = shared_gpu {
            log::info!("wgpu compositor sharing UI GPU device: {}", gpu.adapter_name);
            (gpu.device, gpu.queue, gpu.adapter_name, Some(gpu.renderer))
        } else {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::DX12,
                ..Default::default()
            });
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                }))
                .ok_or_else(|| anyhow!("No compatible DX12 GPU adapter found for wgpu compositor"))?;

            let info = adapter.get_info();
            let name = format!("{} ({:?})", info.name, info.backend);
            log::info!("wgpu headless compositor initialized on: {}", name);

            let (device, queue) = pollster::block_on(adapter.request_device(
                &wgpu::DeviceDescriptor {
                    label: Some("kestrel-compositor-device"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::default(),
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                },
                None,
            ))?;
            (device, queue, name, None)
        };

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kestrel-linear-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let source_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("source-composite-shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::SOURCE_COMPOSITE_WGSL.into()),
        });

        let source_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("source-bgl"),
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
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let source_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("source-pl"),
            bind_group_layouts: &[&source_bgl],
            push_constant_ranges: &[],
        });

        let source_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("source-pipeline"),
            layout: Some(&source_pl),
            vertex: wgpu::VertexState {
                module: &source_shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &source_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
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

        // Opaque write-only pipeline (blend: None) for full-canvas base layer — saves 4 GB/s 4K60 ROP readback!
        let source_pipeline_opaque =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("source-pipeline-opaque"),
                layout: Some(&source_pl),
                vertex: wgpu::VertexState {
                    module: &source_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &source_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Bgra8Unorm,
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

        // Fullscreen-triangle 1:1 point-load pipeline (0 diagonal overdraw, 0 sampler overhead, exact 4K60 CAS!)
        let source_1to1_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("source-1to1-shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::SOURCE_1TO1_WGSL.into()),
        });
        let source_pipeline_1to1_opaque =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("source-pipeline-1to1-opaque"),
                layout: Some(&source_pl),
                vertex: wgpu::VertexState {
                    module: &source_1to1_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &source_1to1_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Bgra8Unorm,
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

        let (canvas_tex, canvas_view, preview_srgb_view) =
            Self::create_canvas_texture(&device, canvas_w, canvas_h);

        let registered_preview_id = egui_renderer.as_ref().map(|r| {
            r.write().register_native_texture(
                &device,
                &preview_srgb_view,
                wgpu::FilterMode::Linear,
            )
        });

        Ok(Self {
            adapter_name,
            egui_renderer,
            registered_preview_id,
            sampler,
            source_bgl,
            source_pipeline,
            source_pipeline_opaque,
            source_pipeline_1to1_opaque,
            nv12_pipeline_state: None,
            canvas_w,
            canvas_h,
            canvas_tex_w: canvas_w,
            canvas_tex_h: canvas_h,
            canvas_tex,
            canvas_view,
            preview_srgb_view,
            canvas_view_gen: 1,
            canvas_valid: false,
            canvas_gen: 0,
            nv12: None,
            enc_import: None,
            cpu_cache: HashMap::new(),
            shared_tex_cache: HashMap::new(),
            shared_fence_cache: HashMap::new(),
            source_surface_ids: HashMap::new(),
            draw_order_scratch: Vec::with_capacity(8),
            fence_waits_scratch: Vec::with_capacity(8),
            first_draw_opaque_full: false,
            first_draw_1to1_opaque: false,
            uniform_cache: Vec::with_capacity(8),
            queue,
            device,
        })
    }

    pub fn preview_texture_id(&self) -> Option<egui::TextureId> {
        self.registered_preview_id
    }

    pub fn projector_view_snapshot(&self) -> (u64, wgpu::TextureView, u32, u32) {
        (
            self.canvas_view_gen,
            self.preview_srgb_view.clone(),
            self.canvas_w,
            self.canvas_h,
        )
    }

    #[inline]
    pub fn canvas_view_gen(&self) -> u64 {
        self.canvas_view_gen
    }

    fn replace_canvas_texture(&mut self, tex_w: u32, tex_h: u32) {
        self.release_nv12_if_idle();
        let (tex, view, srgb_view) = Self::create_canvas_texture(&self.device, tex_w, tex_h);
        self.canvas_tex_w = tex_w;
        self.canvas_tex_h = tex_h;
        self.canvas_tex = tex;
        self.canvas_view = view;
        self.preview_srgb_view = srgb_view;
        self.canvas_view_gen = self.canvas_view_gen.wrapping_add(1).max(1);
        self.canvas_valid = false;

        if let (Some(ref renderer), Some(tex_id)) = (&self.egui_renderer, self.registered_preview_id)
        {
            renderer.write().update_egui_texture_from_wgpu_texture(
                &self.device,
                &self.preview_srgb_view,
                wgpu::FilterMode::Linear,
                tex_id,
            );
        }
    }

    /// Shrinks `canvas_tex` to a tiny 64x64 (16 KB) placeholder while Preview is OFF / minimized
    /// and DirectWgc or Direct-to-NVENC bypasses `canvas_tex` (saves 33 MB VRAM @ 4K / 8 MB @ 1080p!).
    pub fn park_canvas_texture_if_unused(&mut self) {
        const PARK_DIM: u32 = 64;
        if self.canvas_tex_w > PARK_DIM || self.canvas_tex_h > PARK_DIM {
            self.device.poll(wgpu::Maintain::Wait);
            self.replace_canvas_texture(PARK_DIM, PARK_DIM);
        }
    }

    /// Ensures `canvas_tex` is allocated at full `(canvas_w, canvas_h)` before rendering or copying to it.
    fn ensure_canvas_texture_full(&mut self) {
        if self.canvas_tex_w != self.canvas_w || self.canvas_tex_h != self.canvas_h {
            self.replace_canvas_texture(self.canvas_w, self.canvas_h);
        }
    }

    /// Captures the current live GPU-composited `canvas_tex` (including active Color Correction &
    /// Sharpen filters!) to a PNG file on a background thread with zero idle staging memory.
    pub fn save_canvas_screenshot_async(
        &mut self,
        sources: &[SourceConfig],
        frames: &[(usize, SourceFrame)],
        output_dir: String,
        runtime: Arc<SharedRuntime>,
    ) {
        // Ensure `canvas_tex` holds the latest composited frame even if Preview was disabled or
        // Direct-to-NVENC RT bypassed `canvas_tex` on previous frames!
        self.ensure_canvas_texture_full();
        if !self.canvas_valid {
            self.render_frame(sources, frames, false, None);
        }

        let w = self.canvas_w;
        let h = self.canvas_h;
        let unpadded_row = (w * 4) as usize;
        let padded_row = ((unpadded_row + 255) / 256) * 256;
        let buf_size = (padded_row * (h as usize)) as u64;

        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kestrel-screenshot-staging"),
            size: buf_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kestrel-screenshot-copy"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.canvas_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row as u32),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let ready = Arc::new(AtomicBool::new(false));
        let ready_cb = ready.clone();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |res| {
            if res.is_ok() {
                ready_cb.store(true, Ordering::Release);
            }
        });
        self.device.poll(wgpu::Maintain::Wait);
        if !ready.load(Ordering::Acquire) {
            runtime.set_status("Screenshot failed: GPU readback error", true);
            return;
        }

        let mapped = staging.slice(..).get_mapped_range();
        let mut rgba = vec![0u8; unpadded_row * (h as usize)];
        for y in 0..(h as usize) {
            let src_row = &mapped[y * padded_row..y * padded_row + unpadded_row];
            let dst_row = &mut rgba[y * unpadded_row..(y + 1) * unpadded_row];
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                d[0] = s[2]; // R
                d[1] = s[1]; // G
                d[2] = s[0]; // B
                d[3] = 255;  // Opaque PNG
            }
        }
        drop(mapped);
        staging.unmap();
        drop(staging);

        thread::Builder::new()
            .name("kestrel-screenshot".to_string())
            .spawn(move || {
                if let Err(e) = std::fs::create_dir_all(&output_dir) {
                    runtime.set_status(format!("Screenshot folder error: {e}"), true);
                    return;
                }
                let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
                let fname = format!("Screenshot_{}.png", stamp);
                let path = std::path::PathBuf::from(&output_dir).join(&fname);
                let write_res = (|| -> anyhow::Result<()> {
                    let file = std::fs::File::create(&path)?;
                    let bw = std::io::BufWriter::with_capacity(256 * 1024, file);
                    let enc = image::codecs::png::PngEncoder::new_with_quality(
                        bw,
                        image::codecs::png::CompressionType::Fast,
                        image::codecs::png::FilterType::Sub,
                    );
                    use image::ImageEncoder;
                    enc.write_image(&rgba, w, h, image::ExtendedColorType::Rgba8)?;
                    Ok(())
                })();
                match write_res {
                    Ok(()) => {
                        {
                            let mut stats = runtime.stats.write();
                            stats.last_saved_file = Some(path.display().to_string());
                            stats.last_status_message = format!("Saved screenshot: {}", fname);
                            stats.last_status_is_error = false;
                        }
                        runtime.notify_ui_dirty();
                    }
                    Err(e) => {
                        runtime.set_status(format!("Failed to save screenshot: {e}"), true);
                    }
                }
            })
            .ok();
    }

    fn create_canvas_texture(
        device: &wgpu::Device,
        canvas_w: u32,
        canvas_h: u32,
    ) -> (wgpu::Texture, wgpu::TextureView, wgpu::TextureView) {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("canvas-tex"),
            size: wgpu::Extent3d {
                width: canvas_w,
                height: canvas_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[wgpu::TextureFormat::Bgra8UnormSrgb],
        });
        let linear_view = tex.create_view(&wgpu::TextureViewDescriptor {
            format: Some(wgpu::TextureFormat::Bgra8Unorm),
            ..Default::default()
        });
        let srgb_view = tex.create_view(&wgpu::TextureViewDescriptor {
            format: Some(wgpu::TextureFormat::Bgra8UnormSrgb),
            ..Default::default()
        });
        (tex, linear_view, srgb_view)
    }

    fn create_nv12_pipeline(
        device: &wgpu::Device,
    ) -> (wgpu::BindGroupLayout, wgpu::ComputePipeline) {
        let nv12_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rgba-to-nv12-shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::RGBA_TO_NV12_WGSL.into()),
        });
        let nv12_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("nv12-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let nv12_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("nv12-pl"),
            bind_group_layouts: &[&nv12_bgl],
            push_constant_ranges: &[],
        });
        let nv12_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("nv12-pipeline"),
            layout: Some(&nv12_pl),
            module: &nv12_shader,
            entry_point: Some("cs_main"),
            compilation_options: Default::default(),
            cache: None,
        });
        (nv12_bgl, nv12_pipeline)
    }

    fn create_nv12_resources(
        device: &wgpu::Device,
        nv12_bgl: &wgpu::BindGroupLayout,
        canvas_view: &wgpu::TextureView,
        canvas_w: u32,
        canvas_h: u32,
    ) -> Nv12Resources {
        let byte_size = ((canvas_w as usize) * (canvas_h as usize) * 3) / 2;
        let gpu_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("nv12-gpu-buf"),
            size: byte_size as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        let make_slot = |lbl: &'static str| Nv12ReadbackSlot {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(lbl),
                size: byte_size as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
            in_flight: false,
            ready: Arc::new(AtomicBool::new(false)),
        };

        let slots = [make_slot("nv12-readback-0"), make_slot("nv12-readback-1")];

        let params = ConvParams {
            width: canvas_w,
            height: canvas_h,
            y_plane_u32s: (canvas_w * canvas_h) / 4,
            _pad: 0,
        };
        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("nv12-params"),
            size: std::mem::size_of::<ConvParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        params_buf
            .slice(..)
            .get_mapped_range_mut()
            .copy_from_slice(bytemuck::bytes_of(&params));
        params_buf.unmap();

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("nv12-bg"),
            layout: nv12_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(canvas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: gpu_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: params_buf.as_entire_binding(),
                },
            ],
        });

        Nv12Resources {
            gpu_buf,
            slots,
            write_idx: 0,
            _params_buf: params_buf,
            bind_group,
            byte_size,
        }
    }

    pub fn ensure_canvas_size(&mut self, w: u32, h: u32, allocate_full: bool) -> bool {
        let (cw, ch) = sanitize_even_dims(w, h);
        if cw == self.canvas_w && ch == self.canvas_h {
            if allocate_full && (self.canvas_tex_w != cw || self.canvas_tex_h != ch) {
                self.replace_canvas_texture(cw, ch);
                return true;
            }
            return false;
        }
        self.canvas_w = cw;
        self.canvas_h = ch;
        self.canvas_gen = self.canvas_gen.wrapping_add(1);
        self.uniform_cache.clear();
        if allocate_full {
            self.replace_canvas_texture(cw, ch);
        } else {
            self.canvas_valid = false;
            self.park_canvas_texture_if_unused();
        }
        true
    }

    pub fn release_nv12_if_idle(&mut self) {
        if self.nv12.is_some() {
            self.device.poll(wgpu::Maintain::Wait);
            self.nv12 = None;
        }
    }

    pub fn release_zero_copy_enc(&mut self) {
        if self.enc_import.is_some() {
            self.device.poll(wgpu::Maintain::Wait);
            self.enc_import = None;
        }
    }

    /// Release cached D3D12 shared WGC texture/fence imports when Preview is OFF or idle so WDDM
    /// immediately reclaims duplicate VRAM residency (re-imported lazily on restore in <0.1 ms).
    pub fn release_shared_imports_if_unused(&mut self) {
        if !self.shared_tex_cache.is_empty() || !self.shared_fence_cache.is_empty() {
            self.device.poll(wgpu::Maintain::Wait);
            self.shared_tex_cache.clear();
            self.shared_fence_cache.clear();
            self.source_surface_ids.clear();
            self.uniform_cache.clear();
            self.canvas_valid = false;
        }
    }

    fn ensure_zero_copy_enc_import(&mut self, export: &ZeroCopyEncExport) -> bool {
        if let Some(ref cur) = self.enc_import {
            if cur.session_id == export.session_id {
                return true;
            }
        }
        self.release_zero_copy_enc();

        let size = wgpu::Extent3d {
            width: export.width,
            height: export.height,
            depth_or_array_layers: 1,
        };

        let to_d3d11_fence: Option<ID3D12Fence> = unsafe {
            self.device.as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_dev| {
                let dev = hal_dev?;
                let mut f: Option<ID3D12Fence> = None;
                dev.raw_device()
                    .OpenSharedHandle(HANDLE(export.to_d3d11_fence_handle as *mut _), &mut f)
                    .ok()?;
                f
            })
        };

        let Some(to_d3d11_fence) = to_d3d11_fence else {
            log::warn!("Failed to import shared D3D11<->D3D12 NVENC fence");
            return false;
        };

        let handles = {
            let existing = export.tex_handles.lock().clone();
            if existing.is_empty() {
                let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
                if export
                    .submit_tx
                    .send(GpuEncodeMsg::InitSharedSlots(reply_tx))
                    .is_err()
                {
                    log::warn!("Failed to request lazy NVENC shared slots (worker stopped)");
                    return false;
                }
                match reply_rx.recv_timeout(Duration::from_secs(3)) {
                    Ok(Ok(h)) => h,
                    Ok(Err(e)) => {
                        log::warn!("Lazy NVENC shared slot initialization failed: {e:#}");
                        return false;
                    }
                    Err(_) => {
                        log::warn!("Timed out waiting for lazy NVENC shared slots");
                        return false;
                    }
                }
            } else {
                existing
            }
        };

        let mut textures = Vec::with_capacity(handles.len());
        let mut views = Vec::with_capacity(handles.len());
        for &raw_h in &handles {
            let hal_tex: Option<wgpu::hal::dx12::Texture> = unsafe {
                self.device.as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_dev| {
                    let dev = hal_dev?;
                    let mut res: Option<ID3D12Resource> = None;
                    dev.raw_device()
                        .OpenSharedHandle(HANDLE(raw_h as *mut _), &mut res)
                        .ok()?;
                    let res = res?;
                    Some(wgpu::hal::dx12::Device::texture_from_raw(
                        res,
                        wgpu::TextureFormat::Bgra8Unorm,
                        wgpu::TextureDimension::D2,
                        size,
                        1,
                        1,
                    ))
                })
            };
            let Some(hal_tex) = hal_tex else {
                log::warn!("Failed to import shared D3D11->D3D12 NVENC transfer texture");
                return false;
            };
            let wgpu_tex = unsafe {
                self.device
                    .create_texture_from_hal::<wgpu::hal::api::Dx12>(
                        hal_tex,
                        &wgpu::TextureDescriptor {
                            label: Some("nvenc-zero-copy-transfer-tex"),
                            size,
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Bgra8Unorm,
                            usage: wgpu::TextureUsages::COPY_DST
                                | wgpu::TextureUsages::RENDER_ATTACHMENT,
                            view_formats: &[],
                        },
                    )
            };
            let view = wgpu_tex.create_view(&wgpu::TextureViewDescriptor {
                format: Some(wgpu::TextureFormat::Bgra8Unorm),
                ..Default::default()
            });
            textures.push(wgpu_tex);
            views.push(view);
        }

        log::info!(
            "Imported {} direct shared NVENC slot textures ({}x{}, session={})",
            textures.len(),
            export.width,
            export.height,
            export.session_id
        );
        let slot_canvas_gen = vec![0u64; textures.len()];
        self.enc_import = Some(ZeroCopyEncImport {
            session_id: export.session_id,
            width: export.width,
            height: export.height,
            textures,
            views,
            slot_canvas_gen,
            to_d3d11_fence,
            signal_seq: 0,
        });
        true
    }

    /// Prune GPU texture caches only when scene/source config actually changed (never in hot loop).
    pub fn prune_removed_sources(&mut self, active_sources: &[SourceConfig]) {
        self.uniform_cache.clear();
        let active_ids: HashSet<&str> = active_sources.iter().map(|s| s.id.as_str()).collect();
        self.cpu_cache.retain(|id, _| active_ids.contains(id.as_str()));

        let mut removed_surfaces = Vec::new();
        self.source_surface_ids.retain(|id, sids| {
            if active_ids.contains(id.as_str()) {
                true
            } else {
                removed_surfaces.extend_from_slice(sids);
                false
            }
        });
        for sid in removed_surfaces {
            self.shared_tex_cache.remove(&sid);
        }
    }

    fn ensure_shared_imported(
        &mut self,
        source_id: &str,
        surface: &Arc<SharedGpuSurface>,
    ) -> bool {
        let fence_id = surface.fence.id;
        if !self.shared_fence_cache.contains_key(&fence_id) {
            let fence_handle = HANDLE(surface.fence.handle as *mut _);
            let imported_fence: Option<ID3D12Fence> = unsafe {
                self.device
                    .as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_dev| {
                        let dev = hal_dev?;
                        let mut f: Option<ID3D12Fence> = None;
                        dev.raw_device().OpenSharedHandle(fence_handle, &mut f).ok()?;
                        f
                    })
            };
            match imported_fence {
                Some(f) => {
                    self.shared_fence_cache.insert(fence_id, f);
                }
                None => {
                    log::warn!("Failed to import shared D3D11->D3D12 fence");
                    return false;
                }
            }
        }

        if self.shared_tex_cache.contains_key(&surface.id) {
            return true;
        }

        let tex_handle = HANDLE(surface.tex_handle as *mut _);
        let size = wgpu::Extent3d {
            width: surface.width,
            height: surface.height,
            depth_or_array_layers: 1,
        };

        let hal_tex: Option<wgpu::hal::dx12::Texture> = unsafe {
            self.device
                .as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_dev| {
                    let dev = hal_dev?;
                    let mut res: Option<ID3D12Resource> = None;
                    dev.raw_device().OpenSharedHandle(tex_handle, &mut res).ok()?;
                    let res = res?;
                    Some(wgpu::hal::dx12::Device::texture_from_raw(
                        res,
                        wgpu::TextureFormat::Bgra8Unorm,
                        wgpu::TextureDimension::D2,
                        size,
                        1,
                        1,
                    ))
                })
        };

        let Some(hal_tex) = hal_tex else {
            log::warn!(
                "Failed to import shared D3D11->D3D12 texture ({}x{})",
                surface.width,
                surface.height
            );
            return false;
        };

        let wgpu_tex = unsafe {
            self.device
                .create_texture_from_hal::<wgpu::hal::api::Dx12>(
                    hal_tex,
                    &wgpu::TextureDescriptor {
                        label: Some("wgc-zero-copy-tex"),
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Bgra8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                        view_formats: &[],
                    },
                )
        };

        let view = wgpu_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let uniform_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shared-uniform-buf"),
            size: std::mem::size_of::<SourceUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shared-bg"),
            layout: &self.source_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform_buf.as_entire_binding(),
                },
            ],
        });

        log::info!(
            "Imported zero-copy D3D11->D3D12 WGC texture ({}x{}, surface_id={})",
            surface.width,
            surface.height,
            surface.id
        );

        self.shared_tex_cache.insert(
            surface.id,
            ImportedSharedTex {
                texture: wgpu_tex,
                _view: view,
                _surface_keepalive: surface.clone(),
                uniform_buf,
                last_uniforms: None,
                bind_group,
            },
        );

        let list = self
            .source_surface_ids
            .entry(source_id.to_string())
            .or_default();
        list.push(surface.id);
        while list.len() > 4 {
            let stale_id = list.remove(0);
            self.shared_tex_cache.remove(&stale_id);
        }
        // Reclaim stale D3D12 fences when users hot-swap target windows on an existing source
        if self.shared_fence_cache.len() > 8 {
            let live_fences: HashSet<u64> = self
                .shared_tex_cache
                .values()
                .map(|t| t._surface_keepalive.fence.id)
                .collect();
            self.shared_fence_cache
                .retain(|fid, _| live_fences.contains(fid));
        }

        true
    }

    fn upload_cpu_source_if_needed(&mut self, source_id: &str, frame: &CapturedFrame) {
        let needs_recreate = match self.cpu_cache.get(source_id) {
            None => true,
            Some(c) => c.width != frame.width || c.height != frame.height,
        };

        if needs_recreate {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("source-cpu-tex"),
                size: wgpu::Extent3d {
                    width: frame.width,
                    height: frame.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let uniform_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("source-uniform-buf"),
                size: std::mem::size_of::<SourceUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("source-bg"),
                layout: &self.source_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: uniform_buf.as_entire_binding(),
                    },
                ],
            });
            self.cpu_cache.insert(
                source_id.to_string(),
                CachedCpuTex {
                    texture,
                    _view: view,
                    width: frame.width,
                    height: frame.height,
                    last_seq: 0,
                    uniform_buf,
                    last_uniforms: None,
                    bind_group,
                },
            );
        }

        if let Some(entry) = self.cpu_cache.get_mut(source_id) {
            if entry.last_seq != frame.seq {
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &entry.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &frame.data,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(frame.width * 4),
                        rows_per_image: Some(frame.height),
                    },
                    wgpu::Extent3d {
                        width: frame.width,
                        height: frame.height,
                        depth_or_array_layers: 1,
                    },
                );
                entry.last_seq = frame.seq;
            }
        }
    }

    /// Pure metadata check: returns `Some(src_idx)` if the scene is a single visible, unfiltered,
    /// uncropped, full-canvas WGC Display/Window source eligible for zero-D3D12 DirectWgc bypass.
    fn direct_wgc_candidate_idx(&self, sources: &[SourceConfig]) -> Option<usize> {
        let mut match_idx: Option<usize> = None;
        for (i, s) in sources.iter().enumerate() {
            if s.visible {
                if match_idx.is_some() {
                    return None; // Multi-layer scene needs alpha-blending compositor pass
                }
                match_idx = Some(i);
            }
        }
        let src_idx = match_idx?;
        let src = &sources[src_idx];
        if !matches!(src.kind, SourceKind::Display { .. } | SourceKind::Window { .. }) {
            return None;
        }
        if src.filters.sharpen.enabled || src.filters.color_correction.enabled {
            return None;
        }
        let t = &src.transform;
        let cw = self.canvas_w as f32;
        let ch = self.canvas_h as f32;
        if t.x.abs() > 0.5
            || t.y.abs() > 0.5
            || (t.width - cw).abs() > 0.5
            || (t.height - ch).abs() > 0.5
            || t.crop_left > 1e-4
            || t.crop_right > 1e-4
            || t.crop_top > 1e-4
            || t.crop_bottom > 1e-4
        {
            return None;
        }
        Some(src_idx)
    }

    /// Pure metadata check for 1:1 unfiltered single WGC source matching `(canvas_w, canvas_h)`.
    /// Does NOT touch D3D12 caches or heap-allocate `String` so direct WGC->NVENC bypass runs with 0 allocs!
    fn find_direct_wgc_source(
        &self,
        sources: &[SourceConfig],
        frames: &[(usize, SourceFrame)],
    ) -> Option<(usize, Arc<SharedGpuSurface>, u64)> {
        let src_idx = self.direct_wgc_candidate_idx(sources)?;
        let (_, frame) = frames.iter().find(|(i, _)| *i == src_idx)?;
        let SourceFrame::GpuShared { surface, seq, .. } = frame else {
            return None;
        };
        if surface.width != self.canvas_w || surface.height != self.canvas_h {
            return None;
        }
        Some((src_idx, surface.clone(), *seq))
    }

    /// Detects the zero-shader 1:1 fast-path and ensures the WGC texture is imported into D3D12
    /// (used for live preview rendering).
    fn try_direct_copy_source(
        &mut self,
        sources: &[SourceConfig],
        frames: &[(usize, SourceFrame)],
    ) -> Option<(u64, u64, u64)> {
        let (src_idx, surface, seq) = self.find_direct_wgc_source(sources, frames)?;
        if !self.ensure_shared_imported(&sources[src_idx].id, &surface) {
            return None;
        }
        Some((surface.id, surface.fence.id, seq))
    }

    /// Composites all visible sources onto `canvas_tex` (or bypasses D3D12 completely on 1:1
    /// unfiltered scenes via direct WGC D3D11 -> NVENC D3D11 VRAM transfer!).
    /// - When 1:1 unfiltered + minimized: ZERO D3D12 work, ZERO DX12 NVENC imports, ZERO D3D12 fences!
    /// - When `!scene_dirty && self.canvas_valid`: skips redundant 4K fragment shaders & preview copies!
    pub fn render_frame_zero_copy(
        &mut self,
        sources: &[SourceConfig],
        frames: &[(usize, SourceFrame)],
        export: &ZeroCopyEncExport,
        scene_dirty: bool,
        preview_active: bool,
        update_preview_canvas: bool,
    ) -> bool {
        let need_canvas_update = scene_dirty || !self.canvas_valid;

        // FASTEST ENCODE PATH: 1:1 unfiltered WGC source matching encoder resolution!
        // Sends WGC's D3D11 surface directly to `kestrel-nvenc` (0 D3D12 encoder work, 0 DX12 NVENC imports!).
        if self.canvas_w == export.width && self.canvas_h == export.height {
            if let Some((src_idx, surface, seq)) = self.find_direct_wgc_source(sources, frames) {
                if preview_active && update_preview_canvas {
                    self.ensure_canvas_texture_full();
                    if need_canvas_update
                        && self.ensure_shared_imported(&sources[src_idx].id, &surface)
                    {
                        let fence_id = surface.fence.id;
                        let fences = &self.shared_fence_cache;
                        unsafe {
                            self.device.as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_dev| {
                                if let Some(dev) = hal_dev {
                                    if let Some(fence) = fences.get(&fence_id) {
                                        let _ = dev.raw_queue().Wait(fence, seq);
                                    }
                                }
                            });
                        }
                        if let Some(imported) = self.shared_tex_cache.get(&surface.id) {
                            let mut encoder = self.device.create_command_encoder(
                                &wgpu::CommandEncoderDescriptor {
                                    label: Some("kestrel-zc-preview-dma"),
                                },
                            );
                            encoder.copy_texture_to_texture(
                                wgpu::TexelCopyTextureInfo {
                                    texture: &imported.texture,
                                    mip_level: 0,
                                    origin: wgpu::Origin3d::ZERO,
                                    aspect: wgpu::TextureAspect::All,
                                },
                                wgpu::TexelCopyTextureInfo {
                                    texture: &self.canvas_tex,
                                    mip_level: 0,
                                    origin: wgpu::Origin3d::ZERO,
                                    aspect: wgpu::TextureAspect::All,
                                },
                                wgpu::Extent3d {
                                    width: self.canvas_w,
                                    height: self.canvas_h,
                                    depth_or_array_layers: 1,
                                },
                            );
                            self.queue.submit(Some(encoder.finish()));
                            self.canvas_valid = true;
                        }
                    }
                } else if !preview_active || scene_dirty {
                    self.canvas_valid = false;
                    if !preview_active {
                        self.release_shared_imports_if_unused();
                        self.park_canvas_texture_if_unused();
                    }
                }

                if let Some(slot_idx) = export.free_slot_stack.lock().pop() {
                    if let Some(ref mut imp) = self.enc_import {
                        if slot_idx < imp.slot_canvas_gen.len() {
                            imp.slot_canvas_gen[slot_idx] = 0;
                        }
                    }
                    let frame_idx = export.next_frame_idx.fetch_add(1, Ordering::Relaxed);
                    if export
                        .submit_tx
                        .try_send(GpuEncodeMsg::DirectWgc {
                            slot: slot_idx,
                            surface: WgcSurfaceGuard::acquire(surface),
                            fence_val: seq,
                            frame_idx,
                        })
                        .is_ok()
                    {
                        return true;
                    }
                    export.free_slot_stack.lock().push(slot_idx);
                    return false;
                }
                return false;
            }
            // If WGC hasn't delivered its very first frame yet on a 1:1 unfiltered scene, wait
            // rather than importing all NVENC textures into D3D12 for an empty startup tick!
            if frames.is_empty() && self.direct_wgc_candidate_idx(sources).is_some() {
                return true;
            }
        }

        // Filtered / multi-layer / scaled path:
        // 1. Static frame + hot LIFO slot match -> ZERO D3D12 work (`fence_val = 0`)!
        // 2. Minimized/gaming (`!ui_visible`) + matching dims -> render DIRECTLY into NVENC's registered
        //    shared texture `imp.views[slot_idx]` (ZERO 33MB 4K `copy_texture_to_texture` = saves 4.0 GB/s VRAM!)
        // 3. Visible preview (`ui_visible`) -> render into `canvas_tex` + DMA-copy into NVENC slot.
        let import_ok = self.ensure_zero_copy_enc_import(export);
        let free_slot = if import_ok {
            export.free_slot_stack.lock().pop()
        } else {
            None
        };

        let need_preview_refresh = preview_active && update_preview_canvas && !self.canvas_valid;

        if free_slot.is_none() && !scene_dirty && !need_preview_refresh {
            return false;
        }

        // ZERO-D3D12 FILTERED STATIC FAST-PATH:
        // If the scene didn't change, preview doesn't need refreshing, AND our hot LIFO NVENC slot
        // already holds `self.canvas_gen`, submit directly with `fence_val = 0` (0 D3D12 commands!).
        if !scene_dirty && !need_preview_refresh {
            if let (Some(slot_idx), Some(ref imp)) = (free_slot, &self.enc_import) {
                if slot_idx < imp.slot_canvas_gen.len()
                    && self.canvas_gen > 0
                    && imp.slot_canvas_gen[slot_idx] == self.canvas_gen
                {
                    let frame_idx = export.next_frame_idx.fetch_add(1, Ordering::Relaxed);
                    if export
                        .submit_tx
                        .try_send(GpuEncodeMsg::Frame {
                            slot: slot_idx,
                            fence_val: 0,
                            frame_idx,
                            used_wgc: [None, None],
                        })
                        .is_ok()
                    {
                        return true;
                    }
                    export.free_slot_stack.lock().push(slot_idx);
                    return false;
                }
            }
        }

        // DIRECT-TO-NVENC RENDER TARGET FAST-PATH (eliminates 33 MB 4K copy_texture_to_texture!):
        // When UI is minimized/hidden OR skipping an alternate unfocused preview tick (30 FPS cap)
        // and canvas dims match encoder dims, composite shaders directly into `imp.views[slot_idx]`!
        let can_render_direct_to_slot = (!preview_active || !update_preview_canvas)
            && free_slot.is_some_and(|slot_idx| {
                self.enc_import.as_ref().is_some_and(|imp| {
                    slot_idx < imp.views.len()
                        && self.canvas_w == imp.width
                        && self.canvas_h == imp.height
                })
            });

        if can_render_direct_to_slot {
            if !preview_active {
                self.park_canvas_texture_if_unused();
            }
            let slot_idx = free_slot.unwrap();
            let used_wgc = acquire_used_wgc_guards(sources, frames, self.canvas_w, self.canvas_h);
            self.prepare_scene_draws(sources, frames);

            let mut encoder =
                self.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kestrel-zc-direct-rt-encoder"),
                    });
            self.encode_scene_pass_target(sources, &mut encoder, Some(slot_idx));
            self.queue.submit(Some(encoder.finish()));

            if scene_dirty || self.canvas_gen == 0 {
                self.canvas_gen = self.canvas_gen.wrapping_add(1).max(1);
            }
            self.canvas_valid = false;

            if let Some(ref mut imp) = self.enc_import {
                imp.slot_canvas_gen[slot_idx] = self.canvas_gen;
                imp.signal_seq += 1;
                let fence_val = imp.signal_seq;
                let frame_idx = export.next_frame_idx.fetch_add(1, Ordering::Relaxed);

                unsafe {
                    self.device.as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_dev| {
                        if let Some(dev) = hal_dev {
                            let _ = dev.raw_queue().Signal(&imp.to_d3d11_fence, fence_val);
                        }
                    });
                }

                if export
                    .submit_tx
                    .try_send(GpuEncodeMsg::Frame {
                        slot: slot_idx,
                        fence_val,
                        frame_idx,
                        used_wgc,
                    })
                    .is_ok()
                {
                    return true;
                }
                export.free_slot_stack.lock().push(slot_idx);
                return false;
            }
            export.free_slot_stack.lock().push(slot_idx);
            return false;
        }

        self.ensure_canvas_texture_full();
        let need_canvas_render = scene_dirty || !self.canvas_valid;
        let used_wgc = if need_canvas_render {
            acquire_used_wgc_guards(sources, frames, self.canvas_w, self.canvas_h)
        } else {
            [None, None]
        };
        if need_canvas_render {
            self.prepare_scene_draws(sources, frames);
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kestrel-zc-frame-encoder"),
            });

        if need_canvas_render {
            self.encode_scene_pass_target(sources, &mut encoder, None);
            self.canvas_valid = true;
            if scene_dirty || self.canvas_gen == 0 {
                self.canvas_gen = self.canvas_gen.wrapping_add(1).max(1);
            }
        }

        let mut submitted_slot: Option<usize> = None;
        if let (Some(slot_idx), Some(ref mut imp)) = (free_slot, &mut self.enc_import) {
            if slot_idx < imp.textures.len() {
                let copy_w = self.canvas_w.min(imp.width);
                let copy_h = self.canvas_h.min(imp.height);
                if copy_w > 0 && copy_h > 0 {
                    encoder.copy_texture_to_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &self.canvas_tex,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::TexelCopyTextureInfo {
                            texture: &imp.textures[slot_idx],
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::Extent3d {
                            width: copy_w,
                            height: copy_h,
                            depth_or_array_layers: 1,
                        },
                    );
                    imp.slot_canvas_gen[slot_idx] = self.canvas_gen;
                    submitted_slot = Some(slot_idx);
                }
            }
        }

        self.queue.submit(Some(encoder.finish()));

        if let (Some(slot_idx), Some(ref mut imp)) = (submitted_slot, &mut self.enc_import) {
            imp.signal_seq += 1;
            let fence_val = imp.signal_seq;
            let frame_idx = export.next_frame_idx.fetch_add(1, Ordering::Relaxed);

            unsafe {
                self.device.as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_dev| {
                    if let Some(dev) = hal_dev {
                        let _ = dev.raw_queue().Signal(&imp.to_d3d11_fence, fence_val);
                    }
                });
            }

            if export
                .submit_tx
                .try_send(GpuEncodeMsg::Frame {
                    slot: slot_idx,
                    fence_val,
                    frame_idx,
                    used_wgc,
                })
                .is_ok()
            {
                return true;
            }
            export.free_slot_stack.lock().push(slot_idx);
            return false;
        }

        false
    }

    fn prepare_scene_draws(&mut self, sources: &[SourceConfig], frames: &[(usize, SourceFrame)]) {
        self.draw_order_scratch.clear();
        self.fence_waits_scratch.clear();
        self.first_draw_opaque_full = false;
        self.first_draw_1to1_opaque = false;

        let cw = self.canvas_w as f32;
        let ch = self.canvas_h as f32;

        // Opaque full-canvas occlusion culling: skip any layers strictly below a topmost opaque
        // full-canvas live source (e.g. two visible games stacked in one scene -> 2x faster GPU!).
        let Some(bottom_idx) = visible_bottom_layer_idx(sources, frames, self.canvas_w, self.canvas_h)
        else {
            return;
        };

        // Bottom-to-top painter's order (index 0 in sources = topmost layer)
        for src_idx in (0..=bottom_idx).rev() {
            let src = &sources[src_idx];
            if !src.visible {
                continue;
            }
            // Linear scan over tiny active-frame slice (1–4 items) avoids per-frame HashMap allocation
            let Some((_, frame)) = frames.iter().find(|(i, _)| *i == src_idx) else {
                continue;
            };
            let (fw, fh) = frame.dims();

            // O(1) cache hit on steady-state 60 FPS frames: skips sin_cos & 3x3 color matrix math!
            let (uniforms, is_opaque_full, is_1to1_opaque) = if let Some(&(_, _, _, u, opq, o11)) =
                self.uniform_cache
                    .iter()
                    .find(|&&(i, w, h, _, _, _)| i == src_idx && w == fw && h == fh)
            {
                (u, opq, o11)
            } else {
                let t = &src.transform;
                let x_ndc = (t.x / cw) * 2.0 - 1.0;
                let y_ndc = 1.0 - (t.y / ch) * 2.0;
                let w_ndc = (t.width / cw) * 2.0;
                let h_ndc = (t.height / ch) * 2.0;

                let cl = t.crop_left.clamp(0.0, 0.45);
                let cr = t.crop_right.clamp(0.0, 0.45);
                let ct = t.crop_top.clamp(0.0, 0.45);
                let cb = t.crop_bottom.clamp(0.0, 0.45);

                let cc = &src.filters.color_correction;
                let sh = &src.filters.sharpen;

                // Precompute gamma + combined 3x3 affine color-correction matrix (contrast, brightness,
                // saturation, hue shift, color tint) once per config revision -> 3 FMAs on GPU!
                let gamma_exp = if cc.gamma < 0.0 {
                    -cc.gamma + 1.0
                } else {
                    1.0 / (cc.gamma + 1.0)
                };
                let has_gamma = (gamma_exp - 1.0).abs() > 0.001;
                let contrast_scale = (cc.contrast + 1.0).max(0.0);
                let cb_bias = 0.5 * (1.0 - contrast_scale) + cc.brightness;
                let sat_scale = (cc.saturation + 1.0).max(0.0);
                let hue_rad = cc.hue_shift.to_radians();
                let (hue_sin, hue_cos) = if hue_rad.abs() > 0.0001 {
                    hue_rad.sin_cos()
                } else {
                    (0.0, 1.0)
                };
                let opacity = cc.opacity.clamp(0.0, 1.0);
                let sharpen_neg_scale = -sh.sharpness.clamp(0.0, 1.0) * 0.19;

                const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
                let inv_s = 1.0 - sat_scale;
                let mut m_sat = [[0.0f32; 3]; 3];
                for r in 0..3 {
                    for c in 0..3 {
                        m_sat[r][c] = inv_s * LUMA[c] + if r == c { sat_scale } else { 0.0 };
                    }
                }

                const K0: f32 = 0.577_350_27;
                let one_minus_c_third = (1.0 - hue_cos) / 3.0;
                let diag = hue_cos + one_minus_c_third;
                let off_pos = one_minus_c_third + K0 * hue_sin;
                let off_neg = one_minus_c_third - K0 * hue_sin;
                let m_hue = [
                    [diag, off_neg, off_pos],
                    [off_pos, diag, off_neg],
                    [off_neg, off_pos, diag],
                ];

                let mut m_total = [[0.0f32; 3]; 3];
                let mut b_total = [0.0f32; 3];
                for r in 0..3 {
                    let tr = cc.color_multiply[r];
                    let mut row_sum = 0.0f32;
                    for c in 0..3 {
                        let hs = m_hue[r][0] * m_sat[0][c]
                            + m_hue[r][1] * m_sat[1][c]
                            + m_hue[r][2] * m_sat[2][c];
                        m_total[r][c] = tr * hs * contrast_scale;
                        row_sum += hs;
                    }
                    b_total[r] = tr * row_sum * cb_bias;
                }

                let u = SourceUniforms {
                    rect: [x_ndc, y_ndc, w_ndc, h_ndc],
                    crop: [cl, ct, 1.0 - cr, 1.0 - cb],
                    sharpen: [
                        1.0 / (fw.max(1) as f32),
                        1.0 / (fh.max(1) as f32),
                        if sh.enabled { 1.0 } else { 0.0 },
                        sharpen_neg_scale,
                    ],
                    cc_ctrl: [
                        if cc.enabled { 1.0 } else { 0.0 },
                        gamma_exp,
                        if has_gamma { 1.0 } else { 0.0 },
                        opacity,
                    ],
                    cc_row0: [m_total[0][0], m_total[0][1], m_total[0][2], b_total[0]],
                    cc_row1: [m_total[1][0], m_total[1][1], m_total[1][2], b_total[1]],
                    cc_row2: [m_total[2][0], m_total[2][1], m_total[2][2], b_total[2]],
                };

                let opq = (!cc.enabled || opacity >= 0.999)
                    && t.x <= 0.5
                    && t.y <= 0.5
                    && (t.x + t.width) >= (cw - 0.5)
                    && (t.y + t.height) >= (ch - 0.5)
                    && matches!(
                        src.kind,
                        SourceKind::Display { .. }
                            | SourceKind::Window { .. }
                            | SourceKind::Color { rgba: [_, _, _, 255] }
                    );
                let o11 = opq
                    && fw == self.canvas_w
                    && fh == self.canvas_h
                    && t.x.abs() <= 0.5
                    && t.y.abs() <= 0.5
                    && (t.width - cw).abs() <= 0.5
                    && (t.height - ch).abs() <= 0.5
                    && cl <= 1e-4
                    && cr <= 1e-4
                    && ct <= 1e-4
                    && cb <= 1e-4;

                if self.uniform_cache.len() < 16 {
                    self.uniform_cache.push((src_idx, fw, fh, u, opq, o11));
                }
                (u, opq, o11)
            };
            let is_first = self.draw_order_scratch.is_empty();

            match frame {
                SourceFrame::GpuShared { surface, seq, .. } => {
                    if self.ensure_shared_imported(&src.id, surface) {
                        if let Some(imported) = self.shared_tex_cache.get_mut(&surface.id) {
                            if imported.last_uniforms != Some(uniforms) {
                                self.queue.write_buffer(
                                    &imported.uniform_buf,
                                    0,
                                    bytemuck::bytes_of(&uniforms),
                                );
                                imported.last_uniforms = Some(uniforms);
                            }
                            self.fence_waits_scratch.push((surface.fence.id, *seq));
                            if is_first && is_opaque_full {
                                self.first_draw_opaque_full = true;
                                self.first_draw_1to1_opaque = is_1to1_opaque;
                            }
                            self.draw_order_scratch.push(DrawItem::Shared(surface.id));
                        }
                    }
                }
                SourceFrame::Cpu(cpu_frame) => {
                    self.upload_cpu_source_if_needed(&src.id, cpu_frame);
                    if let Some(cached) = self.cpu_cache.get_mut(&src.id) {
                        if cached.last_uniforms != Some(uniforms) {
                            self.queue.write_buffer(
                                &cached.uniform_buf,
                                0,
                                bytemuck::bytes_of(&uniforms),
                            );
                            cached.last_uniforms = Some(uniforms);
                        }
                        if is_first && is_opaque_full {
                            self.first_draw_opaque_full = true;
                            self.first_draw_1to1_opaque = is_1to1_opaque;
                        }
                        self.draw_order_scratch.push(DrawItem::Cpu(src_idx));
                    }
                }
            }
        }

        // Issue pure GPU-side fence waits so D3D12 reads only completed D3D11 frames (0 ms CPU!)
        if !self.fence_waits_scratch.is_empty() {
            let fences = &self.shared_fence_cache;
            let waits = &self.fence_waits_scratch;
            unsafe {
                self.device
                    .as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_dev| {
                        if let Some(dev) = hal_dev {
                            let raw_q = dev.raw_queue();
                            for &(fid, val) in waits {
                                if let Some(fence) = fences.get(&fid) {
                                    let _ = raw_q.Wait(fence, val);
                                }
                            }
                        }
                    });
            }
        }
    }

    fn encode_scene_pass(&self, sources: &[SourceConfig], encoder: &mut wgpu::CommandEncoder) {
        self.encode_scene_pass_target(sources, encoder, None);
    }

    fn encode_scene_pass_target(
        &self,
        sources: &[SourceConfig],
        encoder: &mut wgpu::CommandEncoder,
        direct_slot_idx: Option<usize>,
    ) {
        let target_view = match direct_slot_idx {
            Some(idx) => self
                .enc_import
                .as_ref()
                .and_then(|imp| imp.views.get(idx))
                .unwrap_or(&self.canvas_view),
            None => &self.canvas_view,
        };

        // When the bottom layer is an opaque full-canvas source, skip LoadOp::Clear AND use
        // blend-free `source_pipeline_opaque` (saves 66 MB/frame = 4 GB/s 4K60 VRAM traffic!).
        let load_op = if self.first_draw_opaque_full {
            wgpu::LoadOp::Load
        } else {
            wgpu::LoadOp::Clear(wgpu::Color {
                r: 0.04,
                g: 0.045,
                b: 0.055,
                a: 1.0,
            })
        };

        let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene-composite-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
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

        let mut using_opaque = self.first_draw_opaque_full;
        if self.first_draw_1to1_opaque {
            rpass.set_pipeline(&self.source_pipeline_1to1_opaque);
        } else if using_opaque {
            rpass.set_pipeline(&self.source_pipeline_opaque);
        } else {
            rpass.set_pipeline(&self.source_pipeline);
        }

        for (i, item) in self.draw_order_scratch.iter().enumerate() {
            if i == 1 && using_opaque {
                rpass.set_pipeline(&self.source_pipeline);
                using_opaque = false;
            }
            let verts = if i == 0 && self.first_draw_1to1_opaque {
                0..3
            } else {
                0..6
            };
            match *item {
                DrawItem::Shared(sid) => {
                    if let Some(imported) = self.shared_tex_cache.get(&sid) {
                        rpass.set_bind_group(0, &imported.bind_group, &[]);
                        rpass.draw(verts, 0..1);
                    }
                }
                DrawItem::Cpu(src_idx) => {
                    if let Some(cached) = self.cpu_cache.get(&sources[src_idx].id) {
                        rpass.set_bind_group(0, &cached.bind_group, &[]);
                        rpass.draw(verts, 0..1);
                    }
                }
            }
        }
    }

    /// Composite all visible sources directly onto `canvas_view` (shared zero-copy with egui!).
    /// When `want_nv12` is true (fallback SVT-AV1 / raw pipe path), uses double-buffered async NV12 readback.
    pub fn render_frame(
        &mut self,
        sources: &[SourceConfig],
        frames: &[(usize, SourceFrame)],
        want_nv12: bool,
        nv12_pool: Option<&ByteBufferPool>,
    ) -> Option<Vec<u8>> {
        self.ensure_canvas_texture_full();
        // Zero-shader DMA fast-path for live preview when 1 unfiltered full-canvas WGC source is active!
        if !want_nv12 {
            if let Some((sid, fence_id, seq)) = self.try_direct_copy_source(sources, frames) {
                let fences = &self.shared_fence_cache;
                unsafe {
                    self.device.as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_dev| {
                        if let Some(dev) = hal_dev {
                            if let Some(fence) = fences.get(&fence_id) {
                                let _ = dev.raw_queue().Wait(fence, seq);
                            }
                        }
                    });
                }
                if let Some(imported) = self.shared_tex_cache.get(&sid) {
                    let mut encoder =
                        self.device
                            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                                label: Some("kestrel-preview-dma-encoder"),
                            });
                    encoder.copy_texture_to_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &imported.texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::TexelCopyTextureInfo {
                            texture: &self.canvas_tex,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::Extent3d {
                            width: self.canvas_w,
                            height: self.canvas_h,
                            depth_or_array_layers: 1,
                        },
                    );
                    self.queue.submit(Some(encoder.finish()));
                    self.canvas_valid = true;
                    return None;
                }
            }
        }

        self.prepare_scene_draws(sources, frames);

        if want_nv12 && self.nv12.is_none() {
            let (nv12_bgl, _) = self
                .nv12_pipeline_state
                .get_or_insert_with(|| Self::create_nv12_pipeline(&self.device));
            self.nv12 = Some(Self::create_nv12_resources(
                &self.device,
                nv12_bgl,
                &self.canvas_view,
                self.canvas_w,
                self.canvas_h,
            ));
        }

        // Before reusing `slots[write_idx]`, harvest the completed frame submitted 2 frames ago!
        // Because it had 33ms on GPU, a non-blocking Poll finds it already mapped with 0 ms stall.
        let mut completed_nv12: Option<Vec<u8>> = None;
        let mut target_slot_idx: usize = 0;
        if want_nv12 {
            if let Some(ref mut nv12) = self.nv12 {
                target_slot_idx = nv12.write_idx;
                let slot = &mut nv12.slots[target_slot_idx];
                if slot.in_flight {
                    self.device.poll(wgpu::Maintain::Poll);
                    if !slot.ready.load(Ordering::Acquire) {
                        self.device.poll(wgpu::Maintain::Wait);
                    }
                    let slice = slot.buffer.slice(..);
                    let data = slice.get_mapped_range();
                    let byte_size = nv12.byte_size;

                    // Borrow recycled buffer from video pipe pool (zero 3+ MB malloc/zero-fill!)
                    let mut out = nv12_pool
                        .and_then(|p| p.lock().pop())
                        .unwrap_or_else(|| Vec::with_capacity(byte_size));
                    if out.capacity() < byte_size {
                        out.reserve(byte_size - out.len());
                    }
                    unsafe {
                        out.set_len(byte_size);
                        std::ptr::copy_nonoverlapping(data.as_ptr(), out.as_mut_ptr(), byte_size);
                    }
                    drop(data);
                    slot.buffer.unmap();
                    slot.in_flight = false;
                    slot.ready.store(false, Ordering::Relaxed);
                    completed_nv12 = Some(out);
                }
            }
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kestrel-frame-encoder"),
            });

        // 1. Main scene composite render pass (zero-copy directly into egui-bound canvas_view)
        self.encode_scene_pass(sources, &mut encoder);
        self.canvas_valid = true;

        // 2. Optional GPU RGBA -> NV12 compute pass + async copy into `slots[target_slot_idx]`
        if want_nv12 {
            if let (Some(ref nv12), Some((_, ref nv12_pipeline))) =
                (&self.nv12, &self.nv12_pipeline_state)
            {
                {
                    let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("nv12-convert-pass"),
                        timestamp_writes: None,
                    });
                    cpass.set_pipeline(nv12_pipeline);
                    cpass.set_bind_group(0, &nv12.bind_group, &[]);
                    let wg_x = (self.canvas_w / 4 + 15) / 16;
                    let wg_y = (self.canvas_h / 2 + 15) / 16;
                    cpass.dispatch_workgroups(wg_x, wg_y, 1);
                }
                encoder.copy_buffer_to_buffer(
                    &nv12.gpu_buf,
                    0,
                    &nv12.slots[target_slot_idx].buffer,
                    0,
                    nv12.byte_size as u64,
                );
            }
        }

        self.queue.submit(Some(encoder.finish()));

        // Kick off non-blocking async map for the freshly submitted slot (harvested 2 frames later!)
        if want_nv12 {
            if let Some(ref mut nv12) = self.nv12 {
                let slot = &mut nv12.slots[target_slot_idx];
                slot.ready.store(false, Ordering::Relaxed);
                let ready_flag = slot.ready.clone();
                slot.buffer.slice(..).map_async(wgpu::MapMode::Read, move |res| {
                    if res.is_ok() {
                        ready_flag.store(true, Ordering::Release);
                    }
                });
                slot.in_flight = true;
                nv12.write_idx = 1 - target_slot_idx;
            }
        }

        completed_nv12
    }
}

impl Drop for GpuCompositor {
    fn drop(&mut self) {
        self.device.poll(wgpu::Maintain::Wait);
        if let (Some(ref renderer), Some(tex_id)) = (&self.egui_renderer, self.registered_preview_id)
        {
            renderer.write().free_texture(&tex_id);
        }
        self.enc_import = None;
        self.shared_tex_cache.clear();
        self.cpu_cache.clear();
        self.nv12 = None;
        self.device.poll(wgpu::Maintain::Wait);
        self.shared_fence_cache.clear();
    }
}

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

/// RAII guard holding Windows 1ms multimedia timer resolution strictly while encoding is active.
struct TimerPeriodGuard;

impl TimerPeriodGuard {
    fn acquire() -> Self {
        unsafe {
            timeBeginPeriod(1);
        }
        Self
    }
}

impl Drop for TimerPeriodGuard {
    fn drop(&mut self) {
        unsafe {
            timeEndPeriod(1);
        }
    }
}

/// Zero-spin Windows high-resolution kernel timer (~0.5ms wake precision, 0% CPU wait),
/// plus hybrid sub-millisecond `sleep_precise_until` (~0.02ms jitter) while encoding.
struct HighResTimer {
    handle: Option<HANDLE>,
}

impl HighResTimer {
    fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .ok()
        };
        Self { handle }
    }

    fn sleep(&self, dur: Duration) {
        if dur.is_zero() {
            return;
        }
        if let Some(h) = self.handle {
            let ticks_100ns = -((dur.as_nanos() / 100) as i64).max(1);
            unsafe {
                if SetWaitableTimer(h, &ticks_100ns, 0, None, None, false).is_ok() {
                    WaitForSingleObject(h, INFINITE);
                    return;
                }
            }
        }
        thread::sleep(dur);
    }

    /// OBS-style hybrid pacer for active recording: kernel-sleeps until 0.5ms before `target`
    /// (measured Windows 11 high-res timer max overshoot is 481us, p50=408us), then trims the
    /// tiny tail with `spin_loop` — slashing median spin CPU by ~76% vs an 800us tail!
    fn sleep_precise_until(&self, target: Instant) {
        let now = Instant::now();
        if now >= target {
            return;
        }
        let remaining = target - now;
        const SPIN_TAIL: Duration = Duration::from_micros(500);
        if remaining > SPIN_TAIL {
            self.sleep(remaining - SPIN_TAIL);
        }
        while Instant::now() < target {
            std::hint::spin_loop();
        }
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

/// Background Compositor Engine driving Capture + GPU Compositing + Audio Sync + AV1 Encoding.
pub struct EngineThread {
    handle: Option<JoinHandle<()>>,
}

impl EngineThread {
    pub fn spawn(
        config: Arc<RwLock<AppConfig>>,
        runtime: Arc<SharedRuntime>,
        audio: Arc<AudioMixerEngine>,
        encoder: Arc<EncoderController>,
        shared_gpu: Option<SharedGpuContext>,
        preview_wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let handle = thread::Builder::new()
            .name("kestrel-engine".to_string())
            .spawn(move || {
                run_engine_loop(config, runtime, audio, encoder, shared_gpu, preview_wakeup);
            })
            .expect("Failed to spawn compositor engine thread");

        Self {
            handle: Some(handle),
        }
    }

    pub fn join(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run_engine_loop(
    config: Arc<RwLock<AppConfig>>,
    runtime: Arc<SharedRuntime>,
    audio: Arc<AudioMixerEngine>,
    encoder: Arc<EncoderController>,
    shared_gpu: Option<SharedGpuContext>,
    preview_wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    // Elevate frame-pacer thread slightly above normal (matching OBS video thread) so heavy
    // 100%-CPU games never preempt our 0.02ms 60 FPS ticks and induce recording micro-jitter.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }

    let (init_w, init_h) = {
        let cfg = config.read();
        (cfg.video.canvas_width, cfg.video.canvas_height)
    };

    let mut compositor = match GpuCompositor::new(init_w, init_h, shared_gpu) {
        Ok(c) => {
            runtime.stats.write().gpu_adapter_name = c.adapter_name.clone();
            *runtime.preview_texture_id.write() = c.preview_texture_id();
            *runtime.projector_canvas_view.write() = Some(c.projector_view_snapshot());
            runtime.notify_ui_dirty();
            c
        }
        Err(e) => {
            log::error!("Failed to initialize GPU compositor: {e:#}");
            runtime.set_status(format!("GPU init failed: {e}"), true);
            return;
        }
    };

    let timer = HighResTimer::new();
    let mut capture = CaptureManager::new(runtime.capture_fps_cap.clone());

    let mut cached_rev = 0u64;
    let mut active_sources: Vec<SourceConfig> = Vec::new();
    let mut last_dims: Vec<(u32, u32)> = Vec::new();
    let mut target_w = init_w;
    let mut target_h = init_h;
    let mut target_fps = 60u32;
    let mut preview_enabled = true;

    let mut last_rendered_rev = 0u64;
    let mut last_rendered_seqs: Vec<(usize, u64)> = Vec::new();
    let mut was_encoding = false;
    let mut prev_tick_was_dirty = false;
    let mut timer_period_guard: Option<TimerPeriodGuard> = None;
    let mut nv12_pool: Option<ByteBufferPool> = None;
    let mut zero_copy_export: Option<Arc<ZeroCopyEncExport>> = None;

    // 3-slot reusable audio ring aligns audio with our 2-frame async NV12 GPU readback (0.0ms A/V sync, 0 allocs!)
    let mut audio_ring: [[Vec<f32>; NUM_AUDIO_TRACKS]; 3] =
        std::array::from_fn(|_| std::array::from_fn(|_| Vec::with_capacity(3200)));
    let mut audio_write_slot: usize = 0;
    let mut audio_read_slot: usize = 0;
    let mut audio_queued: usize = 0;
    // Zero-copy audio batch accumulator (flushes every 4 ticks = ~66ms -> 4x fewer pipe syscalls & wakeups!)
    let mut zc_audio_batch: [Vec<f32>; NUM_AUDIO_TRACKS] =
        std::array::from_fn(|_| Vec::with_capacity(8192));
    let mut zc_audio_batch_ticks: u32 = 0;
    let mut enc_audio_mask: u8 = 0;

    let mut fps_counter: u32 = 0;
    let mut rendered_in_window: bool = false;
    let mut last_render_ms: f32 = 0.0;
    let mut fps_window_start = Instant::now();
    // OBS-style 2.0s rolling window (4 x 500ms buckets) eliminates ±0.5..1.5 FPS boundary wobble
    let mut fps_buckets: [(u32, f64); 4] = [(0, 0.0); 4];
    let mut fps_bucket_idx: usize = 0;
    let mut fps_buckets_filled: usize = 0;
    let mut fps_last_target: u32 = 0;
    let mut sample_accum: u64 = 0;
    let mut last_sync = Instant::now() - Duration::from_secs(10);
    let mut next_tick = Instant::now();

    let mut frames_scratch: Vec<(usize, SourceFrame)> = Vec::with_capacity(8);
    let mut seqs_scratch: Vec<(usize, u64)> = Vec::with_capacity(8);
    let mut was_ui_visible = false;
    let mut was_projector_open = false;
    let mut unfocused_preview_toggle = false;
    let mut preview_catchup_needed = false;
    let mut last_stored_cap: u32 = u32::MAX;
    let mut last_stored_audio_active: Option<bool> = None;
    let mut last_reported_fps_key: (u32, u32) = (u32::MAX, u32::MAX);
    let mut last_published_canvas_gen: u64 = compositor.canvas_view_gen();

    while !runtime.is_shutdown() {
        let rev = runtime.config_revision.load(Ordering::Relaxed);
        if rev != cached_rev {
            let cfg = config.read();
            active_sources = cfg
                .active_scene()
                .map(|s| s.sources.clone())
                .unwrap_or_default();
            target_w = cfg.video.canvas_width;
            target_h = cfg.video.canvas_height;
            target_fps = cfg.video.fps.clamp(15, 240);
            preview_enabled = cfg.video.preview_enabled;
            drop(cfg);
            last_dims.clear();
            last_dims.resize(active_sources.len(), (0, 0));
            frames_scratch.clear();
            compositor.prune_removed_sources(&active_sources);
            cached_rev = rev;
            last_sync = Instant::now() - Duration::from_secs(10);
        }

        let is_encoding = encoder.is_active();
        let ui_visible = runtime.ui_visible.load(Ordering::Relaxed);
        let projector_open = runtime.projector_open.load(Ordering::Relaxed);
        let projector_just_opened = projector_open && !was_projector_open;
        was_projector_open = projector_open;
        let preview_active = (ui_visible && preview_enabled) || projector_open;
        let preview_just_shown = (preview_active && !was_ui_visible) || projector_just_opened;
        was_ui_visible = preview_active;

        // While encoding, pass cap=240 so WGC uses its 3.0ms floor and captures EVERY 138 Hz G-Sync /
        // 144 Hz / 240 Hz refresh (eliminating 138/3 = 46 FPS beat duplicates!), while idle preview
        // stays capped at target_fps and minimized idle pauses WGC (0).
        let desired_cap = if is_encoding {
            target_fps.saturating_mul(4).clamp(240, 360)
        } else if preview_active {
            target_fps
        } else {
            0
        };
        if desired_cap != last_stored_cap {
            runtime.capture_fps_cap.store(desired_cap, Ordering::Relaxed);
            capture.notify_cap_changed();
            last_stored_cap = desired_cap;
        }
        let desired_audio_active = is_encoding || ui_visible;
        if last_stored_audio_active != Some(desired_audio_active) {
            runtime.set_audio_active(desired_audio_active);
            last_stored_audio_active = Some(desired_audio_active);
        }

        let just_started_encoding = !was_encoding && is_encoding;
        if was_encoding && !is_encoding {
            timer_period_guard = None;
            compositor.release_zero_copy_enc();
            compositor.release_nv12_if_idle();
            zero_copy_export = None;
            nv12_pool = None;
            audio_write_slot = 0;
            audio_read_slot = 0;
            audio_queued = 0;
            for b in &mut zc_audio_batch {
                b.clear();
            }
            zc_audio_batch_ticks = 0;
            enc_audio_mask = 0;
            sample_accum = 0;
            next_tick = Instant::now();
        } else if !was_encoding && is_encoding {
            timer_period_guard = Some(TimerPeriodGuard::acquire());
            prev_tick_was_dirty = false;
            zero_copy_export = encoder.zero_copy_export();
            enc_audio_mask = encoder.active_audio_track_mask();
            nv12_pool = if zero_copy_export.is_none() {
                encoder.video_buffer_pool()
            } else {
                None
            };
            audio_write_slot = 0;
            audio_read_slot = 0;
            audio_queued = 0;
            for b in &mut zc_audio_batch {
                b.clear();
            }
            zc_audio_batch_ticks = 0;
            sample_accum = 0;
            audio.flush_rings();
            next_tick = Instant::now();
        }
        was_encoding = is_encoding;

        if !is_encoding && !ui_visible && !projector_open {
            // Release pinned WGC surfaces, D3D12 shared imports, and park `canvas_tex` at 64x64
            // immediately on minimize so games get every megabyte of VRAM while idle!
            if !frames_scratch.is_empty() {
                frames_scratch.clear();
                last_rendered_seqs.clear();
            }
            compositor.release_shared_imports_if_unused();
            compositor.park_canvas_texture_if_unused();
            let cur_canvas_gen = compositor.canvas_view_gen();
            if cur_canvas_gen != last_published_canvas_gen {
                *runtime.projector_canvas_view.write() = Some(compositor.projector_view_snapshot());
                last_published_canvas_gen = cur_canvas_gen;
            }
            // Event-driven kernel park (0.5 wakes/sec max, <0.05ms instant wake on hotkey, restore, or shutdown!)
            runtime.wait_engine_idle(Duration::from_secs(2), || {
                encoder.is_active()
                    || runtime.ui_visible.load(Ordering::Acquire)
                    || runtime.projector_open.load(Ordering::Acquire)
                    || runtime.is_shutdown()
            });
            next_tick = Instant::now();
            fps_counter = 0;
            fps_window_start = next_tick;
            fps_bucket_idx = 0;
            fps_buckets_filled = 0;
            continue;
        }

        let loop_fps = target_fps;

        if preview_just_shown || just_started_encoding {
            last_sync = Instant::now() - Duration::from_secs(10);
        }
        if (is_encoding || preview_active) && last_sync.elapsed() >= Duration::from_secs(1) {
            capture.sync_sources(&active_sources);
            last_sync = Instant::now();
        }

        if compositor.ensure_canvas_size(target_w, target_h, preview_active) {
            runtime.notify_ui_dirty();
        }

        let frame_start = Instant::now();

        // Fast idle skip when Preview is OFF and not encoding: release pinned WGC surface refs,
        // D3D12 shared imports, and park `canvas_tex` at 64x64 (0% GPU, ~0% CPU, -33 MB VRAM @ 4K!).
        let (scene_dirty, did_render) = if !is_encoding && !preview_active {
            if !frames_scratch.is_empty() {
                frames_scratch.clear();
                last_rendered_seqs.clear();
            }
            compositor.release_shared_imports_if_unused();
            compositor.park_canvas_texture_if_unused();
            (false, false)
        } else {
            // Lock-free fast-path when desktop is static (works BOTH idle AND while recording!):
            // skips WGC RwLock reads and Arc<SharedGpuSurface> refcount bumps every unchanged tick!
            seqs_scratch.clear();
            let mut fast_unchanged = !preview_just_shown
                && rev == last_rendered_rev
                && !last_rendered_seqs.is_empty()
                && !frames_scratch.is_empty();
            if fast_unchanged {
                for (idx, src) in active_sources.iter().enumerate() {
                    if src.visible {
                        if let Some(s) = capture.latest_seq(&src.id) {
                            seqs_scratch.push((idx, s));
                        }
                    }
                }
                if seqs_scratch != last_rendered_seqs {
                    fast_unchanged = false;
                } else if is_encoding && prev_tick_was_dirty {
                    // Zero-duplicate arrival-snap (0% CPU kernel wait): during active gameplay, if a
                    // brand-new WGC frame is <3.2ms away from landing on this tick boundary, catch it
                    // cleanly instead of emitting a duplicate frame!
                    let snap_deadline = frame_start + Duration::from_micros(3200);
                    let woke = capture.wait_for_frame_until(snap_deadline, || {
                        seqs_scratch.clear();
                        for (idx, src) in active_sources.iter().enumerate() {
                            if src.visible {
                                if let Some(s) = capture.latest_seq(&src.id) {
                                    seqs_scratch.push((idx, s));
                                }
                            }
                        }
                        seqs_scratch != last_rendered_seqs
                    });
                    if woke {
                        fast_unchanged = false;
                    }
                }
            }

            if !fast_unchanged {
                frames_scratch.clear();
                seqs_scratch.clear();
                for (idx, src) in active_sources.iter().enumerate() {
                    if src.visible {
                        if let Some(f) = capture.get_frame(&src.id) {
                            let dims = f.dims();
                            if last_dims[idx] != dims {
                                last_dims[idx] = dims;
                                runtime
                                    .source_native_sizes
                                    .write()
                                    .insert(src.id.clone(), dims);
                            }
                            seqs_scratch.push((idx, f.seq()));
                            frames_scratch.push((idx, f));
                        }
                    }
                }

                // Adaptive Nearest-Neighbor Temporal Sampling (strict CFR 60/1, 0% CPU kernel wait!):
                // Pick the topmost active GPU source (index 0 = topmost layer in painter's order).
                if is_encoding && prev_tick_was_dirty {
                    if let Some((primary_idx, primary_seq, captured_at, interval_us)) = frames_scratch
                        .iter()
                        .find_map(|(i, f)| f.timing().map(|(t, iv)| (*i, f.seq(), t, iv)))
                    {
                        if (3_000..=18_000).contains(&interval_us) {
                            let t_period = Duration::from_micros(interval_us as u64);
                            let half_period = t_period / 2;
                            let age = frame_start.saturating_duration_since(captured_at);
                            if age > half_period && age < t_period + Duration::from_millis(2) {
                                let max_wait = (t_period.saturating_sub(age)
                                    + Duration::from_micros(800))
                                .min(age)
                                .min(Duration::from_micros(4500));
                                if max_wait >= Duration::from_micros(300) {
                                    let src_id = &active_sources[primary_idx].id;
                                    let snap_deadline = frame_start + max_wait;
                                    let woke = capture.wait_for_frame_until(snap_deadline, || {
                                        capture
                                            .latest_seq(src_id)
                                            .is_some_and(|s| s != primary_seq)
                                    });
                                    if woke {
                                        if let Some(newer) = capture.get_frame(src_id) {
                                            let new_seq = newer.seq();
                                            if let Some(slot) = frames_scratch
                                                .iter_mut()
                                                .find(|(i, _)| *i == primary_idx)
                                            {
                                                slot.1 = newer;
                                            }
                                            if let Some(s_slot) = seqs_scratch
                                                .iter_mut()
                                                .find(|(i, _)| *i == primary_idx)
                                            {
                                                s_slot.1 = new_seq;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let sd = !fast_unchanged
                && (rev != last_rendered_rev
                    || seqs_scratch != last_rendered_seqs
                    || preview_just_shown);
            (sd, is_encoding || (preview_active && sd))
        };
        prev_tick_was_dirty = scene_dirty;

        let ui_focused = runtime.ui_focused.load(Ordering::Acquire);
        let throttle_unfocused_preview =
            is_encoding && preview_active && !ui_focused && !projector_open && target_fps > 30;
        let update_preview_canvas = if !preview_active {
            preview_catchup_needed = false;
            false
        } else if throttle_unfocused_preview && !preview_just_shown && rev == last_rendered_rev {
            unfocused_preview_toggle = !unfocused_preview_toggle;
            unfocused_preview_toggle
        } else {
            true
        };

        let mut nv12_opt: Option<Vec<u8>> = None;
        if did_render {
            last_rendered_rev = rev;
            last_rendered_seqs.clear();
            last_rendered_seqs.extend_from_slice(&seqs_scratch);

            if is_encoding {
                if let Some(ref zc) = zero_copy_export {
                    let sent = compositor.render_frame_zero_copy(
                        &active_sources,
                        &frames_scratch,
                        zc,
                        scene_dirty,
                        preview_active,
                        update_preview_canvas,
                    );
                    if !sent {
                        encoder.note_dropped_frame();
                    }
                } else {
                    nv12_opt = compositor.render_frame(
                        &active_sources,
                        &frames_scratch,
                        true,
                        nv12_pool.as_ref(),
                    );
                }
            } else {
                compositor.render_frame(&active_sources, &frames_scratch, false, None);
            }
        }

        // Keep `projector_canvas_view` strictly in sync whenever `canvas_tex` resizes/parks/restores!
        let cur_canvas_gen = compositor.canvas_view_gen();
        if cur_canvas_gen != last_published_canvas_gen {
            *runtime.projector_canvas_view.write() = Some(compositor.projector_view_snapshot());
            last_published_canvas_gen = cur_canvas_gen;
        }

        sample_accum += 48_000;
        let stereo_frames = (sample_accum / (loop_fps as u64)) as usize;
        sample_accum %= loop_fps as u64;

        if is_encoding {
            if zero_copy_export.is_some() {
                // Zero-copy NVENC has 0-frame readback delay — mix directly into 4-tick batch (~66ms)
                // with zero intermediate ring copy and only active tracks touched!
                audio.mix_tracks_append_into(stereo_frames, enc_audio_mask, &mut zc_audio_batch);
                zc_audio_batch_ticks += 1;
                if zc_audio_batch_ticks >= 4 {
                    encoder.push_audio_only(&zc_audio_batch);
                    for b in &mut zc_audio_batch {
                        b.clear();
                    }
                    zc_audio_batch_ticks = 0;
                }
            } else {
                // Fallback async NV12 readback has a 2-frame ring delay — pair with matching audio slot
                audio.mix_tracks_into(stereo_frames, Some(&mut audio_ring[audio_write_slot]));
                audio_write_slot = (audio_write_slot + 1) % 3;
                audio_queued = (audio_queued + 1).min(3);

                if let Some(nv12) = nv12_opt {
                    if audio_queued > 0 {
                        encoder.push_av_frame(nv12, &audio_ring[audio_read_slot]);
                        audio_read_slot = (audio_read_slot + 1) % 3;
                        audio_queued -= 1;
                    }
                }
            }
        } else {
            audio.mix_tracks_into(stereo_frames, None);
        }

        // Handle one-shot "Save Preview Screenshot" requests immediately after compositing!
        let pending_shot = runtime.pending_screenshot_dir.lock().take();
        if let Some(out_dir) = pending_shot {
            if frames_scratch.is_empty() {
                for (idx, src) in active_sources.iter().enumerate() {
                    if src.visible {
                        if let Some(f) = capture.get_frame(&src.id) {
                            frames_scratch.push((idx, f));
                        }
                    }
                }
            }
            compositor.save_canvas_screenshot_async(
                &active_sources,
                &frames_scratch,
                out_dir,
                runtime.clone(),
            );
        }

        if preview_active {
            if !update_preview_canvas {
                if scene_dirty {
                    preview_catchup_needed = true;
                }
            } else if scene_dirty || preview_catchup_needed {
                preview_catchup_needed = false;
                if let Some(ref wake) = preview_wakeup {
                    wake();
                }
            }
        }

        let elapsed_ms = frame_start.elapsed().as_secs_f32() * 1000.0;
        if did_render {
            rendered_in_window = true;
            last_render_ms = elapsed_ms;
        }
        fps_counter += 1;

        if fps_last_target != loop_fps {
            fps_last_target = loop_fps;
            fps_counter = 0;
            fps_window_start = Instant::now();
            fps_bucket_idx = 0;
            fps_buckets_filled = 0;
        }
        let win_elapsed = fps_window_start.elapsed();
        if win_elapsed >= Duration::from_millis(500) {
            fps_buckets[fps_bucket_idx] = (fps_counter, win_elapsed.as_secs_f64());
            fps_bucket_idx = (fps_bucket_idx + 1) % fps_buckets.len();
            if fps_buckets_filled < fps_buckets.len() {
                fps_buckets_filled += 1;
            }
            let (total_frames, total_secs) = fps_buckets[..fps_buckets_filled]
                .iter()
                .fold((0u32, 0.0f64), |acc, &(f, s)| (acc.0 + f, acc.1 + s));
            let rolling_fps = if total_secs > 0.0 {
                (total_frames as f64 / total_secs) as f32
            } else {
                loop_fps as f32
            };
            // Snap tiny OS timer / frame-boundary wobble to exact target FPS so the OBS-style
            // readout stays steady at 60.00 / 60.00 FPS (and avoids unnecessary UI redraws!),
            // while real drops beyond threshold still show accurately.
            let target_f = loop_fps as f32;
            let snap_tol = if !is_encoding && !rendered_in_window {
                0.6
            } else {
                0.35
            };
            let measured_fps = if (rolling_fps - target_f).abs() <= snap_tol {
                target_f
            } else {
                rolling_fps
            };
            let reported_ms = if rendered_in_window { last_render_ms } else { 0.0 };
            let new_fps_key = (
                (measured_fps * 10.0).round() as u32,
                (reported_ms * 10.0).round() as u32,
            );
            let mut stats = runtime.stats.write();
            stats.compositor_fps = measured_fps;
            stats.compositor_frame_ms = reported_ms;
            drop(stats);
            if new_fps_key != last_reported_fps_key {
                last_reported_fps_key = new_fps_key;
                runtime.telemetry_seq.fetch_add(1, Ordering::Relaxed);
            }
            fps_counter = 0;
            rendered_in_window = false;
            fps_window_start = Instant::now();
        }

        // Always maintain full target_fps studio clock while visible or encoding so:
        // - Turning Preview OFF stays locked at 60.0 FPS (0.0 ms GPU work) instead of dropping to 15 FPS,
        // - Audio VU meters remain smooth at 60 Hz, and
        // - WASAPI rings drain at exact 48 kHz with zero pre-recording audio backlog.
        // (When minimized/occluded and idle, the deep 100ms sleep above pauses both WGC & audio at ~0% CPU.)
        let tick_dur = Duration::from_secs_f64(1.0 / (loop_fps as f64));
        // Avoid bursting back-to-back frames after one-time Frame-0 DX12 texture imports!
        if just_started_encoding {
            next_tick = Instant::now();
        }
        next_tick += tick_dur;
        let now = Instant::now();
        if next_tick > now {
            if is_encoding {
                timer.sleep_precise_until(next_tick);
            } else {
                timer.sleep(next_tick - now);
            }
        } else if now - next_tick > tick_dur * 2 {
            next_tick = now;
        }
    }

    drop(timer_period_guard);
    *runtime.projector_canvas_view.write() = None;
    *runtime.preview_texture_id.write() = None;
    capture.stop_all();
    encoder.shutdown();
}
