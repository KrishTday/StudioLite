use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};

/// Reusable byte-buffer pool for CPU fallback capture paths.
pub type FrameBufferPool = Arc<Mutex<Vec<Vec<u8>>>>;

/// Zero-copy GPU texture shared from D3D11 (WGC) to D3D12 (wgpu) via NT handles + GPU fence.
/// Dropping closes the texture NT handle (D3D12 duplicates its own reference on OpenSharedHandle).
#[derive(Debug)]
pub struct SharedGpuSurface {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    /// NT handle to shared BGRA8 D3D11/D3D12 texture in VRAM
    pub tex_handle: isize,
    /// Shared fence owner (keeps the fence NT handle alive as long as any surface references it)
    pub fence: Arc<SharedGpuFence>,
    /// Non-zero while D3D12 compositing or NVENC is actively reading this surface;
    /// WGC automatically skips busy slots so it can never overwrite an in-flight frame!
    pub nvenc_in_use: AtomicU32,
}

/// RAII guard incrementing `SharedGpuSurface::nvenc_in_use` on acquire and decrementing on drop.
/// Guarantees WGC never overwrites a shared surface while D3D12 or NVENC is reading it, with
/// zero risk of counter leaks on error, drop, or shutdown paths.
pub struct WgcSurfaceGuard(pub Arc<SharedGpuSurface>);

impl WgcSurfaceGuard {
    #[inline]
    pub fn acquire(surface: Arc<SharedGpuSurface>) -> Self {
        surface.nvenc_in_use.fetch_add(1, Ordering::AcqRel);
        Self(surface)
    }
}

impl Drop for WgcSurfaceGuard {
    #[inline]
    fn drop(&mut self) {
        self.0.nvenc_in_use.fetch_sub(1, Ordering::Release);
    }
}

impl Drop for SharedGpuSurface {
    fn drop(&mut self) {
        if self.tex_handle != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(self.tex_handle as *mut _));
            }
        }
    }
}

/// Shared D3D11/D3D12 GPU synchronization fence NT handle.
#[derive(Debug)]
pub struct SharedGpuFence {
    pub id: u64,
    pub handle: isize,
}

impl Drop for SharedGpuFence {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(self.handle as *mut _));
            }
        }
    }
}

/// Captured BGRA frame residing in CPU memory (Image/Color sources or non-DX12 fallback).
#[derive(Debug)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed BGRA8 pixels (4 bytes/pixel)
    pub data: Vec<u8>,
    pub seq: u64,
    pool: Option<FrameBufferPool>,
}

impl CapturedFrame {
    pub fn new(width: u32, height: u32, data: Vec<u8>, seq: u64) -> Self {
        Self {
            width,
            height,
            data,
            seq,
            pool: None,
        }
    }

    #[allow(dead_code)]
    pub fn new_pooled(
        width: u32,
        height: u32,
        data: Vec<u8>,
        seq: u64,
        pool: FrameBufferPool,
    ) -> Self {
        Self {
            width,
            height,
            data,
            seq,
            pool: Some(pool),
        }
    }
}

impl Drop for CapturedFrame {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            let buf = std::mem::take(&mut self.data);
            if buf.capacity() > 0 {
                let mut guard = pool.lock();
                if guard.len() < 3 {
                    guard.push(buf);
                }
            }
        }
    }
}

/// Unified source frame: either zero-copy GPU VRAM handle (WGC) or CPU buffer (Image/Color).
#[derive(Debug, Clone)]
pub enum SourceFrame {
    GpuShared {
        surface: Arc<SharedGpuSurface>,
        seq: u64,
        /// Monotonic capture timestamp when WGC received this frame (used for nearest-neighbor temporal sampling)
        captured_at: Instant,
        /// Smoothed WGC source frame interval in microseconds (0 when static/unknown)
        frame_interval_us: u32,
    },
    Cpu(Arc<CapturedFrame>),
}

impl SourceFrame {
    pub fn dims(&self) -> (u32, u32) {
        match self {
            Self::GpuShared { surface, .. } => (surface.width, surface.height),
            Self::Cpu(f) => (f.width, f.height),
        }
    }

    pub fn seq(&self) -> u64 {
        match self {
            Self::GpuShared { seq, .. } => *seq,
            Self::Cpu(f) => f.seq,
        }
    }

    #[inline]
    pub fn timing(&self) -> Option<(Instant, u32)> {
        match self {
            Self::GpuShared {
                captured_at,
                frame_interval_us,
                ..
            } => Some((*captured_at, *frame_interval_us)),
            Self::Cpu(_) => None,
        }
    }
}

/// Live audio meter readings for a single audio source (in dBFS, -60.0 ..= 0.0).
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioMeterLevel {
    pub peak_l_db: f32,
    pub peak_r_db: f32,
    #[allow(dead_code)]
    pub rms_l_db: f32,
    #[allow(dead_code)]
    pub rms_r_db: f32,
    pub peak_hold_l_db: f32,
    pub peak_hold_r_db: f32,
    pub active: bool,
}

/// Live telemetry shown in the status bar.
#[derive(Debug, Clone)]
pub struct TelemetryStats {
    pub compositor_fps: f32,
    pub compositor_frame_ms: f32,
    pub gpu_adapter_name: String,
    pub is_recording: bool,
    pub recording_started_at: Option<Instant>,
    pub recording_bytes_written: u64,
    pub is_replay_running: bool,
    pub replay_buffered_secs: f32,
    pub replay_buffered_bytes: u64,
    pub encoded_bitrate_kbps: f32,
    pub dropped_frames: u64,
    pub last_status_message: String,
    pub last_status_is_error: bool,
    pub last_saved_file: Option<String>,
}

/// Lightweight Copy-only numeric telemetry snapshot for zero-allocation 60 FPS UI rendering.
#[derive(Debug, Clone, Copy, Default)]
pub struct TelemetrySnapshot {
    pub compositor_fps: f32,
    pub is_recording: bool,
    pub recording_started_at: Option<Instant>,
    pub is_replay_running: bool,
    pub replay_buffered_secs: f32,
    pub replay_buffered_bytes: u64,
    pub encoded_bitrate_kbps: f32,
    pub dropped_frames: u64,
}

impl TelemetryStats {
    pub fn snapshot(&self) -> TelemetrySnapshot {
        TelemetrySnapshot {
            compositor_fps: self.compositor_fps,
            is_recording: self.is_recording,
            recording_started_at: self.recording_started_at,
            is_replay_running: self.is_replay_running,
            replay_buffered_secs: self.replay_buffered_secs,
            replay_buffered_bytes: self.replay_buffered_bytes,
            encoded_bitrate_kbps: self.encoded_bitrate_kbps,
            dropped_frames: self.dropped_frames,
        }
    }
}

impl Default for TelemetryStats {
    fn default() -> Self {
        Self {
            compositor_fps: 0.0,
            compositor_frame_ms: 0.0,
            gpu_adapter_name: "Initializing GPU...".to_string(),
            is_recording: false,
            recording_started_at: None,
            recording_bytes_written: 0,
            is_replay_running: false,
            replay_buffered_secs: 0.0,
            replay_buffered_bytes: 0,
            encoded_bitrate_kbps: 0.0,
            dropped_frames: 0,
            last_status_message: String::new(),
            last_status_is_error: false,
            last_saved_file: None,
        }
    }
}

/// Shared runtime state across capture, compositor, audio, encoder, and UI threads.
pub struct SharedRuntime {
    /// Zero-copy native GPU texture registered directly with egui_wgpu::Renderer
    pub preview_texture_id: RwLock<Option<egui::TextureId>>,
    /// Zero-copy sRGB TextureView of the live composited canvas for Preview Projector windows: (gen, view, w, h)
    pub projector_canvas_view: RwLock<Option<(u64, wgpu::TextureView, u32, u32)>>,
    /// True while a Preview Projector window is open (keeps live GPU canvas fresh even if main window is hidden)
    pub projector_open: AtomicBool,
    /// One-shot screenshot request: `Some(output_dir)` triggers a fast off-thread PNG capture of `canvas_tex`
    pub pending_screenshot_dir: Mutex<Option<String>>,
    pub stats: RwLock<TelemetryStats>,
    pub audio_meters: RwLock<HashMap<String, AudioMeterLevel>>,
    pub source_native_sizes: RwLock<HashMap<String, (u32, u32)>>,
    pub config_revision: AtomicU64,
    /// Incremented whenever displayed telemetry/status actually changes (eliminates 2 Hz idle UI redraws!)
    pub telemetry_seq: AtomicU64,
    pub capture_fps_cap: Arc<AtomicU32>,
    pub audio_active: Arc<AtomicBool>,
    pub audio_wake: Arc<(Mutex<u64>, Condvar)>,
    pub has_audible_signal: AtomicBool,
    pub shutdown: AtomicBool,
    pub ui_visible: AtomicBool,
    pub ui_focused: AtomicBool,
    engine_wake: (Mutex<u64>, Condvar),
    hotkey_thread_id: AtomicU32,
    ui_wakeup: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl SharedRuntime {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            preview_texture_id: RwLock::new(None),
            projector_canvas_view: RwLock::new(None),
            projector_open: AtomicBool::new(false),
            pending_screenshot_dir: Mutex::new(None),
            stats: RwLock::new(TelemetryStats::default()),
            audio_meters: RwLock::new(HashMap::new()),
            source_native_sizes: RwLock::new(HashMap::new()),
            config_revision: AtomicU64::new(1),
            telemetry_seq: AtomicU64::new(1),
            capture_fps_cap: Arc::new(AtomicU32::new(60)),
            audio_active: Arc::new(AtomicBool::new(true)),
            audio_wake: Arc::new((Mutex::new(0), Condvar::new())),
            has_audible_signal: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            ui_visible: AtomicBool::new(true),
            ui_focused: AtomicBool::new(true),
            engine_wake: (Mutex::new(0), Condvar::new()),
            hotkey_thread_id: AtomicU32::new(0),
            ui_wakeup: OnceLock::new(),
        })
    }

    /// Wake the idle compositor/engine thread immediately (zero-latency hotkey, restore, or shutdown).
    pub fn wake_engine(&self) {
        let (lock, cv) = &self.engine_wake;
        let mut seq = lock.lock();
        *seq = seq.wrapping_add(1);
        cv.notify_all();
    }

    /// Kernel-park the idle compositor/engine thread until `should_wake()` becomes true or `max_wait` elapses.
    /// Race-free: checks `should_wake()` while holding the wake mutex before sleeping.
    pub fn wait_engine_idle(&self, max_wait: Duration, mut should_wake: impl FnMut() -> bool) {
        let (lock, cv) = &self.engine_wake;
        let mut guard = lock.lock();
        if should_wake() {
            return;
        }
        let _ = cv.wait_for(&mut guard, max_wait);
    }

    /// Update `audio_active` and immediately wake all paused WASAPI capture threads when activating.
    pub fn set_audio_active(&self, active: bool) {
        self.audio_active.store(active, Ordering::Release);
        if active {
            self.wake_audio();
        }
    }

    /// Wake all sleeping WASAPI capture threads immediately.
    pub fn wake_audio(&self) {
        let (lock, cv) = &*self.audio_wake;
        let mut seq = lock.lock();
        *seq = seq.wrapping_add(1);
        cv.notify_all();
    }

    pub fn set_ui_visible(&self, visible: bool) {
        let prev = self.ui_visible.swap(visible, Ordering::AcqRel);
        if visible && !prev {
            self.wake_engine();
        }
    }

    pub fn set_ui_focused(&self, focused: bool) {
        self.ui_focused.store(focused, Ordering::Release);
    }

    pub fn set_projector_open(&self, open: bool) {
        let prev = self.projector_open.swap(open, Ordering::AcqRel);
        if open && !prev {
            self.wake_engine();
        }
    }

    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.wake_engine();
        self.wake_audio();
    }

    pub fn request_screenshot(&self, output_dir: String) {
        *self.pending_screenshot_dir.lock() = Some(output_dir);
    }

    pub fn set_hotkey_thread_id(&self, tid: u32) {
        self.hotkey_thread_id.store(tid, Ordering::Release);
    }

    pub fn wake_hotkeys(&self, quit: bool) {
        let tid = self.hotkey_thread_id.load(Ordering::Acquire);
        if tid != 0 {
            let msg = if quit { WM_APP + 2 } else { WM_APP + 1 };
            unsafe {
                let _ = PostThreadMessageW(tid, msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn set_ui_wakeup(&self, wakeup: impl Fn() + Send + Sync + 'static) {
        let _ = self.ui_wakeup.set(Box::new(wakeup));
    }

    pub fn notify_ui_dirty(&self) {
        self.telemetry_seq.fetch_add(1, Ordering::Relaxed);
        if let Some(cb) = self.ui_wakeup.get() {
            cb();
        }
    }

    pub fn bump_config_revision(&self) {
        self.config_revision.fetch_add(1, Ordering::Relaxed);
        self.notify_ui_dirty();
        self.wake_hotkeys(false);
        self.wake_engine();
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }

    pub fn set_status(&self, msg: impl Into<String>, is_error: bool) {
        {
            let mut s = self.stats.write();
            s.last_status_message = msg.into();
            s.last_status_is_error = is_error;
        }
        self.notify_ui_dirty();
    }
}
