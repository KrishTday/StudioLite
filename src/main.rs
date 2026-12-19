#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod capture;
mod compositor;
mod config;
mod encoder;
mod hotkeys;
mod state;
mod ui;

use anyhow::Result;

/// Official RivaTuner Statistics Server (RTSS) developer opt-out symbol (`DWORD = 0`).
/// Exported into `kestrel-rec.exe`'s PE Export Directory via `build.rs`
/// (`/EXPORT:RTSSHooksCompatibility,DATA`) so `RTSSHooks64.dll` skips hooking Kestrel's
/// DX12/D3D11 pipelines — preventing RTSS frametime graph spikes and Present-hook jitter.
#[no_mangle]
#[used]
#[allow(non_upper_case_globals)]
pub static RTSSHooksCompatibility: u32 = 0x0000_0000;

fn main() -> Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default()
            .default_filter_or("StudioLite=info,kestrel_rec=info,wgpu=warn,naga=warn"),
    )
    .init();

    // Optional headless self-test CLI flags for automated end-to-end verification
    if std::env::args().any(|a| a == "--dcomp-test") {
        return ui::dcomp_presenter::run_dcomp_selftest();
    }
    if std::env::args().any(|a| a == "--selftest") {
        return run_headless_selftest();
    }

    // Single-instance guard: if Kestrel is already running, restore/focus its existing window and exit
    // instead of spawning a duplicate GPU/WGC/NVENC process.
    let Some(_instance_lock) = acquire_single_instance_lock() else {
        focus_existing_kestrel_window();
        return Ok(());
    };

    // Opt out of Windows 11 EcoQoS & background timer-resolution throttling so our 60 FPS
    // frame pacer stays sub-millisecond accurate even when occluded behind fullscreen games.
    disable_windows_power_throttling();

    ui::window_host::run_kestrel_gui()
}

fn disable_windows_power_throttling() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    unsafe {
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

struct SingleInstanceGuard(windows::Win32::Foundation::HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

fn acquire_single_instance_lock() -> Option<SingleInstanceGuard> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    let name = HSTRING::from("Local\\StudioLite_SingleInstance_Mutex");
    unsafe {
        let Ok(handle) = CreateMutexW(None, false, PCWSTR(name.as_ptr())) else {
            return None;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

fn focus_existing_kestrel_window() {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, FindWindowW, GetWindowThreadProcessId,
        IsIconic, SetForegroundWindow, ShowWindow, ASFW_ANY, SW_RESTORE, SW_SHOW,
    };

    let title = HSTRING::from(ui::window_host::MAIN_WINDOW_TITLE);
    // Retry briefly in case the primary instance is mid-startup (~100-500ms)
    for _ in 0..8 {
        unsafe {
            if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) {
                if !hwnd.0.is_null() {
                    let mut pid: u32 = 0;
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    let _ = AllowSetForegroundWindow(if pid != 0 { pid } else { ASFW_ANY });
                    if IsIconic(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    } else {
                        let _ = ShowWindow(hwnd, SW_SHOW);
                    }
                    let _ = BringWindowToTop(hwnd);
                    let _ = SetForegroundWindow(hwnd);
                    return;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
}

/// Runs a real end-to-end hardware test:
/// WGC Display Capture -> GPU wgpu Compositor (Sharpen + Color Correction + NV12 shader)
/// -> WASAPI Multi-Track Audio -> RTX 50 av1_nvenc Recording + Replay Buffer Save!
fn run_headless_selftest() -> Result<()> {
    use crate::audio::AudioMixerEngine;
    use crate::compositor::EngineThread;
    use crate::config::AppConfig;
    use crate::encoder::EncoderController;
    use crate::state::SharedRuntime;
    use parking_lot::RwLock;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;

    println!("[selftest] Starting StudioLite end-to-end GPU studio pipeline test...");
    let mut cfg = AppConfig::default();
    if std::env::args().any(|a| a == "--hevc") {
        cfg.encoder.encoder = crate::config::VideoEncoderKind::NvencHevc;
    } else if std::env::args().any(|a| a == "--h264") {
        cfg.encoder.encoder = crate::config::VideoEncoderKind::NvencH264;
    }
    for arg in std::env::args() {
        match arg.as_str() {
            "--preset=performance" => crate::config::EncoderProfilePreset::Performance.apply(&mut cfg),
            "--preset=balanced" => crate::config::EncoderProfilePreset::Balanced.apply(&mut cfg),
            "--preset=optimized" => crate::config::EncoderProfilePreset::Optimized.apply(&mut cfg),
            "--preset=quality" => crate::config::EncoderProfilePreset::Quality.apply(&mut cfg),
            _ => {}
        }
    }
    if std::env::args().any(|a| a == "--4k") {
        cfg.video.canvas_width = 3840;
        cfg.video.canvas_height = 2160;
        if let Some(scene) = cfg.active_scene_mut() {
            if let Some(src) = scene.sources.first_mut() {
                src.transform.width = 3840.0;
                src.transform.height = 2160.0;
            }
        }
    }
    let out_dir = std::env::temp_dir().join("kestrel_selftest");
    let _ = std::fs::remove_dir_all(&out_dir);
    std::fs::create_dir_all(&out_dir)?;
    cfg.output_dir = out_dir.to_string_lossy().to_string();
    cfg.replay.duration_secs = 6;
    cfg.replay.gop_secs = 2;

    // Enable Sharpen & Color Correction on the default display source unless --direct is passed
    if !std::env::args().any(|a| a == "--direct") {
        if let Some(scene) = cfg.active_scene_mut() {
            if let Some(src) = scene.sources.first_mut() {
                src.filters.sharpen.enabled = true;
                src.filters.sharpen.sharpness = 0.25;
                src.filters.color_correction.enabled = true;
                src.filters.color_correction.saturation = 0.15;
                src.filters.color_correction.contrast = 0.08;
            }
        }
    }

    let config = Arc::new(RwLock::new(cfg));
    let runtime = SharedRuntime::new();
    // Headless self-test has no UI window — match real gaming/minimized mode (zero wasted preview DMA copies!)
    runtime.ui_visible.store(false, Ordering::Relaxed);
    let audio = AudioMixerEngine::new(config.clone(), runtime.clone());
    let encoder = EncoderController::new(config.clone(), runtime.clone());
    let mut engine = EngineThread::spawn(
        config.clone(),
        runtime.clone(),
        audio.clone(),
        encoder.clone(),
        None,
        None,
    );

    // Wait briefly for GPU compositor + WGC to warm up
    std::thread::sleep(Duration::from_millis(800));
    println!(
        "[selftest] GPU adapter: {}",
        runtime.stats.read().gpu_adapter_name
    );

    // Start Replay Buffer AND Recording simultaneously (single NVENC session!)
    encoder.start_replay_buffer()?;
    encoder.start_recording()?;
    println!("[selftest] Recording + Replay Buffer running for 5 seconds...");
    std::thread::sleep(Duration::from_secs(5));

    // Trigger Save Replay while recording is active
    encoder.save_replay();
    std::thread::sleep(Duration::from_millis(600));

    // Stop Recording & Replay Buffer
    encoder.stop_recording();
    encoder.stop_replay_buffer();
    std::thread::sleep(Duration::from_secs(2));

    let stats = runtime.stats.read().clone();
    println!(
        "[selftest] Stats: {:.1} FPS ({:.2} ms/frame), {:.1} Mbps, dropped={}, last='{}'",
        stats.compositor_fps,
        stats.compositor_frame_ms,
        stats.encoded_bitrate_kbps / 1000.0,
        stats.dropped_frames,
        stats.last_status_message
    );

    runtime.request_shutdown();
    engine.join();
    audio.stop_all();

    println!("[selftest] Output files in {}:", out_dir.display());
    for entry in std::fs::read_dir(&out_dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        println!("  - {} ({} bytes)", entry.path().display(), meta.len());
    }
    Ok(())
}
