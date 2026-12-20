use crate::state::{SharedGpuFence, SharedGpuSurface, SourceFrame};
use anyhow::{anyhow, Context, Result};
use parking_lot::{Condvar, Mutex, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{factory, Interface, PCWSTR};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{GENERIC_ALL, HWND};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4,
    ID3D11Fence, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FENCE_FLAG_SHARED, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIResource1};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

static SHARED_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Zero-overhead event wakeup signaled by WGC the instant a new GPU frame is published.
/// When no thread is waiting (the 95%+ common case), WGC performs a single atomic load
/// with zero mutex contention; when the compositor is waiting for a nearer frame, it sleeps
/// at 0% CPU and wakes in ~10-25us upon frame arrival.
pub struct FrameWakeup {
    waiters: AtomicU32,
    mu: Mutex<u64>,
    cv: Condvar,
}

impl FrameWakeup {
    pub fn new() -> Self {
        Self {
            waiters: AtomicU32::new(0),
            mu: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    #[inline]
    pub fn notify_if_waiting(&self) {
        if self.waiters.load(Ordering::SeqCst) > 0 {
            let mut gen = self.mu.lock();
            *gen = gen.wrapping_add(1);
            self.cv.notify_all();
        }
    }

    /// Sleeps at 0% CPU until `pred()` returns true or `deadline` elapses.
    /// Returns true if `pred()` became true before `deadline`.
    pub fn wait_until<F: FnMut() -> bool>(&self, deadline: Instant, mut pred: F) -> bool {
        if pred() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        self.waiters.fetch_add(1, Ordering::SeqCst);
        let mut guard = self.mu.lock();
        let mut matched = pred();
        while !matched {
            if self.cv.wait_until(&mut guard, deadline).timed_out() {
                matched = pred();
                break;
            }
            matched = pred();
        }
        drop(guard);
        self.waiters.fetch_sub(1, Ordering::Relaxed);
        matched
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WgcTarget {
    Monitor(isize),
    Window(isize),
}

#[derive(Debug, Clone, Copy)]
enum WgcCtrlMsg {
    Stop,
    RefreshInterval,
}

pub struct WgcSession {
    latest_frame: Arc<RwLock<Option<SourceFrame>>>,
    latest_seq: Arc<AtomicU64>,
    stop_flag: Arc<AtomicBool>,
    ctrl_tx: crossbeam_channel::Sender<WgcCtrlMsg>,
    alive_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

struct SharedSlot {
    texture: ID3D11Texture2D,
    surface: Arc<SharedGpuSurface>,
}

struct ZeroCopyState {
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    d3d_context4: ID3D11DeviceContext4,
    d3d_fence: ID3D11Fence,
    shared_fence: Arc<SharedGpuFence>,
    winrt_device: IDirect3DDevice,
    /// Quad-buffered shared VRAM textures so D3D11 never overwrites a slot still being read by D3D12 or NVENC
    /// even at 144 Hz capture under 99% GPU game load.
    slots: Option<[SharedSlot; 4]>,
    slot_size: (u32, u32),
    slot_idx: usize,
    pool_size: SizeInt32,
    last_copy: Instant,
    ema_interval_us: f64,
}

unsafe impl Send for ZeroCopyState {}

impl WgcSession {
    pub fn start(
        target: WgcTarget,
        capture_cursor: bool,
        fps_cap: Arc<AtomicU32>,
        frame_wakeup: Arc<FrameWakeup>,
    ) -> Result<Self> {
        let latest_frame: Arc<RwLock<Option<SourceFrame>>> = Arc::new(RwLock::new(None));
        let latest_seq = Arc::new(AtomicU64::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let alive_flag = Arc::new(AtomicBool::new(true));

        let frame_out = latest_frame.clone();
        let seq_out = latest_seq.clone();
        let stop_inner = stop_flag.clone();
        let alive_inner = alive_flag.clone();

        let (init_tx, init_rx) = crossbeam_channel::bounded::<Result<()>>(1);
        let (ctrl_tx, ctrl_rx) = crossbeam_channel::bounded::<WgcCtrlMsg>(4);
        let ctrl_tx_inner = ctrl_tx.clone();

        let handle = thread::Builder::new()
            .name("kestrel-wgc".to_string())
            .spawn(move || {
                unsafe {
                    let _ = RoInitialize(RO_INIT_MULTITHREADED);
                }

                match run_wgc_loop(
                    target,
                    capture_cursor,
                    fps_cap,
                    frame_wakeup,
                    frame_out,
                    seq_out,
                    stop_inner,
                    ctrl_tx_inner,
                    ctrl_rx,
                    init_tx,
                ) {
                    Ok(()) => {}
                    Err(e) => {
                        log::warn!("WGC session ended with error: {e:#}");
                    }
                }
                alive_inner.store(false, Ordering::Relaxed);
            })
            .context("Failed to spawn WGC thread")?;

        match init_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                latest_frame,
                latest_seq,
                stop_flag,
                ctrl_tx,
                alive_flag,
                handle: Some(handle),
            }),
            Ok(Err(e)) => {
                stop_flag.store(true, Ordering::Relaxed);
                let _ = ctrl_tx.try_send(WgcCtrlMsg::Stop);
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Relaxed);
                let _ = ctrl_tx.try_send(WgcCtrlMsg::Stop);
                Err(anyhow!("Timed out initializing Windows Graphics Capture"))
            }
        }
    }

    /// Wakes the owning WinRT MTA thread to immediately adjust WGC's `MinUpdateInterval`
    /// when switching between paused idle (100ms), idle preview (~13ms), and active encoding (100ns).
    pub fn notify_cap_changed(&self) {
        let _ = self.ctrl_tx.try_send(WgcCtrlMsg::RefreshInterval);
    }

    #[inline]
    pub fn latest_seq(&self) -> u64 {
        self.latest_seq.load(Ordering::Acquire)
    }

    pub fn latest_frame(&self) -> Option<SourceFrame> {
        self.latest_frame.read().clone()
    }

    pub fn is_alive(&self) -> bool {
        self.alive_flag.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        let _ = self.ctrl_tx.try_send(WgcCtrlMsg::Stop);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WgcSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn create_d3d11_shared_device() -> Result<(
    ID3D11Device,
    ID3D11DeviceContext,
    ID3D11DeviceContext4,
    ID3D11Fence,
    Arc<SharedGpuFence>,
    IDirect3DDevice,
)> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let feature_levels = [D3D_FEATURE_LEVEL_11_0];

        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .context("D3D11CreateDevice failed")?;

        let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned null device"))?;
        let context = context.ok_or_else(|| anyhow!("D3D11CreateDevice returned null context"))?;

        let device5: ID3D11Device5 = device.cast().context("Cast ID3D11Device -> ID3D11Device5")?;
        let context4: ID3D11DeviceContext4 = context
            .cast()
            .context("Cast ID3D11DeviceContext -> ID3D11DeviceContext4")?;

        let mut fence_opt: Option<ID3D11Fence> = None;
        device5
            .CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence_opt)
            .context("ID3D11Device5::CreateFence(SHARED) failed")?;
        let fence = fence_opt.ok_or_else(|| anyhow!("CreateFence returned null"))?;

        let fence_handle = fence
            .CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null())
            .context("ID3D11Fence::CreateSharedHandle failed")?;

        let shared_fence = Arc::new(SharedGpuFence {
            id: SHARED_ID_COUNTER.fetch_add(1, Ordering::Relaxed),
            handle: fence_handle.0 as isize,
        });

        let dxgi_device: IDXGIDevice = device.cast().context("Cast ID3D11Device -> IDXGIDevice")?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
            .context("CreateDirect3D11DeviceFromDXGIDevice failed")?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .context("Cast IInspectable -> IDirect3DDevice")?;

        Ok((device, context, context4, fence, shared_fence, winrt_device))
    }
}

fn create_capture_item(target: &WgcTarget) -> Result<GraphicsCaptureItem> {
    unsafe {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .context("Failed to get IGraphicsCaptureItemInterop factory")?;
        match *target {
            WgcTarget::Monitor(hmon) => interop
                .CreateForMonitor(HMONITOR(hmon as *mut _))
                .context("CreateForMonitor failed"),
            WgcTarget::Window(hwnd) => interop
                .CreateForWindow(HWND(hwnd as *mut _))
                .context("CreateForWindow failed"),
        }
    }
}

fn create_shared_slot(
    device: &ID3D11Device,
    shared_fence: &Arc<SharedGpuFence>,
    width: u32,
    height: u32,
) -> Result<SharedSlot> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .context("CreateTexture2D shared VRAM texture failed")?;
    }
    let texture = tex.ok_or_else(|| anyhow!("CreateTexture2D returned null"))?;
    let dxgi_res: IDXGIResource1 = texture
        .cast()
        .context("Cast ID3D11Texture2D -> IDXGIResource1")?;
    let handle = unsafe {
        dxgi_res
            .CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null())
            .context("IDXGIResource1::CreateSharedHandle failed")?
    };

    let surface = Arc::new(SharedGpuSurface {
        id: SHARED_ID_COUNTER.fetch_add(1, Ordering::Relaxed),
        width,
        height,
        tex_handle: handle.0 as isize,
        fence: shared_fence.clone(),
        nvenc_in_use: AtomicU32::new(0),
    });

    Ok(SharedSlot { texture, surface })
}

fn desired_wgc_min_interval_ticks(cap: u32) -> i64 {
    if cap >= 200 {
        1 // Active encoding: unthrottled 100ns so 138/144/240 Hz G-Sync frames never beat-alias!
    } else if cap > 0 {
        // Idle preview: pace WinRT FrameArrived near target_fps (e.g. ~13.3ms at 60 FPS, -58% wakeups!)
        (8_000_000i64 / (cap as i64)).clamp(10_000, 333_333)
    } else {
        // Preview OFF / minimized idle: 100ms (-93% background DWM/WinRT wakeups!)
        1_000_000
    }
}

fn apply_wgc_min_interval(session: &GraphicsCaptureSession, cap: u32) {
    let ticks = desired_wgc_min_interval_ticks(cap);
    if session
        .SetMinUpdateInterval(TimeSpan { Duration: ticks })
        .is_err()
        && ticks == 1
    {
        let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 10_000 });
    }
}

#[allow(clippy::too_many_arguments)]
fn run_wgc_loop(
    target: WgcTarget,
    capture_cursor: bool,
    fps_cap: Arc<AtomicU32>,
    frame_wakeup: Arc<FrameWakeup>,
    latest_frame: Arc<RwLock<Option<SourceFrame>>>,
    latest_seq: Arc<AtomicU64>,
    stop_flag: Arc<AtomicBool>,
    ctrl_tx: crossbeam_channel::Sender<WgcCtrlMsg>,
    ctrl_rx: crossbeam_channel::Receiver<WgcCtrlMsg>,
    init_tx: crossbeam_channel::Sender<Result<()>>,
) -> Result<()> {
    let (d3d_device, d3d_context, d3d_context4, d3d_fence, shared_fence, winrt_device) =
        match create_d3d11_shared_device() {
            Ok(v) => v,
            Err(e) => {
                let _ = init_tx.send(Err(anyhow!("{e:#}")));
                return Err(e);
            }
        };

    let item = match create_capture_item(&target) {
        Ok(i) => i,
        Err(e) => {
            let _ = init_tx.send(Err(anyhow!("{e:#}")));
            return Err(e);
        }
    };

    let initial_size = match item.Size() {
        Ok(s) if s.Width > 0 && s.Height > 0 => s,
        Ok(s) => SizeInt32 {
            Width: s.Width.max(16),
            Height: s.Height.max(16),
        },
        Err(e) => {
            let _ = init_tx.send(Err(anyhow!("GraphicsCaptureItem::Size failed: {e}")));
            return Err(anyhow!(e));
        }
    };

    let pool = match Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        initial_size,
    ) {
        Ok(p) => p,
        Err(e) => {
            let _ = init_tx.send(Err(anyhow!("CreateFreeThreaded failed: {e}")));
            return Err(anyhow!(e));
        }
    };

    let session: GraphicsCaptureSession = match pool.CreateCaptureSession(&item) {
        Ok(s) => s,
        Err(e) => {
            let _ = init_tx.send(Err(anyhow!("CreateCaptureSession failed: {e}")));
            return Err(anyhow!(e));
        }
    };

    let _ = session.SetIsCursorCaptureEnabled(capture_cursor);
    let _ = session.SetIsBorderRequired(false);
    // Dynamically pace Windows 11 WGC MinUpdateInterval:
    // - Active encoding (cap>=200): 100ns (unthrottled 138/144/240 Hz G-Sync capture, zero beat duplicates)
    // - Idle preview (cap<=120): ~13ms (cuts idle WinRT FrameArrived callbacks by ~58%)
    // - Preview OFF / minimized idle (cap==0): 100ms (cuts idle WinRT callbacks by ~93%)
    let prev_mui = session.MinUpdateInterval().ok().map(|t| t.Duration);
    let mut last_applied_cap = fps_cap.load(Ordering::Relaxed);
    apply_wgc_min_interval(&session, last_applied_cap);
    let cur_mui = session.MinUpdateInterval().ok().map(|t| t.Duration);
    log::info!(
        "WGC session MinUpdateInterval: default={:?} -> active={:?} (100ns ticks)",
        prev_mui,
        cur_mui
    );

    let closed_flag = Arc::new(AtomicBool::new(false));
    let closed_cb = closed_flag.clone();
    let closed_wake = ctrl_tx;
    let closed_token = item
        .Closed(&TypedEventHandler::new(move |_, _| {
            closed_cb.store(true, Ordering::Relaxed);
            let _ = closed_wake.try_send(WgcCtrlMsg::Stop);
            Ok(())
        }))
        .ok();

    let state = Arc::new(Mutex::new(ZeroCopyState {
        d3d_device,
        d3d_context,
        d3d_context4,
        d3d_fence,
        shared_fence,
        winrt_device,
        slots: None,
        slot_size: (0, 0),
        slot_idx: 0,
        pool_size: initial_size,
        last_copy: Instant::now() - Duration::from_secs(1),
        ema_interval_us: 0.0,
    }));

    let seq = Arc::new(AtomicU64::new(0));
    let state_cb = state.clone();
    let frame_out = latest_frame.clone();
    let seq_published = latest_seq;
    let stop_cb = stop_flag.clone();
    let seq_cb = seq.clone();
    let fps_cap_cb = fps_cap.clone();
    let wakeup_cb = frame_wakeup;

    let frame_token = pool.FrameArrived(&TypedEventHandler::new(
        move |sender: &Option<Direct3D11CaptureFramePool>, _| {
            if stop_cb.load(Ordering::Relaxed) {
                return Ok(());
            }
            let Some(pool_ref) = sender.as_ref() else {
                return Ok(());
            };

            // Drain queued frames so we always take the freshest lowest-latency frame
            let mut latest_wgc = None;
            while let Ok(f) = pool_ref.TryGetNextFrame() {
                if let Some(old) = latest_wgc.replace(f) {
                    let _ = old.Close();
                }
            }
            let Some(frame) = latest_wgc else {
                return Ok(());
            };

            let cap = fps_cap_cb.load(Ordering::Relaxed);
            if cap == 0 {
                let _ = frame.Close();
                return Ok(());
            }

            let mut guard = state_cb.lock();
            // During active encoding (`cap >= 200`), use a generous 3.0ms floor (~333 Hz max) so
            // 138 Hz G-Sync / 144 Hz / 240 Hz frames are NEVER edge-dropped by +/-0.5ms callback jitter!
            // While idle previewing (`cap <= 120`), keep 0.80/cap to stay ultra-lightweight.
            let min_interval = if cap >= 200 {
                Duration::from_millis(3)
            } else {
                Duration::from_secs_f64(0.80 / (cap.max(1) as f64))
            };
            let now = Instant::now();
            // Fast-path skip extra high-refresh frames before COM/DXGI calls
            if guard.slots.is_some() && now.duration_since(guard.last_copy) < min_interval {
                drop(guard);
                let _ = frame.Close();
                return Ok(());
            }

            let content_size = match frame.ContentSize() {
                Ok(sz) if sz.Width > 0 && sz.Height > 0 => sz,
                _ => {
                    drop(guard);
                    let _ = frame.Close();
                    return Ok(());
                }
            };

            let mut needs_recreate = false;
            if content_size.Width != guard.pool_size.Width
                || content_size.Height != guard.pool_size.Height
            {
                guard.pool_size = content_size;
                needs_recreate = true;
            }
            let dt_us = now.saturating_duration_since(guard.last_copy).as_micros() as f64;
            if guard.slots.is_some() {
                if (2_500.0..=25_000.0).contains(&dt_us) {
                    if guard.ema_interval_us <= 0.0 {
                        guard.ema_interval_us = dt_us;
                    } else {
                        guard.ema_interval_us = guard.ema_interval_us * 0.75 + dt_us * 0.25;
                    }
                } else if dt_us > 50_000.0 {
                    guard.ema_interval_us = 0.0;
                }
            }
            let frame_interval_us = guard.ema_interval_us.round() as u32;
            guard.last_copy = now;

            if let Ok(surface) = frame.Surface() {
                if let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() {
                    if let Ok(src_tex) = unsafe { access.GetInterface::<ID3D11Texture2D>() } {
                        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                        unsafe {
                            src_tex.GetDesc(&mut src_desc);
                        }
                        let w = src_desc.Width.min(content_size.Width as u32);
                        let h = src_desc.Height.min(content_size.Height as u32);

                        if w > 0 && h > 0 {
                            if guard.slots.is_none() || guard.slot_size != (w, h) {
                                if let (Ok(s0), Ok(s1), Ok(s2), Ok(s3)) = (
                                    create_shared_slot(&guard.d3d_device, &guard.shared_fence, w, h),
                                    create_shared_slot(&guard.d3d_device, &guard.shared_fence, w, h),
                                    create_shared_slot(&guard.d3d_device, &guard.shared_fence, w, h),
                                    create_shared_slot(&guard.d3d_device, &guard.shared_fence, w, h),
                                ) {
                                    guard.slots = Some([s0, s1, s2, s3]);
                                    guard.slot_size = (w, h);
                                    guard.slot_idx = 0;
                                }
                            }

                            let mut chosen_idx: Option<usize> = None;
                            if let Some(ref slots) = guard.slots {
                                for offset in 0..4 {
                                    let cand = (guard.slot_idx + offset) % 4;
                                    if slots[cand].surface.nvenc_in_use.load(Ordering::Acquire) == 0
                                    {
                                        chosen_idx = Some(cand);
                                        break;
                                    }
                                }
                            }
                            if let (Some(idx), Some(ref slots)) = (chosen_idx, &guard.slots) {
                                let dst = &slots[idx];
                                let next_seq = seq_cb.fetch_add(1, Ordering::Relaxed) + 1;

                                // Pure GPU-to-GPU copy in VRAM (0 bytes touch CPU!)
                                unsafe {
                                    if src_desc.Width == w && src_desc.Height == h {
                                        guard.d3d_context.CopyResource(&dst.texture, &src_tex);
                                    } else {
                                        let src_box = D3D11_BOX {
                                            left: 0,
                                            top: 0,
                                            front: 0,
                                            right: w,
                                            bottom: h,
                                            back: 1,
                                        };
                                        guard.d3d_context.CopySubresourceRegion(
                                            &dst.texture,
                                            0,
                                            0,
                                            0,
                                            0,
                                            &src_tex,
                                            0,
                                            Some(&src_box),
                                        );
                                    }
                                    let _ = guard.d3d_context4.Signal(&guard.d3d_fence, next_seq);
                                    guard.d3d_context.Flush();
                                }

                                let frame_ref = SourceFrame::GpuShared {
                                    surface: dst.surface.clone(),
                                    seq: next_seq,
                                    captured_at: now,
                                    frame_interval_us,
                                };
                                guard.slot_idx = (idx + 1) % 4;
                                // Drop WGC state lock before publishing to latest_frame RwLock
                                let recreate_info = if needs_recreate {
                                    Some((guard.winrt_device.clone(), guard.pool_size))
                                } else {
                                    None
                                };
                                drop(guard);
                                *frame_out.write() = Some(frame_ref);
                                seq_published.store(next_seq, Ordering::SeqCst);
                                wakeup_cb.notify_if_waiting();
                                let _ = frame.Close();
                                if let Some((dev, sz)) = recreate_info {
                                    let _ = pool_ref.Recreate(
                                        &dev,
                                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                                        2,
                                        sz,
                                    );
                                }
                                return Ok(());
                            }
                        }
                    }
                }
            }

            let recreate_info = if needs_recreate {
                Some((guard.winrt_device.clone(), guard.pool_size))
            } else {
                None
            };
            drop(guard);
            let _ = frame.Close();

            if let Some((dev, sz)) = recreate_info {
                let _ = pool_ref.Recreate(
                    &dev,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    sz,
                );
            }

            Ok(())
        },
    ))?;

    if let Err(e) = session.StartCapture() {
        let _ = pool.RemoveFrameArrived(frame_token);
        let _ = init_tx.send(Err(anyhow!("StartCapture failed: {e}")));
        return Err(anyhow!(e));
    }

    let _ = init_tx.send(Ok(()));

    // Zero-wakeup kernel wait until stop(), window close, or dynamic MinUpdateInterval refresh!
    while !stop_flag.load(Ordering::Relaxed) && !closed_flag.load(Ordering::Relaxed) {
        match ctrl_rx.recv() {
            Ok(WgcCtrlMsg::RefreshInterval) => {
                let new_cap = fps_cap.load(Ordering::Relaxed);
                if new_cap != last_applied_cap {
                    apply_wgc_min_interval(&session, new_cap);
                    last_applied_cap = new_cap;
                    // When paused idle (minimized or Preview OFF & not encoding), release all 4
                    // shared VRAM textures (33 MB @ 1080p / 132 MB @ 4K) if none are in flight in NVENC!
                    if new_cap == 0 {
                        *latest_frame.write() = None;
                        let mut guard = state.lock();
                        if guard.slots.as_ref().is_some_and(|slots| {
                            slots
                                .iter()
                                .all(|s| s.surface.nvenc_in_use.load(Ordering::Acquire) == 0)
                        }) {
                            guard.slots = None;
                            guard.slot_size = (0, 0);
                            guard.slot_idx = 0;
                        }
                    }
                }
            }
            Ok(WgcCtrlMsg::Stop) | Err(_) => break,
        }
    }

    let _ = pool.RemoveFrameArrived(frame_token);
    if let Some(tok) = closed_token {
        let _ = item.RemoveClosed(tok);
    }
    *latest_frame.write() = None;
    {
        let mut guard = state.lock();
        guard.slots = None;
        guard.slot_size = (0, 0);
    }
    let _ = session.Close();
    let _ = pool.Close();

    Ok(())
}
