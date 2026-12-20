# StudioLite

I built StudioLite because I wanted a fast, lightweight screen recorder for Windows that doesn't eat up resources in the background while gaming. It's written in Rust using DirectX 12 (`wgpu`), Windows Graphics Capture (WGC), native zero-copy D3D11 NVENC AV1, multi-vendor GPU/CPU encoders, and WASAPI multi-track audio.

**Download:** Grab [`StudioLite-Setup-1.0.0.exe`](https://github.com/KrishTday/StudioLite/releases/latest) from the Releases page (Windows 10/11, 64-bit).

## StudioLite vs OBS Studio

Measured idle on the same Windows PC (**Ryzen 7 5700X3D · 16 threads · NVIDIA GeForce RTX 5070**):

| Metric | StudioLite v1.0.0 | OBS Studio | Difference |
| --- | ---: | ---: | --- |
| **Disk usage (installed)** | `12.3 MB` | `548.8 MB` | **~44.6× smaller** (`97.8%` less) |
| **Installer size** | `5.8 MB` | — | Single lightweight `.exe` setup |
| **RAM (Working Set, idle)** | `124.9 MB` | `186.6 MB` | **33% less** |
| **RAM (Private Memory, idle)** | `202.0 MB` | `553.7 MB` | **64% less** (`2.7×` smaller) |
| **CPU usage (idle)** | `0.02%` | `1.15%` | **~57× lower** |
| **GPU usage (idle)** | `0.00%` | `2.44%` | **Effectively 0% idle** |

*Note: Idle measurements were sampled after a 6s startup settle over a 4s window with no active recording or sources configured. Active recording usage will vary depending on resolution, FPS, and encoder.*

## Features

- **Zero-copy 60 FPS capture** — WGC → D3D11 NVENC AV1 path with low CPU overhead, adaptive temporal sampling for VRR/G-Sync displays, and official RTSS hook opt-out (`RTSSHooksCompatibility = 0`).
- **Multi-vendor encoder support** — NVIDIA NVENC (AV1, HEVC, H.264), AMD AMF (AV1, HEVC, H.264), Intel QuickSync (AV1, HEVC, H.264), and CPU (SVT-AV1, x264) with CQP / VBR-CQ / CBR tuning.
- **Zero-disk in-memory Replay Buffer** — stays within a strict RAM budget during long sessions and saves instant `+faststart` MP4/MKV clips.
- **Live GPU filters & Preview Projector** — single-pass FidelityFX CAS Sharpen + color correction shader, plus a zero-copy DX12 preview window (`F11` Fullscreen, `T` On Top, `H` Hide from Capture).
- **7 built-in themes** — *Obsidian Dark*, *Pitch Black (OLED)*, *Sakura Blossom*, *Nord Frost*, *Tokyo Night*, *Crimson Stealth*, and *Emerald Matcha*.
- **Multi-track WASAPI audio** — mic, desktop loopback, and per-app process loopback across 4 independent audio tracks.

## Installing

1. Download **`StudioLite-Setup-1.0.0.exe`** (installer) or **`StudioLite.exe`** (portable) from [Releases](https://github.com/KrishTday/StudioLite/releases/tag/v1.0.0).
2. Run the installer — no admin prompt required by default, installs to `%LOCALAPPDATA%\Programs\StudioLite` with Start Menu shortcut (and optional Desktop shortcut).
3. Make sure **`ffmpeg`** is installed and on your `PATH` if you use software/non-NVENC encoders.

## Building from source

```powershell
cargo build --release
```

Requires Rust, the Windows 10/11 SDK (`rc.exe` for icon embedding), and `ffmpeg` on `PATH`.
To rebuild the Windows installer yourself (requires Inno Setup 6):

```powershell
iscc installer\StudioLite.iss
```
