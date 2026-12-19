# StudioLite

**Lightweight, ultra-low-overhead Rust GPU screen recorder & zero-disk Replay Buffer for Windows.**

Built with pure Rust, DirectX 12 (`wgpu`), Windows Graphics Capture (WGC), native zero-copy D3D11 NVENC AV1, multi-vendor GPU/CPU encoders (NVIDIA NVENC, AMD AMF, Intel QuickSync, SVT-AV1, x264), and WASAPI multi-track audio.

## Key Features

- **Ultra-Low Overhead & Silky 60 FPS Smoothness**
  - True zero-copy WGC → D3D11 NVENC AV1 path (`<1%` CPU at 4K60, `0` dropped frames).
  - Unlocks Windows 11 WGC `MinUpdateInterval` + Adaptive Nearest-Neighbor Temporal Sampling for stutter-free G-Sync / VRR capture (`60.00` sustained unique FPS, pure CFR `60/1`).
  - Official RTSS developer opt-out (`RTSSHooksCompatibility = 0`) so RivaTuner never hooks or stutters recordings.
- **Multi-Vendor Encoder Support (Ready for NVIDIA, AMD, Intel & CPU)**
  - **NVIDIA NVENC:** AV1 (zero-copy native D3D11), HEVC (H.265), H.264
  - **AMD Radeon AMF:** AV1, HEVC (H.265), H.264
  - **Intel QuickSync (QSV):** AV1, HEVC (H.265), H.264
  - **Software CPU:** SVT-AV1, x264
  - OBS-style **Recording Settings** & **Encoder Settings** (CQP, VBR-CQ, CBR, Presets, Tuning, Multipass, Look-ahead, Spatial AQ, 10-bit, Rescale Output, Custom Encoder/Muxer options).
- **Zero-Disk In-Memory Replay Buffer**
  - Strict RAM-budget enforcement prevents capacity bloat during long gaming sessions.
  - Instant `Save Replay` with `+faststart` multi-track MP4/MKV output.
- **Live GPU Filters & Preview Projector**
  - Single-pass fullscreen-triangle 1:1 FidelityFX CAS Sharpen + 3×3 Color Correction shader.
  - Zero-copy DX12 Preview Projector window (`F11` Fullscreen, `T` On Top, `H` Hide from Capture) that updates live while tuning filters.
- **7 Built-In Studio Themes**
  - *Obsidian Dark*, *Pitch Black (OLED)*, *Sakura Blossom*, *Nord Frost*, *Tokyo Night*, *Crimson Stealth*, and *Emerald Matcha* — switchable live in 1 click.
- **Multi-Track WASAPI Audio**
  - Event-driven microphone capture, Desktop Loopback, and Windows Per-Application Process Loopback across 4 independent audio tracks.

## Building

```powershell
cargo build --release
```

Requires Rust toolchain, Windows 10/11 SDK (`rc.exe` for circular icon embedding), and `ffmpeg` on `PATH`.
