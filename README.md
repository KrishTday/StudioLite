# StudioLite

I built StudioLite because I was tired of getting choppy 60 fps recordings in OBS Studio compared to ShadowPlay and other recorders, and I wanted something fast and lightweight that doesn't eat up resources in the background while gaming. It's written in Rust using DirectX 12 (`wgpu`), Windows Graphics Capture (WGC), native zero-copy D3D11 NVENC AV1, multi-vendor GPU/CPU encoders, and WASAPI multi-track audio.

**Download:** Grab [`StudioLite-Setup-1.0.0.exe`](https://github.com/KrishTday/StudioLite/releases/latest) from the Releases page (Windows 10/11, 64-bit).

## StudioLite vs OBS Studio

Measured idle on the same Windows PC (**Ryzen 7 5700X3D · 16 threads · NVIDIA GeForce RTX 5070**):

| Metric | StudioLite v1.0.0 | OBS Studio | Difference |
| --- | ---: | ---: | --- |
| **Installer size (incl. FFmpeg)** | `59.5 MB` | `185.0 MB` | **~3.1× smaller** (`67.8%` less) |
| **Disk usage (installed)** | `220.0 MB` (`12.3 MB` app) | `548.8 MB` | **~2.5× smaller** (`59.9%` less) |
| **RAM (Working Set, idle)** | `124.9 MB` | `186.6 MB` | **33% less** |
| **RAM (Private Memory, idle)** | `202.0 MB` | `553.7 MB` | **64% less** (`2.7×` smaller) |
| **CPU usage (idle)** | `0.02%` | `1.15%` | **~57× lower** |
| **GPU usage (idle)** | `0.00%` | `2.44%` | **Effectively 0% idle** |

*Note: Idle measurements were sampled after a 6s startup settle over a 4s window with no active recording or sources configured. Active recording usage will vary depending on resolution, FPS, and encoder.*

## Built-In Themes

Switch between 7 themes live right from the **Theme** menu:

| Obsidian Dark (Default) | Pitch Black (OLED) |
| :---: | :---: |
| ![Obsidian Dark](assets/themes/obsidian.png) | ![Pitch Black OLED](assets/themes/pitch-black.png) |

| Sakura Blossom | Nord Frost |
| :---: | :---: |
| ![Sakura Blossom](assets/themes/sakura.png) | ![Nord Frost](assets/themes/nord.png) |

| Tokyo Night | Crimson Stealth |
| :---: | :---: |
| ![Tokyo Night](assets/themes/tokyo-night.png) | ![Crimson Stealth](assets/themes/crimson.png) |

| Emerald Matcha | |
| :---: | :---: |
| ![Emerald Matcha](assets/themes/emerald.png) | |

## Quick Presets

Pick a 1-click encoder preset right in **Settings → Output** — no digging through confusing bitrate and multipass flags unless you want to:

- **Performance** — Max FPS & smallest file size
- **Balanced** — Light GPU usage & compact output
- **Optimized (Best)** — Zero-copy sweet spot for quality and speed
- **Quality** — Max fidelity & archival recording

![StudioLite Quick Presets](assets/presets.png)

## Features

- **Zero-copy 60 FPS capture** — WGC → D3D11 NVENC AV1 path with low CPU overhead, adaptive temporal sampling for VRR/G-Sync displays, and official RTSS hook opt-out (`RTSSHooksCompatibility = 0`).
- **Multi-vendor encoder support** — NVIDIA NVENC (AV1, HEVC, H.264), AMD AMF (AV1, HEVC, H.264), Intel QuickSync (AV1, HEVC, H.264), and CPU (SVT-AV1, x264) with CQP / VBR-CQ / CBR tuning.
- **Zero-disk in-memory Replay Buffer** — stays within a strict RAM budget during long sessions and saves instant `+faststart` MP4/MKV clips.
- **Live GPU filters & Preview Projector** — single-pass FidelityFX CAS Sharpen + color correction shader, plus a zero-copy DX12 preview window (`F11` Fullscreen, `T` On Top, `H` Hide from Capture).
- **Multi-track WASAPI audio** — mic, desktop loopback, and per-app process loopback across 4 independent audio tracks.

## Installing

1. Download **`StudioLite-Setup-1.0.0.exe`** (all-in-one installer with FFmpeg bundled) or **`StudioLite-Portable-1.0.0.exe`** (standalone portable `.exe`) from [Releases](https://github.com/KrishTday/StudioLite/releases/tag/v1.0.0).
2. Run the installer — no admin prompt required by default, installs to `%LOCALAPPDATA%\Programs\StudioLite` with a bundled `ffmpeg.exe` and Start Menu shortcut (plus optional Desktop shortcut).
3. If you use **`StudioLite-Portable-1.0.0.exe`**, either place `ffmpeg.exe` in the same folder or have `ffmpeg` on your `PATH`.

## Building from source

```powershell
cargo build --release
```

Requires Rust, the Windows 10/11 SDK (`rc.exe` for icon embedding), and `ffmpeg` on `PATH`.
To rebuild the Windows installer yourself (requires Inno Setup 6):

```powershell
iscc installer\StudioLite.iss
```
