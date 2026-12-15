# Kestrel — Lightweight Rust AV1 Studio Recorder

A lightweight, GPU-accelerated Windows screen recorder and replay buffer written in Rust, tailored for **NVIDIA RTX 50 / 40 series `av1_nvenc`**.

## Features

- **Native Windows Graphics Capture (WGC)**: Low-overhead Display Capture and Window Capture (plus Image Overlay and Color Backdrop sources), with cursor toggle, borderless capture on Windows 11, and automatic resize handling.
- **Dedicated GPU `wgpu` Compositor & Live Preview**: Runs offscreen on DirectX 12 at locked 30 / 60 / 120 FPS (continues recording cleanly even when minimized), with interactive drag-to-move and corner-resize directly on the preview canvas.
- **Real-Time WGSL GPU Filters**:
  - **Sharpen**: Contrast Adaptive Sharpening (5-tap CAS) with presets.
  - **Color Correction**: Gamma, Contrast, Brightness, Saturation, Hue Shift, Opacity, and Color Multiply tint.
  - **Transform & Crop**: Position, size, and normalized Left/Right/Top/Bottom cropping.
- **GPU RGBA → NV12 (BT.709) Compute Shader**: Converts composited frames directly on the GPU before readback, cutting memory/pipe bandwidth by 2.67× with accurate BT.709 color metadata.
- **RTX 50 Series AV1 NVENC Pipeline**:
  - Supports `av1_nvenc` presets (`P1`–`P7`), tuning (`HQ`, `UHQ`, `LL`, `ULL`), `VBR + CQ`, `CQP`, `CBR`, 10-bit AV1 (`-highbitdepth 1`), Multipass (`disabled` / `qres` / `fullres`), Spatial AQ, and RC Lookahead, plus `libsvtav1` CPU fallback.
  - Single-NVENC architecture: simultaneous **Recording** and **Replay Buffer** share one hardware encoder session.
- **Zero-Disk In-Memory Replay Buffer**: Keeps GOP-aligned fragmented AV1 + multi-track audio segments in RAM with zero background disk writes. Pressing the global hotkey (`Alt+4`) instantly remuxes the last N seconds into a seekable `.mp4` or `.mkv`.
- **Multi-Track WASAPI Audio Mixer (4 Tracks)**:
  - Captures **Desktop Loopback**, **Microphones**, and **Per-App Process Audio** (Windows 10/11 WASAPI Process Loopback).
  - Live stereo peak/RMS VU meters with peak-hold indicators, dB volume faders, per-source Noise Gate, and `[1][2][3][4]` track routing pills written as named audio tracks in `.mp4`/`.mkv`.
- **Global Hotkeys**: Work even inside fullscreen games (`Ctrl+Shift+R` Record, `Ctrl+Shift+B` Replay Buffer, `Alt+4` Save Replay, `Ctrl+Shift+M` Mute Mic).

## Requirements

- Windows 10 (2004+) / Windows 11
- `ffmpeg` on `PATH` compiled with `av1_nvenc` (e.g., gyan.dev FFmpeg full build)
- NVIDIA RTX 40 / 50 series GPU for hardware AV1 encoding (or CPU `libsvtav1` fallback)

## Build & Run

```powershell
# Run optimized release build
cargo run --release

# Run automated hardware end-to-end self-test (writes AV1 MKV recording + replay to %TEMP%\kestrel_selftest)
cargo run --release -- --selftest
```
