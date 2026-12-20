use crate::config::{AppConfig, MultipassMode, NvencPreset, NvencTune, RateControlMode};
use crate::encoder::pipes::NamedPipeWriter;
use crate::state::{SharedGpuSurface, WgcSurfaceGuard};
use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{bounded, Receiver, Sender};
use parking_lot::Mutex;
use rusty_nvenc::abi::{
    self, Zeroed, GUID, NVENCSTATUS, NV_ENCODE_API_FUNCTION_LIST,
    NV_ENC_CREATE_BITSTREAM_BUFFER, NV_ENC_INITIALIZE_PARAMS, NV_ENC_LOCK_BITSTREAM,
    NV_ENC_MAP_INPUT_RESOURCE, NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, NV_ENC_PIC_PARAMS,
    NV_ENC_PRESET_CONFIG, NV_ENC_REGISTER_RESOURCE,
};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use windows::core::{Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, FreeLibrary, GENERIC_ALL, HANDLE, HMODULE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Device1, ID3D11Device5, ID3D11DeviceContext,
    ID3D11DeviceContext4, ID3D11Fence, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FENCE_FLAG_SHARED,
    D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIResource1;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetThreadPriority, WaitForSingleObject,
    THREAD_PRIORITY_ABOVE_NORMAL,
};

static NVENC_SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

pub enum GpuEncodeMsg {
    /// Frame written by D3D12 compositor directly into `slots[slot]` (filtered / multi-layer scenes)
    Frame {
        slot: usize,
        fence_val: u64,
        frame_idx: u64,
        /// WGC surfaces read by this D3D12 pass — released immediately once `to_d3d11_fence` retires
        used_wgc: [Option<WgcSurfaceGuard>; 2],
    },
    /// 100% D3D12-free direct WGC D3D11 -> NVENC D3D11 VRAM bypass for 1:1 unfiltered scenes!
    DirectWgc {
        slot: usize,
        surface: WgcSurfaceGuard,
        fence_val: u64,
        frame_idx: u64,
    },
    /// Lazily allocates & registers shared D3D11<->D3D12 slot textures if a DirectWgc recording
    /// transitions mid-session to a filtered/multi-layer/scaled D3D12 scene.
    InitSharedSlots(Sender<Result<Vec<isize>>>),
    Shutdown,
}

/// Shared handles and lock-free channels exported directly from NVENC's registered D3D11 input
/// textures to `GpuCompositor` — supports both zero-D3D12 direct WGC bypass and filtered D3D12 compositing!
pub struct ZeroCopyEncExport {
    pub session_id: u64,
    pub width: u32,
    pub height: u32,
    /// Shared D3D11/D3D12 NT handles (lazily populated when `DirectWgc` defers slot textures!).
    pub tex_handles: Arc<Mutex<Vec<isize>>>,
    pub to_d3d11_fence_handle: isize,
    pub submit_tx: Sender<GpuEncodeMsg>,
    /// LIFO free-slot stack: reuses the hottest most-recently-encoded slot first for 100% static/30fps
    /// VRAM cache hit rate and better GPU/CPU L2 locality!
    pub free_slot_stack: Arc<Mutex<Vec<usize>>>,
    pub next_frame_idx: AtomicU64,
    pub broken: Arc<AtomicBool>,
}

/// Handle to the running zero-copy D3D11 NVENC AV1 worker thread.
pub struct NvencD3D11Session {
    submit_tx: Sender<GpuEncodeMsg>,
    handle: Option<JoinHandle<()>>,
}

impl NvencD3D11Session {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        cfg: &AppConfig,
        width: u32,
        height: u32,
        fps: u32,
        gop_frames: u32,
        replay_active: bool,
        defer_slot_textures: bool,
        video_pipe: NamedPipeWriter,
    ) -> Result<(Self, Arc<ZeroCopyEncExport>)> {
        let cfg_clone = cfg.clone();
        let (init_tx, init_rx) = bounded::<Result<Arc<ZeroCopyEncExport>>>(1);
        let (submit_tx, submit_rx) = bounded::<GpuEncodeMsg>(48);
        let submit_tx_worker = submit_tx.clone();

        let handle = thread::Builder::new()
            .name("kestrel-nvenc".to_string())
            .spawn(move || {
                run_nvenc_worker(
                    cfg_clone,
                    width,
                    height,
                    fps,
                    gop_frames,
                    replay_active,
                    defer_slot_textures,
                    video_pipe,
                    submit_tx_worker,
                    submit_rx,
                    init_tx,
                );
            })
            .context("Failed to spawn kestrel-nvenc worker thread")?;

        match init_rx.recv() {
            Ok(Ok(export)) => Ok((
                Self {
                    submit_tx,
                    handle: Some(handle),
                },
                export,
            )),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = handle.join();
                Err(anyhow!("kestrel-nvenc thread exited unexpectedly during init"))
            }
        }
    }

    pub fn shutdown(mut self) {
        let _ = self.submit_tx.send(GpuEncodeMsg::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for NvencD3D11Session {
    fn drop(&mut self) {
        let _ = self.submit_tx.try_send(GpuEncodeMsg::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct NvencLibrary {
    module: HMODULE,
    fns: Box<NV_ENCODE_API_FUNCTION_LIST>,
}

impl NvencLibrary {
    fn load() -> Result<Self> {
        let wide: Vec<u16> = "nvEncodeAPI64.dll\0".encode_utf16().collect();
        let module = unsafe {
            LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .context("Failed to load nvEncodeAPI64.dll from System32")?
        };

        let get_max_ptr = unsafe {
            GetProcAddress(
                module,
                PCSTR(b"NvEncodeAPIGetMaxSupportedVersion\0".as_ptr()),
            )
        };
        let create_ptr =
            unsafe { GetProcAddress(module, PCSTR(b"NvEncodeAPICreateInstance\0".as_ptr())) };

        let (Some(get_max_raw), Some(create_raw)) = (get_max_ptr, create_ptr) else {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(anyhow!(
                "nvEncodeAPI64.dll missing required NVENC entry points"
            ));
        };

        let get_max: abi::NvEncodeAPIGetMaxSupportedVersionFn =
            unsafe { std::mem::transmute(get_max_raw) };
        let create: abi::NvEncodeAPICreateInstanceFn =
            unsafe { std::mem::transmute(create_raw) };

        let mut max_ver: u32 = 0;
        let st = unsafe { get_max(&mut max_ver) };
        if st != abi::NV_ENC_SUCCESS {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(anyhow!(
                "NvEncodeAPIGetMaxSupportedVersion failed: status={}",
                st.0
            ));
        }

        let major = max_ver >> 4;
        let minor = max_ver & 0xF;
        if (major, minor) < (abi::NVENCAPI_MAJOR_VERSION, abi::NVENCAPI_MINOR_VERSION) {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(anyhow!(
                "NVIDIA driver NVENC API {}.{} is older than required 12.1",
                major,
                minor
            ));
        }

        let mut fns = Box::new(NV_ENCODE_API_FUNCTION_LIST::ZERO);
        fns.version = abi::NV_ENCODE_API_FUNCTION_LIST_VER;
        let st = unsafe { create(&mut *fns) };
        if st != abi::NV_ENC_SUCCESS {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(anyhow!("NvEncodeAPICreateInstance failed: status={}", st.0));
        }

        log::info!(
            "Loaded native nvEncodeAPI64.dll (driver max API {}.{}, using 12.1)",
            major,
            minor
        );
        Ok(Self { module, fns })
    }
}

impl Drop for NvencLibrary {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.module);
        }
    }
}

struct NvencSlot {
    tex: Option<ID3D11Texture2D>,
    shared_handle: isize,
    registered: abi::NV_ENC_REGISTERED_PTR,
    mapped: Option<abi::NV_ENC_INPUT_PTR>,
    bitstream: abi::NV_ENC_OUTPUT_PTR,
    /// `(wgc_surface_id, wgc_fence_seq)` last copied into this slot (fallback CopyResource cache)
    cached_wgc: Option<(u64, u64)>,
    /// Held while NVENC is directly encoding a WGC shared surface with 0 CopyResource (RAII decrements `nvenc_in_use` on unmap/drop!)
    pending_wgc_surface: Option<WgcSurfaceGuard>,
}

/// Deterministic cross-engine GPU fence wait (`0%` CPU kernel wait via `SetEventOnCompletion`).
/// Required because `ID3D11DeviceContext4::Wait` only blocks D3D11's graphics context, NOT NVENC's
/// separate WDDM hardware encode queue when no D3D11 command touches the shared texture — without
/// this, NVENC can race ahead of D3D12/WGC under heavy game GPU load and re-encode stale slot frames!
#[inline]
fn wait_d3d11_fence(fence: &ID3D11Fence, val: u64, event: Option<HANDLE>) {
    unsafe {
        if fence.GetCompletedValue() >= val {
            return;
        }
        if let Some(ev) = event {
            if fence.SetEventOnCompletion(val, ev).is_ok() {
                let _ = WaitForSingleObject(ev, 250);
                return;
            }
        }
        let start = std::time::Instant::now();
        while fence.GetCompletedValue() < val && start.elapsed().as_millis() < 250 {
            std::thread::yield_now();
        }
    }
}

struct ImportedWgcTex {
    tex: ID3D11Texture2D,
    _surface: Arc<SharedGpuSurface>,
    /// Optional direct NVENC registration (eliminates 33 MB 4K CopyResource when lookahead==0!)
    registered: Option<abi::NV_ENC_REGISTERED_PTR>,
}

fn nv_check(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    enc: *mut c_void,
    call: &str,
    st: NVENCSTATUS,
) -> Result<()> {
    if st == abi::NV_ENC_SUCCESS {
        return Ok(());
    }
    let detail = if !enc.is_null() {
        fns.nvEncGetLastErrorString
            .and_then(|f| {
                let ptr = unsafe { f(enc) };
                if ptr.is_null() {
                    None
                } else {
                    Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
                }
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    Err(anyhow!("{call} failed (NVENCSTATUS={}): {detail}", st.0))
}

fn preset_to_guid(p: NvencPreset) -> GUID {
    match p {
        NvencPreset::P1 => abi::NV_ENC_PRESET_P1_GUID,
        NvencPreset::P2 => abi::NV_ENC_PRESET_P2_GUID,
        NvencPreset::P3 => abi::NV_ENC_PRESET_P3_GUID,
        NvencPreset::P4 => abi::NV_ENC_PRESET_P4_GUID,
        NvencPreset::P5 => abi::NV_ENC_PRESET_P5_GUID,
        NvencPreset::P6 => abi::NV_ENC_PRESET_P6_GUID,
        NvencPreset::P7 => abi::NV_ENC_PRESET_P7_GUID,
    }
}

fn tune_to_abi(t: NvencTune) -> abi::NV_ENC_TUNING_INFO {
    match t {
        NvencTune::Hq | NvencTune::Uhq => abi::NV_ENC_TUNING_INFO_HIGH_QUALITY,
        NvencTune::Ll => abi::NV_ENC_TUNING_INFO_LOW_LATENCY,
        NvencTune::Ull => abi::NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY,
    }
}

fn build_ivf_file_header(width: u32, height: u32, fps: u32) -> Vec<u8> {
    let mut hdr = Vec::with_capacity(32);
    hdr.extend_from_slice(b"DKIF");
    hdr.extend_from_slice(&0u16.to_le_bytes()); // version
    hdr.extend_from_slice(&32u16.to_le_bytes()); // header length
    hdr.extend_from_slice(b"AV01"); // FourCC
    hdr.extend_from_slice(&(width as u16).to_le_bytes());
    hdr.extend_from_slice(&(height as u16).to_le_bytes());
    hdr.extend_from_slice(&fps.to_le_bytes()); // timebase denominator (rate)
    hdr.extend_from_slice(&1u32.to_le_bytes()); // timebase numerator (scale)
    hdr.extend_from_slice(&0u32.to_le_bytes()); // frame count (streaming)
    hdr.extend_from_slice(&0u32.to_le_bytes()); // unused
    hdr
}

fn create_d3d11_nvenc_device() -> Result<(
    ID3D11Device,
    ID3D11DeviceContext,
    ID3D11DeviceContext4,
    ID3D11Fence,
    isize,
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
        .context("D3D11CreateDevice for NVENC failed")?;

        let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned null"))?;
        let context = context.ok_or_else(|| anyhow!("D3D11CreateDevice context null"))?;
        let device5: ID3D11Device5 = device.cast().context("Cast ID3D11Device -> ID3D11Device5")?;
        let context4: ID3D11DeviceContext4 = context
            .cast()
            .context("Cast ID3D11DeviceContext -> ID3D11DeviceContext4")?;

        let mut f1: Option<ID3D11Fence> = None;
        device5
            .CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut f1)
            .context("CreateFence (to_d3d11) failed")?;
        let to_d3d11_fence = f1.ok_or_else(|| anyhow!("CreateFence returned null"))?;
        let to_d3d11_handle = to_d3d11_fence
            .CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null())
            .context("CreateSharedHandle (to_d3d11_fence) failed")?;

        Ok((
            device,
            context,
            context4,
            to_d3d11_fence,
            to_d3d11_handle.0 as isize,
        ))
    }
}

/// Creates a shared D3D11 BGRA8 texture registered directly with both NVENC and D3D12
/// (eliminating intermediate transfer rings and per-frame CopyResource/VideoProcessor passes!).
fn create_shared_nvenc_slot_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, isize)> {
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
            .context("CreateTexture2D (shared NVENC slot) failed")?;
    }
    let tex = tex.ok_or_else(|| anyhow!("CreateTexture2D returned null"))?;
    let dxgi_res: IDXGIResource1 = tex.cast().context("Cast ID3D11Texture2D -> IDXGIResource1")?;
    let handle = unsafe {
        dxgi_res
            .CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null())
            .context("IDXGIResource1::CreateSharedHandle (NVENC slot) failed")?
    };
    Ok((tex, handle.0 as isize))
}

#[allow(clippy::too_many_arguments)]
fn run_nvenc_worker(
    cfg: AppConfig,
    width: u32,
    height: u32,
    fps: u32,
    gop_frames: u32,
    replay_active: bool,
    defer_slot_textures: bool,
    video_pipe: NamedPipeWriter,
    submit_tx: Sender<GpuEncodeMsg>,
    submit_rx: Receiver<GpuEncodeMsg>,
    init_tx: Sender<Result<Arc<ZeroCopyEncExport>>>,
) {
    // Keep NVENC submission/drain thread immune to heavy game CPU preemption
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }

    let lib = match NvencLibrary::load() {
        Ok(l) => l,
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    let (d3d_device, d3d_context, d3d_context4, to_d3d11_fence, to_d3d11_handle) =
        match create_d3d11_nvenc_device() {
            Ok(v) => v,
            Err(e) => {
                let _ = init_tx.send(Err(e));
                return;
            }
        };

    // Open NVENC D3D11 encode session
    let Some(open_session) = lib.fns.nvEncOpenEncodeSessionEx else {
        close_handle_if_nonzero(to_d3d11_handle);
        let _ = init_tx.send(Err(anyhow!("nvEncOpenEncodeSessionEx missing")));
        return;
    };
    let mut open_params = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS::ZERO;
    open_params.version = abi::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
    open_params.deviceType = abi::NV_ENC_DEVICE_TYPE_DIRECTX;
    open_params.device = d3d_device.as_raw();
    open_params.apiVersion = abi::NVENCAPI_VERSION;

    let mut encoder: *mut c_void = std::ptr::null_mut();
    let st = unsafe { open_session(&mut open_params, &mut encoder) };
    if st != abi::NV_ENC_SUCCESS || encoder.is_null() {
        if !encoder.is_null() {
            if let Some(destroy) = lib.fns.nvEncDestroyEncoder {
                unsafe {
                    let _ = destroy(encoder);
                }
            }
        }
        close_handle_if_nonzero(to_d3d11_handle);
        let _ = init_tx.send(Err(anyhow!(
            "nvEncOpenEncodeSessionEx(DIRECTX) failed: status={}",
            st.0
        )));
        return;
    }

    let init_res = init_av1_encoder(
        &lib.fns,
        encoder,
        &d3d_device,
        &cfg,
        width,
        height,
        fps,
        gop_frames,
        replay_active,
        defer_slot_textures,
    );
    let (mut slots, effective_lookahead, vbr_max_kbps) = match init_res {
        Ok(v) => v,
        Err(e) => {
            if let Some(destroy) = lib.fns.nvEncDestroyEncoder {
                unsafe {
                    let _ = destroy(encoder);
                }
            }
            close_handle_if_nonzero(to_d3d11_handle);
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    // Send 32-byte IVF header on the video pipe before any frames
    let ivf_hdr = build_ivf_file_header(width, height, fps);
    if !video_pipe.try_send(ivf_hdr) {
        cleanup_nvenc(&lib.fns, encoder, &mut slots);
        close_handle_if_nonzero(to_d3d11_handle);
        let _ = init_tx.send(Err(anyhow!("Failed to enqueue IVF header on video pipe")));
        return;
    }

    let slot_count = slots.len();
    let initial_handles: Vec<isize> = if slots.iter().all(|s| s.shared_handle != 0) {
        slots.iter().map(|s| s.shared_handle).collect()
    } else {
        Vec::new()
    };
    let slots_mode = if initial_handles.is_empty() {
        "deferred-wgc"
    } else {
        "shared"
    };
    let tex_handles = Arc::new(Mutex::new(initial_handles));
    // Push in reverse so slot 0 pops first on the LIFO stack
    let free_slot_stack: Arc<Mutex<Vec<usize>>> =
        Arc::new(Mutex::new((0..slot_count).rev().collect()));

    let broken = Arc::new(AtomicBool::new(false));
    let export = Arc::new(ZeroCopyEncExport {
        session_id: NVENC_SESSION_COUNTER.fetch_add(1, Ordering::Relaxed),
        width,
        height,
        tex_handles: tex_handles.clone(),
        to_d3d11_fence_handle: to_d3d11_handle,
        submit_tx,
        free_slot_stack: free_slot_stack.clone(),
        next_frame_idx: AtomicU64::new(0),
        broken: broken.clone(),
    });

    log::info!(
        "Direct zero-copy D3D11 NVENC AV1 active ({}x{} @ {} FPS, {} slots [{}], lookahead={}, cq={}, vbr_cap={} kbps, 0 transfer copies!)",
        width,
        height,
        fps,
        slot_count,
        slots_mode,
        effective_lookahead,
        cfg.encoder.cq_level,
        vbr_max_kbps
    );
    let _ = init_tx.send(Ok(export));

    let mut pending: VecDeque<(usize, u64)> = VecDeque::with_capacity(slot_count);
    let mut submitted_count: u64 = 0;
    let mut last_out_ts: Option<u64> = None;
    // Coalesce steady-state IVF frames into 4-frame (~66ms) pipe batches (cuts video pipe WriteFile
    // syscalls & thread wakeups by 4x: 60/s -> 15/s, matching our 4-tick audio batch cadence!).
    let mut ivf_batch: Option<Vec<u8>> = None;
    let mut ivf_batch_frames: u32 = 0;

    // Direct D3D11 WGC import cache (for 100% zero-D3D12, zero-CopyResource 1:1 unfiltered bypass!)
    let d3d_device1: Option<ID3D11Device1> = d3d_device.cast().ok();
    let d3d_device5: Option<ID3D11Device5> = d3d_device.cast().ok();
    let mut wgc_tex_cache: HashMap<u64, ImportedWgcTex> = HashMap::new();
    let mut wgc_tex_order: VecDeque<u64> = VecDeque::new();
    let mut wgc_fence_cache: HashMap<u64, ID3D11Fence> = HashMap::new();
    let mut last_waited_wgc_fence: Option<(u64, u64)> = None;
    let mut logged_direct_wgc_reg = false;
    let fence_wait_event: Option<HANDLE> =
        unsafe { CreateEventW(None, false, false, PCWSTR::null()).ok() };

    let mut pic_params = Box::new(NV_ENC_PIC_PARAMS::ZERO);
    let mut lock_params = Box::new(NV_ENC_LOCK_BITSTREAM::ZERO);
    let mut map_params = Box::new(NV_ENC_MAP_INPUT_RESOURCE::ZERO);

    let reg_fn = lib.fns.nvEncRegisterResource.unwrap();
    let unreg_fn = lib.fns.nvEncUnregisterResource.unwrap();
    let map_fn = lib.fns.nvEncMapInputResource.unwrap();
    let unmap_fn = lib.fns.nvEncUnmapInputResource.unwrap();
    let encode_fn = lib.fns.nvEncEncodePicture.unwrap();
    let lock_fn = lib.fns.nvEncLockBitstream.unwrap();
    let unlock_fn = lib.fns.nvEncUnlockBitstream.unwrap();

    // Locks one completed bitstream, appends strictly chronological IVF frame to the pipe batch
    // (flushing Frame 0 immediately, then every 4 frames or >= 256 KB), unmaps input, and returns slot (LIFO)!
    let drain_one = |slot_idx: usize,
                     slots: &mut [NvencSlot],
                     lock_params: &mut NV_ENC_LOCK_BITSTREAM,
                     last_out_ts: &mut Option<u64>,
                     ivf_batch: &mut Option<Vec<u8>>,
                     ivf_batch_frames: &mut u32,
                     video_pipe: &NamedPipeWriter,
                     free_slot_stack: &Mutex<Vec<usize>>,
                     broken: &AtomicBool| {
        let slot = &mut slots[slot_idx];
        *lock_params = NV_ENC_LOCK_BITSTREAM::ZERO;
        lock_params.version = abi::NV_ENC_LOCK_BITSTREAM_VER;
        lock_params.outputBitstream = slot.bitstream;
        let st = unsafe { lock_fn(encoder, lock_params) };
        if st == abi::NV_ENC_SUCCESS {
            let size = lock_params.bitstreamSizeInBytes as usize;
            if size > 0 && !lock_params.bitstreamBufferPtr.is_null() {
                let ts = lock_params.outputTimeStamp;
                if let Some(prev) = *last_out_ts {
                    if ts <= prev {
                        log::warn!(
                            "Non-monotonic NVENC outputTimeStamp detected: {} <= {}",
                            ts,
                            prev
                        );
                    }
                }
                *last_out_ts = Some(ts);
                let slice = unsafe {
                    std::slice::from_raw_parts(lock_params.bitstreamBufferPtr as *const u8, size)
                };
                let mut hdr = [0u8; 12];
                hdr[..4].copy_from_slice(&(size as u32).to_le_bytes());
                hdr[4..12].copy_from_slice(&ts.to_le_bytes());
                let buf = ivf_batch.get_or_insert_with(|| {
                    video_pipe.acquire_buffer((12 + size).max(64 * 1024))
                });
                buf.extend_from_slice(&hdr);
                buf.extend_from_slice(slice);
                *ivf_batch_frames += 1;
                if ts == 0 || *ivf_batch_frames >= 4 || buf.len() >= 256 * 1024 {
                    if let Some(ready) = ivf_batch.take() {
                        *ivf_batch_frames = 0;
                        if !video_pipe.try_send(ready) && video_pipe.is_broken() {
                            broken.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }
            unsafe {
                let _ = unlock_fn(encoder, slot.bitstream);
            }
        } else {
            log::warn!("nvEncLockBitstream returned status={}", st.0);
        }

        if let Some(mapped) = slot.mapped.take() {
            unsafe {
                let _ = unmap_fn(encoder, mapped);
            }
        }
        // Dropping the RAII WgcSurfaceGuard automatically releases `nvenc_in_use`
        slot.pending_wgc_surface = None;
        // NVENC is now 100% done reading this slot on the GPU — push to LIFO top for immediate hot reuse!
        free_slot_stack.lock().push(slot_idx);
    };

    while let Ok(msg) = submit_rx.recv() {
        if matches!(msg, GpuEncodeMsg::Shutdown) {
            break;
        }
        if let GpuEncodeMsg::InitSharedSlots(reply_tx) = msg {
            let res = materialize_shared_slot_textures(
                &lib.fns,
                encoder,
                &d3d_device,
                width,
                height,
                &mut slots,
                &tex_handles,
            );
            let _ = reply_tx.send(res);
            continue;
        }

        // Non-blocking 1-frame pipeline when lookahead==0: Frame N-1 has had a full 16.6ms
        // frame interval to finish encoding on the RTX GPU, so draining it right BEFORE
        // mapping/submitting Frame N lets nvEncLockBitstream return instantaneously (~0.01ms,
        // zero driver wait/spin), prevents double-mapping static WGC surfaces, and keeps
        // peak WGC `nvenc_in_use <= 1`!
        if effective_lookahead == 0 {
            if let Some((ready_idx, _)) = pending.pop_front() {
                drain_one(
                    ready_idx,
                    &mut slots,
                    &mut lock_params,
                    &mut last_out_ts,
                    &mut ivf_batch,
                    &mut ivf_batch_frames,
                    &video_pipe,
                    &free_slot_stack,
                    &broken,
                );
            }
        }

        let (nv_idx, frame_idx, input_reg_ptr) = match msg {
            GpuEncodeMsg::Shutdown | GpuEncodeMsg::InitSharedSlots(_) => break,
            GpuEncodeMsg::Frame {
                slot: nv_idx,
                fence_val,
                frame_idx,
                used_wgc,
            } => {
                if video_pipe.is_broken() {
                    broken.store(true, Ordering::Relaxed);
                    free_slot_stack.lock().push(nv_idx);
                    break;
                }
                if nv_idx >= slots.len() {
                    continue;
                }
                if slots[nv_idx].registered.is_null() {
                    free_slot_stack.lock().push(nv_idx);
                    continue;
                }
                slots[nv_idx].cached_wgc = None;

                // Deterministic cross-engine sync: confirm D3D12 finished writing `slots[nv_idx]`
                // before NVENC's hardware queue reads it (prevents stale-slot A->B->A->B ping-pong
                // under heavy 96%+ GPU game load!). Then immediately release WGC surface guards.
                if fence_val > 0 {
                    wait_d3d11_fence(&to_d3d11_fence, fence_val, fence_wait_event);
                }
                drop(used_wgc);
                (nv_idx, frame_idx, slots[nv_idx].registered)
            }
            GpuEncodeMsg::DirectWgc {
                slot: nv_idx,
                surface,
                fence_val,
                frame_idx,
            } => {
                if video_pipe.is_broken() {
                    broken.store(true, Ordering::Relaxed);
                    free_slot_stack.lock().push(nv_idx);
                    break;
                }
                if nv_idx >= slots.len() {
                    continue;
                }
                let (Some(ref dev1), Some(ref dev5)) = (&d3d_device1, &d3d_device5) else {
                    free_slot_stack.lock().push(nv_idx);
                    continue;
                };

                // Import WGC shared fence once per capture session
                let fid = surface.0.fence.id;
                if !wgc_fence_cache.contains_key(&fid) {
                    let mut f: Option<ID3D11Fence> = None;
                    let ok = unsafe {
                        dev5.OpenSharedFence(HANDLE(surface.0.fence.handle as *mut _), &mut f)
                            .is_ok()
                    };
                    if let (true, Some(fence)) = (ok, f) {
                        wgc_fence_cache.insert(fid, fence);
                    } else {
                        log::warn!("DirectWgc: OpenSharedFence failed");
                        free_slot_stack.lock().push(nv_idx);
                        continue;
                    }
                }

                // Import WGC shared texture once per ring slot (4 slots total, O(1) lookup!)
                // At lookahead==0, register WGC texture directly with NVENC (0 CopyResource = 4.0 GB/s saved!).
                let sid = surface.0.id;
                if !wgc_tex_cache.contains_key(&sid) {
                    let opened = unsafe {
                        dev1.OpenSharedResource1::<_, ID3D11Texture2D>(HANDLE(
                            surface.0.tex_handle as *mut _,
                        ))
                    };
                    match opened {
                        Ok(tex) => {
                            let mut direct_reg: Option<abi::NV_ENC_REGISTERED_PTR> = None;
                            if effective_lookahead == 0
                                && surface.0.width == width
                                && surface.0.height == height
                            {
                                let mut reg = NV_ENC_REGISTER_RESOURCE::ZERO;
                                reg.version = abi::NV_ENC_REGISTER_RESOURCE_VER;
                                reg.resourceType = abi::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
                                reg.width = width;
                                reg.height = height;
                                reg.pitch = 0;
                                reg.resourceToRegister = tex.as_raw();
                                reg.bufferFormat = abi::NV_ENC_BUFFER_FORMAT_ARGB;
                                reg.bufferUsage = abi::NV_ENC_INPUT_IMAGE;
                                let st = unsafe { reg_fn(encoder, &mut reg) };
                                if st == abi::NV_ENC_SUCCESS && !reg.registeredResource.is_null() {
                                    direct_reg = Some(reg.registeredResource);
                                    if !logged_direct_wgc_reg {
                                        logged_direct_wgc_reg = true;
                                        log::info!(
                                            "True zero-copy WGC -> NVENC direct registration active ({}x{}, 0 DX12 imports, 0 CopyResource!)",
                                            surface.0.width,
                                            surface.0.height
                                        );
                                    }
                                }
                            }
                            if wgc_tex_cache.is_empty() && direct_reg.is_none() {
                                log::info!(
                                    "Zero-D3D12 DirectWgc -> NVENC D3D11 bypass active ({}x{}, 0 DX12 encoder imports!)",
                                    surface.0.width,
                                    surface.0.height
                                );
                            }
                            wgc_tex_cache.insert(
                                sid,
                                ImportedWgcTex {
                                    tex,
                                    _surface: surface.0.clone(),
                                    registered: direct_reg,
                                },
                            );
                            wgc_tex_order.push_back(sid);
                            // Match WgcSession's exact 4-slot ring so resizes/swaps free stale VRAM immediately
                            while wgc_tex_order.len() > 4 {
                                if let Some(old_id) = wgc_tex_order.pop_front() {
                                    if let Some(old) = wgc_tex_cache.remove(&old_id) {
                                        if let Some(r) = old.registered {
                                            unsafe {
                                                let _ = unreg_fn(encoder, r);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            log::warn!("DirectWgc: OpenSharedResource1 failed: {e}");
                            free_slot_stack.lock().push(nv_idx);
                            continue;
                        }
                    }
                }

                // FASTEST POSSIBLE PATH: Direct zero-copy NVENC encode straight from WGC's shared VRAM surface!
                let direct_wgc_reg = if effective_lookahead == 0 {
                    wgc_tex_cache.get(&sid).and_then(|e| e.registered)
                } else {
                    None
                };

                if let Some(wgc_reg) = direct_wgc_reg {
                    if last_waited_wgc_fence != Some((fid, fence_val)) {
                        if let Some(wgc_fence) = wgc_fence_cache.get(&fid) {
                            wait_d3d11_fence(wgc_fence, fence_val, fence_wait_event);
                            last_waited_wgc_fence = Some((fid, fence_val));
                        } else {
                            free_slot_stack.lock().push(nv_idx);
                            continue;
                        }
                    }
                    slots[nv_idx].pending_wgc_surface = Some(surface);
                    (nv_idx, frame_idx, wgc_reg)
                } else {
                    // Fallback (lookahead > 0 or driver rejected direct shared registration): D3D11 CopyResource
                    if slots[nv_idx].tex.is_none() || slots[nv_idx].registered.is_null() {
                        if let Err(e) = materialize_shared_slot_textures(
                            &lib.fns,
                            encoder,
                            &d3d_device,
                            width,
                            height,
                            &mut slots,
                            &tex_handles,
                        ) {
                            log::warn!("Failed to lazily materialize NVENC fallback slot: {e:#}");
                            free_slot_stack.lock().push(nv_idx);
                            continue;
                        }
                    }
                    if slots[nv_idx].cached_wgc != Some((sid, fence_val)) {
                        if let (Some(wgc_fence), Some(entry), Some(ref slot_tex)) = (
                            wgc_fence_cache.get(&fid),
                            wgc_tex_cache.get(&sid),
                            &slots[nv_idx].tex,
                        ) {
                            unsafe {
                                let _ = d3d_context4.Wait(wgc_fence, fence_val);
                                d3d_context.CopyResource(slot_tex, &entry.tex);
                                d3d_context.Flush();
                            }
                            slots[nv_idx].cached_wgc = Some((sid, fence_val));
                            last_waited_wgc_fence = Some((fid, fence_val));
                        } else {
                            free_slot_stack.lock().push(nv_idx);
                            continue;
                        }
                    }
                    (nv_idx, frame_idx, slots[nv_idx].registered)
                }
            }
        };

        {
                // Map D3D11 shared texture directly into NVENC
                *map_params = NV_ENC_MAP_INPUT_RESOURCE::ZERO;
                map_params.version = abi::NV_ENC_MAP_INPUT_RESOURCE_VER;
                map_params.registeredResource = input_reg_ptr;
                let map_st = unsafe { map_fn(encoder, &mut *map_params) };
                if map_st != abi::NV_ENC_SUCCESS {
                    log::warn!("nvEncMapInputResource failed: status={}", map_st.0);
                    slots[nv_idx].pending_wgc_surface = None;
                    free_slot_stack.lock().push(nv_idx);
                    continue;
                }
                let mapped_ptr = map_params.mappedResource;
                slots[nv_idx].mapped = Some(mapped_ptr);

                *pic_params = NV_ENC_PIC_PARAMS::ZERO;
                pic_params.version = abi::NV_ENC_PIC_PARAMS_VER;
                pic_params.inputWidth = width;
                pic_params.inputHeight = height;
                pic_params.inputPitch = 0;
                pic_params.inputBuffer = mapped_ptr;
                pic_params.outputBitstream = slots[nv_idx].bitstream;
                pic_params.bufferFmt = abi::NV_ENC_BUFFER_FORMAT_ARGB;
                pic_params.pictureStruct = abi::NV_ENC_PIC_STRUCT_FRAME;
                pic_params.frameIdx = frame_idx as u32;
                pic_params.inputTimeStamp = frame_idx;
                pic_params.inputDuration = 1;
                if gop_frames > 0 && frame_idx % (gop_frames as u64) == 0 {
                    pic_params.encodePicFlags =
                        abi::NV_ENC_PIC_FLAG_FORCEIDR.0 | abi::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS.0;
                }

                let enc_st = unsafe { encode_fn(encoder, &mut *pic_params) };
                if enc_st == abi::NV_ENC_SUCCESS {
                    let cur_num = submitted_count;
                    submitted_count += 1;
                    pending.push_back((nv_idx, cur_num));

                    // When effective_lookahead == 0, keep the 1 just-submitted frame pipelined
                    // so the GPU encodes asynchronously while kestrel-nvenc sleeps at 0% CPU
                    // (drained right before the next frame arrives or on EOS shutdown).
                    if effective_lookahead > 0 {
                        while let Some(&(_, sent_as)) = pending.front() {
                            if sent_as + (effective_lookahead as u64) > cur_num {
                                break;
                            }
                            if let Some((ready_idx, _)) = pending.pop_front() {
                                drain_one(
                                    ready_idx,
                                    &mut slots,
                                    &mut lock_params,
                                    &mut last_out_ts,
                                    &mut ivf_batch,
                                    &mut ivf_batch_frames,
                                    &video_pipe,
                                    &free_slot_stack,
                                    &broken,
                                );
                            }
                        }
                    }
                } else if enc_st == abi::NV_ENC_ERR_NEED_MORE_INPUT {
                    let cur_num = submitted_count;
                    submitted_count += 1;
                    pending.push_back((nv_idx, cur_num));
                } else {
                    log::warn!("nvEncEncodePicture failed: status={}", enc_st.0);
                    if let Some(m) = slots[nv_idx].mapped.take() {
                        unsafe {
                            let _ = unmap_fn(encoder, m);
                        }
                    }
                    slots[nv_idx].pending_wgc_surface = None;
                    free_slot_stack.lock().push(nv_idx);
                }
        }
    }

    // Flush EOS so NVENC emits all buffered/lookahead frames before teardown!
    if submitted_count > 0 {
        *pic_params = NV_ENC_PIC_PARAMS::ZERO;
        pic_params.version = abi::NV_ENC_PIC_PARAMS_VER;
        pic_params.encodePicFlags = abi::NV_ENC_PIC_FLAG_EOS.0;
        let _ = unsafe { encode_fn(encoder, &mut *pic_params) };
        while let Some((ready_idx, _)) = pending.pop_front() {
            drain_one(
                ready_idx,
                &mut slots,
                &mut lock_params,
                &mut last_out_ts,
                &mut ivf_batch,
                &mut ivf_batch_frames,
                &video_pipe,
                &free_slot_stack,
                &broken,
            );
        }
    }

    // Flush any remaining partial IVF frame batch before closing the pipe
    if let Some(ready) = ivf_batch.take() {
        ivf_batch_frames = 0;
        if !ready.is_empty() && !video_pipe.try_send(ready) && video_pipe.is_broken() {
            broken.store(true, Ordering::Relaxed);
        }
    }
    let _ = ivf_batch_frames;

    // Strict teardown order: unregister WGC direct registrations -> unmap/unregister slots -> destroy bitstreams -> destroy encoder -> close pipe -> drop WGC imports -> drop D3D11 -> FreeLibrary
    for (_, entry) in wgc_tex_cache.iter_mut() {
        if let Some(r) = entry.registered.take() {
            unsafe {
                let _ = unreg_fn(encoder, r);
            }
        }
    }
    cleanup_nvenc(&lib.fns, encoder, &mut slots);
    video_pipe.close();
    wgc_tex_cache.clear();
    wgc_fence_cache.clear();
    drop(d3d_device1);
    drop(d3d_device5);
    drop(to_d3d11_fence);
    drop(d3d_context4);
    drop(d3d_context);
    drop(d3d_device);
    if let Some(ev) = fence_wait_event {
        unsafe {
            let _ = CloseHandle(ev);
        }
    }
    close_handle_if_nonzero(to_d3d11_handle);
}

fn materialize_shared_slot_textures(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    d3d_device: &ID3D11Device,
    width: u32,
    height: u32,
    slots: &mut [NvencSlot],
    tex_handles_out: &Mutex<Vec<isize>>,
) -> Result<Vec<isize>> {
    let reg_fn = fns
        .nvEncRegisterResource
        .ok_or_else(|| anyhow!("nvEncRegisterResource missing"))?;
    let mut handles = Vec::with_capacity(slots.len());
    for slot in slots.iter_mut() {
        if slot.tex.is_none() || slot.registered.is_null() {
            let (tex, shared_handle) = create_shared_nvenc_slot_texture(d3d_device, width, height)?;
            let mut reg = NV_ENC_REGISTER_RESOURCE::ZERO;
            reg.version = abi::NV_ENC_REGISTER_RESOURCE_VER;
            reg.resourceType = abi::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
            reg.width = width;
            reg.height = height;
            reg.pitch = 0;
            reg.resourceToRegister = tex.as_raw();
            reg.bufferFormat = abi::NV_ENC_BUFFER_FORMAT_ARGB;
            reg.bufferUsage = abi::NV_ENC_INPUT_IMAGE;

            if let Err(e) = nv_check(fns, encoder, "nvEncRegisterResource", unsafe {
                reg_fn(encoder, &mut reg)
            }) {
                close_handle_if_nonzero(shared_handle);
                return Err(e);
            }
            slot.tex = Some(tex);
            slot.shared_handle = shared_handle;
            slot.registered = reg.registeredResource;
        }
        handles.push(slot.shared_handle);
    }
    *tex_handles_out.lock() = handles.clone();
    Ok(handles)
}

#[allow(clippy::too_many_arguments)]
fn init_av1_encoder(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    d3d_device: &ID3D11Device,
    cfg: &AppConfig,
    width: u32,
    height: u32,
    fps: u32,
    gop_frames: u32,
    replay_active: bool,
    defer_slot_textures: bool,
) -> Result<(Vec<NvencSlot>, usize, u32)> {
    let get_preset = fns
        .nvEncGetEncodePresetConfigEx
        .ok_or_else(|| anyhow!("nvEncGetEncodePresetConfigEx missing"))?;
    let init_fn = fns
        .nvEncInitializeEncoder
        .ok_or_else(|| anyhow!("nvEncInitializeEncoder missing"))?;
    let reg_fn = fns
        .nvEncRegisterResource
        .ok_or_else(|| anyhow!("nvEncRegisterResource missing"))?;
    let create_bs_fn = fns
        .nvEncCreateBitstreamBuffer
        .ok_or_else(|| anyhow!("nvEncCreateBitstreamBuffer missing"))?;

    let enc = &cfg.encoder;
    let preset_guid = preset_to_guid(enc.nvenc_preset);
    let tuning = tune_to_abi(enc.nvenc_tune);

    let mut preset_cfg = Box::new(NV_ENC_PRESET_CONFIG::ZERO);
    preset_cfg.version = abi::NV_ENC_PRESET_CONFIG_VER;
    preset_cfg.presetCfg.version = abi::NV_ENC_CONFIG_VER;
    nv_check(
        fns,
        encoder,
        "nvEncGetEncodePresetConfigEx(AV1)",
        unsafe {
            get_preset(
                encoder,
                abi::NV_ENC_CODEC_AV1_GUID,
                preset_guid,
                tuning,
                &mut *preset_cfg,
            )
        },
    )?;

    let mut enc_cfg = Box::new(preset_cfg.presetCfg);
    enc_cfg.version = abi::NV_ENC_CONFIG_VER;
    enc_cfg.profileGUID = abi::NV_ENC_AV1_PROFILE_MAIN_GUID;
    enc_cfg.gopLength = gop_frames;
    // CRITICAL: Force strict IPPP display order (frameIntervalP = 1, zero B-frame reordering).
    // IVF carries a single timestamp per packet (no separate DTS/CTTS); leaving preset B-frames
    // enabled caused NVENC to output frames in decode order (0, 4, 2, 1, 3...), producing visible
    // back-and-forth frame jitter AND wasting 3-4 extra 4K VRAM/bitstream slots!
    enc_cfg.frameIntervalP = 1;

    let mut rc = enc_cfg.rcParams;
    rc.version = abi::NV_ENC_RC_PARAMS_VER;
    let mut rc_bits = rc.bitfields;

    // Disable CUDA lookahead & multipass in ConstQP (QP is fixed — they waste GPU shaders & VRAM!)
    let mut vbr_max_kbps: u32 = 0;
    match enc.rate_control {
        RateControlMode::VbrCq => {
            // Setting explicit maxBitRate/VBV in NVENC AV1 VBR-CQ eliminates NVIDIA's broken
            // maxBitRate=0 level cliff (CQ<=22 unconstrained 90+ Mbps vs CQ>=23 Level 4.1 20 Mbps clamp)
            // and guarantees the Replay Buffer's full duration fits inside its configured RAM budget!
            vbr_max_kbps = cfg.effective_vbr_max_bitrate_kbps(width, height, fps, replay_active);
            let max_bps = vbr_max_kbps.saturating_mul(1000);
            rc.rateControlMode = abi::NV_ENC_PARAMS_RC_VBR;
            rc.averageBitRate = 0;
            rc.maxBitRate = max_bps;
            // CRITICAL: Leave vbvBufferSize = 0 & vbvInitialDelay = 0 in VBR-CQ mode!
            // Non-zero VBV with averageBitRate=0 causes NVENC AV1 to saturate maxBitRate even on
            // static frames; maxBitRate alone caps spikes cleanly while calm frames stay <1 Mbps.
            rc.vbvBufferSize = 0;
            rc.vbvInitialDelay = 0;
            rc.targetQuality = enc.cq_level.clamp(10, 63) as u8;
            rc.targetQualityLSB = 0;
            rc.multiPass = match enc.multipass {
                MultipassMode::Disabled => abi::NV_ENC_MULTI_PASS_DISABLED,
                MultipassMode::QuarterRes => abi::NV_ENC_TWO_PASS_QUARTER_RESOLUTION,
                MultipassMode::FullRes => abi::NV_ENC_TWO_PASS_FULL_RESOLUTION,
            };
        }
        RateControlMode::ConstQp => {
            rc.rateControlMode = abi::NV_ENC_PARAMS_RC_CONSTQP;
            let q = ((enc.cq_level.clamp(10, 63) as u32) * 4).clamp(20, 250);
            rc.constQP = abi::NV_ENC_QP {
                qpInterP: q,
                qpInterB: q,
                qpIntra: q,
            };
            rc.multiPass = abi::NV_ENC_MULTI_PASS_DISABLED;
            rc.lookaheadDepth = 0;
            rc_bits = abi::NV_ENC_RC_PARAMS::enableLookahead.insert(rc_bits, 0);
        }
        RateControlMode::Cbr => {
            rc.rateControlMode = abi::NV_ENC_PARAMS_RC_CBR;
            let bps = enc.bitrate_kbps.max(500).saturating_mul(1000);
            rc.averageBitRate = bps;
            rc.maxBitRate = bps;
            rc.vbvBufferSize = bps;
            rc.vbvInitialDelay = bps;
            rc.multiPass = match enc.multipass {
                MultipassMode::Disabled => abi::NV_ENC_MULTI_PASS_DISABLED,
                MultipassMode::QuarterRes => abi::NV_ENC_TWO_PASS_QUARTER_RESOLUTION,
                MultipassMode::FullRes => abi::NV_ENC_TWO_PASS_FULL_RESOLUTION,
            };
        }
    }

    // Spatial AQ only helps rate-controlled modes (VBR/CBR); in ConstQP it burns extra CUDA 3D shaders!
    let use_spatial_aq = enc.spatial_aq && enc.rate_control != RateControlMode::ConstQp;
    rc_bits = abi::NV_ENC_RC_PARAMS::enableAQ.insert(rc_bits, u32::from(use_spatial_aq));
    if use_spatial_aq {
        rc_bits = abi::NV_ENC_RC_PARAMS::aqStrength.insert(rc_bits, 8);
    }

    if enc.rate_control != RateControlMode::ConstQp
        && enc.rc_lookahead > 0
        && enc.nvenc_tune != NvencTune::Ll
        && enc.nvenc_tune != NvencTune::Ull
    {
        rc_bits = abi::NV_ENC_RC_PARAMS::enableLookahead.insert(rc_bits, 1);
        rc.lookaheadDepth = enc.rc_lookahead.min(32) as u16;
    } else {
        rc_bits = abi::NV_ENC_RC_PARAMS::enableLookahead.insert(rc_bits, 0);
        rc.lookaheadDepth = 0;
    }
    rc.bitfields = rc_bits;
    enc_cfg.rcParams = rc;

    let effective_lookahead = if abi::NV_ENC_RC_PARAMS::enableLookahead.extract(rc.bitfields) != 0 {
        rc.lookaheadDepth as usize
    } else {
        0
    };

    let mut av1 = unsafe { enc_cfg.encodeCodecConfig.av1Config };
    av1.idrPeriod = gop_frames;
    let mut av1_bits = av1.bitfields;
    av1_bits = abi::NV_ENC_CONFIG_AV1::repeatSeqHdr.insert(av1_bits, 1);
    av1_bits = abi::NV_ENC_CONFIG_AV1::disableSeqHdr.insert(av1_bits, 0);
    av1_bits = abi::NV_ENC_CONFIG_AV1::outputAnnexBFormat.insert(av1_bits, 0);
    av1_bits = abi::NV_ENC_CONFIG_AV1::chromaFormatIDC.insert(av1_bits, 1);
    av1_bits = abi::NV_ENC_CONFIG_AV1::inputPixelBitDepthMinus8.insert(av1_bits, 0);
    av1_bits = abi::NV_ENC_CONFIG_AV1::pixelBitDepthMinus8
        .insert(av1_bits, if enc.ten_bit { 2 } else { 0 });
    av1.bitfields = av1_bits;
    av1.colorPrimaries = abi::NV_ENC_VUI_COLOR_PRIMARIES_BT709;
    av1.transferCharacteristics = abi::NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
    av1.matrixCoefficients = abi::NV_ENC_VUI_MATRIX_COEFFS_BT709;
    av1.colorRange = 0;
    av1.useBFramesAsRef = abi::NV_ENC_BFRAME_REF_MODE_DISABLED;
    // Hardware Video Encode silicon optimization:
    // - At 1440p/4K on P1-P5, 8x8 min partition skips costly 4x4 micro-block search with no visible loss.
    // - On P1-P4, single forward reference cuts NVENC motion-estimation silicon cycles (~6% faster).
    if width >= 2560
        && matches!(
            enc.nvenc_preset,
            NvencPreset::P1
                | NvencPreset::P2
                | NvencPreset::P3
                | NvencPreset::P4
                | NvencPreset::P5
        )
    {
        av1.minPartSize = abi::NV_ENC_AV1_PART_SIZE_8x8;
    }
    if matches!(
        enc.nvenc_preset,
        NvencPreset::P1 | NvencPreset::P2 | NvencPreset::P3 | NvencPreset::P4
    ) {
        av1.numFwdRefs = abi::NV_ENC_NUM_REF_FRAMES_1;
        av1.maxNumRefFramesInDPB = 2;
    }
    enc_cfg.encodeCodecConfig.av1Config = av1;

    let mut init_params = Box::new(NV_ENC_INITIALIZE_PARAMS::ZERO);
    init_params.version = abi::NV_ENC_INITIALIZE_PARAMS_VER;
    init_params.encodeGUID = abi::NV_ENC_CODEC_AV1_GUID;
    init_params.presetGUID = preset_guid;
    init_params.tuningInfo = tuning;
    init_params.encodeWidth = width;
    init_params.encodeHeight = height;
    init_params.darWidth = width;
    init_params.darHeight = height;
    init_params.frameRateNum = fps;
    init_params.frameRateDen = 1;
    init_params.enableEncodeAsync = 0;
    init_params.enablePTD = 1;
    init_params.maxEncodeWidth = width;
    init_params.maxEncodeHeight = height;
    init_params.bufferFormat = abi::NV_ENC_BUFFER_FORMAT_ARGB;
    init_params.encodeConfig = &mut *enc_cfg;

    nv_check(fns, encoder, "nvEncInitializeEncoder(AV1)", unsafe {
        init_fn(encoder, &mut *init_params)
    })?;

    let b_frames = (enc_cfg.frameIntervalP - 1).max(0) as usize;
    // 4-slot minimum absorbs 1-frame NVENC pipeline + compositor + 99%-GPU spikes (dropped=0)
    // while saving ~74 MB VRAM at 4K (~19 MB at 1080p) vs 6 slots!
    let slot_count = (b_frames + effective_lookahead + 4).clamp(4, 38);
    let mut slots = Vec::with_capacity(slot_count);
    let defer_now = defer_slot_textures && effective_lookahead == 0;

    for _ in 0..slot_count {
        let (tex, shared_handle, registered) = if defer_now {
            // Defer D3D11<->D3D12 texture allocation on 1:1 unfiltered DirectWgc scenes
            // (saves 132 MB VRAM @ 4K / 33 MB @ 1080p; materialized lazily if a filter is enabled!).
            (None, 0, std::ptr::null_mut())
        } else {
            let (tex, shared_handle) =
                match create_shared_nvenc_slot_texture(d3d_device, width, height) {
                    Ok(v) => v,
                    Err(e) => {
                        cleanup_nvenc_slots(fns, encoder, &mut slots);
                        return Err(e);
                    }
                };

            let mut reg = NV_ENC_REGISTER_RESOURCE::ZERO;
            reg.version = abi::NV_ENC_REGISTER_RESOURCE_VER;
            reg.resourceType = abi::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
            reg.width = width;
            reg.height = height;
            reg.pitch = 0;
            reg.resourceToRegister = tex.as_raw();
            reg.bufferFormat = abi::NV_ENC_BUFFER_FORMAT_ARGB;
            reg.bufferUsage = abi::NV_ENC_INPUT_IMAGE;

            if let Err(e) = nv_check(fns, encoder, "nvEncRegisterResource", unsafe {
                reg_fn(encoder, &mut reg)
            }) {
                close_handle_if_nonzero(shared_handle);
                cleanup_nvenc_slots(fns, encoder, &mut slots);
                return Err(e);
            }
            (Some(tex), shared_handle, reg.registeredResource)
        };

        let mut bs = NV_ENC_CREATE_BITSTREAM_BUFFER::ZERO;
        bs.version = abi::NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
        if let Err(e) = nv_check(fns, encoder, "nvEncCreateBitstreamBuffer", unsafe {
            create_bs_fn(encoder, &mut bs)
        }) {
            if !registered.is_null() {
                if let Some(unreg) = fns.nvEncUnregisterResource {
                    unsafe {
                        let _ = unreg(encoder, registered);
                    }
                }
            }
            close_handle_if_nonzero(shared_handle);
            cleanup_nvenc_slots(fns, encoder, &mut slots);
            return Err(e);
        }

        slots.push(NvencSlot {
            tex,
            shared_handle,
            registered,
            mapped: None,
            bitstream: bs.bitstreamBuffer,
            cached_wgc: None,
            pending_wgc_surface: None,
        });
    }

    Ok((slots, effective_lookahead, vbr_max_kbps))
}

fn cleanup_nvenc_slots(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    slots: &mut Vec<NvencSlot>,
) {
    for mut s in slots.drain(..) {
        if let Some(m) = s.mapped.take() {
            if let Some(unmap) = fns.nvEncUnmapInputResource {
                unsafe {
                    let _ = unmap(encoder, m);
                }
            }
        }
        s.pending_wgc_surface = None;
        if !s.registered.is_null() {
            if let Some(unreg) = fns.nvEncUnregisterResource {
                unsafe {
                    let _ = unreg(encoder, s.registered);
                }
            }
        }
        if !s.bitstream.is_null() {
            if let Some(destroy_bs) = fns.nvEncDestroyBitstreamBuffer {
                unsafe {
                    let _ = destroy_bs(encoder, s.bitstream);
                }
            }
        }
        let h = s.shared_handle;
        drop(s);
        close_handle_if_nonzero(h);
    }
}

fn cleanup_nvenc(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    slots: &mut Vec<NvencSlot>,
) {
    cleanup_nvenc_slots(fns, encoder, slots);
    if !encoder.is_null() {
        if let Some(destroy) = fns.nvEncDestroyEncoder {
            unsafe {
                let _ = destroy(encoder);
            }
        }
    }
}

fn close_handle_if_nonzero(h: isize) {
    if h != 0 {
        unsafe {
            let _ = CloseHandle(HANDLE(h as *mut _));
        }
    }
}
