use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

pub const NUM_AUDIO_TRACKS: usize = 4;

pub const GLOBAL_DESKTOP_1_ID: &str = "global-desktop-1";
pub const GLOBAL_DESKTOP_2_ID: &str = "global-desktop-2";
pub const GLOBAL_MIC_1_ID: &str = "global-mic-1";
pub const GLOBAL_MIC_2_ID: &str = "global-mic-2";
pub const GLOBAL_MIC_3_ID: &str = "global-mic-3";
pub const GLOBAL_MIC_4_ID: &str = "global-mic-4";

#[derive(Debug, Clone, Copy)]
pub struct GlobalAudioSlot {
    pub id: &'static str,
    pub label: &'static str,
    pub is_render: bool,
    pub default_tracks: [bool; NUM_AUDIO_TRACKS],
}

pub const GLOBAL_AUDIO_SLOTS: [GlobalAudioSlot; 6] = [
    GlobalAudioSlot {
        id: GLOBAL_DESKTOP_1_ID,
        label: "Desktop Audio",
        is_render: true,
        default_tracks: [true, true, false, false],
    },
    GlobalAudioSlot {
        id: GLOBAL_DESKTOP_2_ID,
        label: "Desktop Audio 2",
        is_render: true,
        default_tracks: [true, true, false, false],
    },
    GlobalAudioSlot {
        id: GLOBAL_MIC_1_ID,
        label: "Mic/Auxiliary Audio",
        is_render: false,
        default_tracks: [true, false, true, false],
    },
    GlobalAudioSlot {
        id: GLOBAL_MIC_2_ID,
        label: "Mic/Auxiliary Audio 2",
        is_render: false,
        default_tracks: [true, false, true, false],
    },
    GlobalAudioSlot {
        id: GLOBAL_MIC_3_ID,
        label: "Mic/Auxiliary Audio 3",
        is_render: false,
        default_tracks: [true, false, true, false],
    },
    GlobalAudioSlot {
        id: GLOBAL_MIC_4_ID,
        label: "Mic/Auxiliary Audio 4",
        is_render: false,
        default_tracks: [true, false, true, false],
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalDeviceSelection {
    Disabled,
    Default,
    Device { id: String, name: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum ThemeKind {
    #[default]
    Obsidian,
    PitchBlack,
    Sakura,
    Nord,
    TokyoNight,
    Crimson,
    Emerald,
}

impl ThemeKind {
    pub const ALL: [Self; 7] = [
        Self::Obsidian,
        Self::PitchBlack,
        Self::Sakura,
        Self::Nord,
        Self::TokyoNight,
        Self::Crimson,
        Self::Emerald,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Obsidian => "Obsidian Dark (Default)",
            Self::PitchBlack => "Pitch Black (OLED)",
            Self::Sakura => "Sakura Blossom",
            Self::Nord => "Nord Frost",
            Self::TokyoNight => "Tokyo Night",
            Self::Crimson => "Crimson Stealth",
            Self::Emerald => "Emerald Matcha",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub scenes: Vec<Scene>,
    pub active_scene_id: String,
    pub audio_sources: Vec<AudioSourceConfig>,
    pub audio_track_names: [String; NUM_AUDIO_TRACKS],
    pub video: VideoConfig,
    pub encoder: EncoderConfig,
    pub replay: ReplayConfig,
    pub hotkeys: HotkeysConfig,
    pub output_dir: String,
    #[serde(default)]
    pub theme: ThemeKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scene {
    pub id: String,
    pub name: String,
    pub sources: Vec<SourceConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceConfig {
    pub id: String,
    pub name: String,
    pub visible: bool,
    pub locked: bool,
    pub kind: SourceKind,
    pub transform: SourceTransform,
    pub filters: SourceFilters,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SourceKind {
    Display {
        device_name: String,
        friendly_name: String,
        capture_cursor: bool,
    },
    Window {
        title: String,
        process_name: String,
        capture_cursor: bool,
    },
    Image {
        path: String,
    },
    Color {
        rgba: [u8; 4],
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceTransform {
    /// Position & size in canvas pixels
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Normalized crop fractions (0.0 .. 0.45)
    pub crop_left: f32,
    pub crop_right: f32,
    pub crop_top: f32,
    pub crop_bottom: f32,
}

impl SourceTransform {
    pub fn full_canvas(w: u32, h: u32) -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: w as f32,
            height: h as f32,
            crop_left: 0.0,
            crop_right: 0.0,
            crop_top: 0.0,
            crop_bottom: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SourceFilters {
    pub color_correction: ColorCorrectionFilter,
    pub sharpen: SharpenFilter,
}

impl SourceFilters {
    /// Default GPU filter preset automatically applied to every newly added source.
    pub fn new_source_default() -> Self {
        Self {
            sharpen: SharpenFilter {
                enabled: true,
                sharpness: 0.22,
            },
            color_correction: ColorCorrectionFilter {
                enabled: true,
                gamma: 0.0,
                contrast: 0.0,
                brightness: 0.0,
                saturation: 0.26,
                hue_shift: 0.0,
                opacity: 1.0,
                color_multiply: [1.0, 1.0, 1.0],
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColorCorrectionFilter {
    pub enabled: bool,
    /// -3.0 ..= 3.0 (0.0 = neutral)
    pub gamma: f32,
    /// -2.0 ..= 2.0 (0.0 = neutral)
    pub contrast: f32,
    /// -1.0 ..= 1.0 (0.0 = neutral)
    pub brightness: f32,
    /// -1.0 ..= 5.0 (0.0 = neutral)
    pub saturation: f32,
    /// -180.0 ..= 180.0 degrees
    pub hue_shift: f32,
    /// 0.0 ..= 1.0
    pub opacity: f32,
    /// RGB multiplier tint (0.0..=1.0 each)
    pub color_multiply: [f32; 3],
}

impl Default for ColorCorrectionFilter {
    fn default() -> Self {
        Self {
            enabled: false,
            gamma: 0.0,
            contrast: 0.0,
            brightness: 0.0,
            saturation: 0.0,
            hue_shift: 0.0,
            opacity: 1.0,
            color_multiply: [1.0, 1.0, 1.0],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharpenFilter {
    pub enabled: bool,
    /// 0.0 ..= 1.0 (OBS default ~0.08 - 0.20)
    pub sharpness: f32,
}

impl Default for SharpenFilter {
    fn default() -> Self {
        Self {
            enabled: false,
            sharpness: 0.15,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioSourceConfig {
    pub id: String,
    pub name: String,
    pub kind: AudioSourceKind,
    /// Volume in dB (-60.0 ..= 12.0; -60 acts as floor)
    pub volume_db: f32,
    pub muted: bool,
    pub noise_gate_enabled: bool,
    pub noise_gate_threshold_db: f32,
    /// Routing matrix for Tracks 1..=4
    pub tracks: [bool; NUM_AUDIO_TRACKS],
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum AudioSourceKind {
    DesktopLoopback {
        /// None = Windows Default Playback Device
        device_id: Option<String>,
        device_name: String,
    },
    Microphone {
        /// None = Windows Default Recording Device
        device_id: Option<String>,
        device_name: String,
    },
    ProcessLoopback {
        process_name: String,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoConfig {
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub fps: u32,
    #[serde(default = "default_true")]
    pub preview_enabled: bool,
    /// Show floating REC / Replay / resolution badges on top of the preview canvas (off by default).
    #[serde(default)]
    pub preview_overlays: bool,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            canvas_width: 1920,
            canvas_height: 1080,
            fps: 60,
            preview_enabled: true,
            preview_overlays: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum VideoEncoderKind {
    NvencAv1,
    NvencHevc,
    NvencH264,
    AmfAv1,
    AmfHevc,
    AmfH264,
    QsvAv1,
    QsvHevc,
    QsvH264,
    SvtAv1,
    X264,
}

impl VideoEncoderKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::NvencAv1 => "NVIDIA NVENC AV1 (RTX 40/50 — Zero-Copy)",
            Self::NvencHevc => "NVIDIA NVENC HEVC / H.265",
            Self::NvencH264 => "NVIDIA NVENC H.264",
            Self::AmfAv1 => "AMD HW AV1 (AMF — RX 7000/9000)",
            Self::AmfHevc => "AMD HW HEVC / H.265 (AMF)",
            Self::AmfH264 => "AMD HW H.264 (AMF)",
            Self::QsvAv1 => "Intel QuickSync AV1 (Arc / Core Ultra)",
            Self::QsvHevc => "Intel QuickSync HEVC / H.265",
            Self::QsvH264 => "Intel QuickSync H.264",
            Self::SvtAv1 => "SVT-AV1 (CPU Software)",
            Self::X264 => "x264 (CPU Software H.264)",
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::NvencAv1 => "NVENC AV1",
            Self::NvencHevc => "NVENC HEVC",
            Self::NvencH264 => "NVENC H.264",
            Self::AmfAv1 => "AMD AV1",
            Self::AmfHevc => "AMD HEVC",
            Self::AmfH264 => "AMD H.264",
            Self::QsvAv1 => "QSV AV1",
            Self::QsvHevc => "QSV HEVC",
            Self::QsvH264 => "QSV H.264",
            Self::SvtAv1 => "SVT-AV1",
            Self::X264 => "x264",
        }
    }

    pub fn is_nvenc(&self) -> bool {
        matches!(self, Self::NvencAv1 | Self::NvencHevc | Self::NvencH264)
    }

    pub fn is_amf(&self) -> bool {
        matches!(self, Self::AmfAv1 | Self::AmfHevc | Self::AmfH264)
    }

    pub fn is_cpu(&self) -> bool {
        matches!(self, Self::SvtAv1 | Self::X264)
    }

    pub fn supports_10bit(&self) -> bool {
        matches!(
            self,
            Self::NvencAv1 | Self::NvencHevc | Self::AmfAv1 | Self::AmfHevc | Self::QsvAv1 | Self::QsvHevc
        )
    }

    pub fn is_av1(&self) -> bool {
        matches!(
            self,
            Self::NvencAv1 | Self::AmfAv1 | Self::QsvAv1 | Self::SvtAv1
        )
    }

    /// Valid Constant Quality / CRF range for this codec (`0..=63` for AV1, `0..=51` for H.264/HEVC).
    pub fn cq_range(&self) -> (u32, u32) {
        if self.is_av1() {
            (14, 63)
        } else {
            (10, 51)
        }
    }
}

/// One-click prebuilt encoder presets tuned across CPU, GPU, RAM, file size, and visual quality
/// for NVIDIA NVENC, AMD AMF, Intel QuickSync, and CPU encoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderProfilePreset {
    Performance,
    Balanced,
    Optimized,
    Quality,
}

impl EncoderProfilePreset {
    pub const ALL: [Self; 4] = [
        Self::Performance,
        Self::Balanced,
        Self::Optimized,
        Self::Quality,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Performance => "Performance",
            Self::Balanced => "Balanced",
            Self::Optimized => "Optimized",
            Self::Quality => "Quality",
        }
    }

    pub fn subtitle(&self) -> &'static str {
        match self {
            Self::Performance => "Max FPS • Smallest",
            Self::Balanced => "Light GPU • Compact",
            Self::Optimized => "Best Overall • Zero-Copy",
            Self::Quality => "Max Fidelity • Archival",
        }
    }

    /// Codec-calibrated CQ/CRF target: AV1 uses a 0–63 scale (where CQ 30 matches H.264/HEVC CQ 21),
    /// preventing runaway 80+ Mbps bitrates and premature Replay Buffer RAM eviction on AV1.
    pub fn cq_for(&self, encoder: VideoEncoderKind) -> u32 {
        if encoder.is_av1() {
            match self {
                Self::Performance => 38,
                Self::Balanced => 34,
                Self::Optimized => 30,
                Self::Quality => 26,
            }
        } else {
            match self {
                Self::Performance => 28,
                Self::Balanced => 24,
                Self::Optimized => 21,
                Self::Quality => 18,
            }
        }
    }

    pub fn profile_summary(&self, encoder: VideoEncoderKind) -> &'static str {
        if encoder.is_av1() {
            match self {
                Self::Performance => {
                    "CPU: Ultra-Low  •  GPU: Minimal  •  RAM: Lowest  •  File Size: Smallest  •  Quality: Good (AV1 CQ 38)"
                }
                Self::Balanced => {
                    "CPU: Ultra-Low  •  GPU: Very Low  •  RAM: Low  •  File Size: Small  •  Quality: High (AV1 CQ 34)"
                }
                Self::Optimized => {
                    "CPU: Ultra-Low  •  GPU: Low  •  RAM: Low (Zero-Copy)  •  File Size: Balanced  •  Quality: Crisp (AV1 CQ 30)"
                }
                Self::Quality => {
                    "CPU: Low  •  GPU: Moderate (Look-Ahead)  •  RAM: Medium  •  File Size: Large  •  Quality: Archival (AV1 CQ 26)"
                }
            }
        } else {
            match self {
                Self::Performance => {
                    "CPU: Ultra-Low  •  GPU: Minimal  •  RAM: Lowest  •  File Size: Smallest  •  Quality: Good (CQ 28)"
                }
                Self::Balanced => {
                    "CPU: Ultra-Low  •  GPU: Very Low  •  RAM: Low  •  File Size: Small  •  Quality: High (CQ 24)"
                }
                Self::Optimized => {
                    "CPU: Ultra-Low  •  GPU: Low  •  RAM: Low  •  File Size: Balanced  •  Quality: Crisp (CQ 21)"
                }
                Self::Quality => {
                    "CPU: Low  •  GPU: Moderate (Look-Ahead)  •  RAM: Medium  •  File Size: Large  •  Quality: Archival (CQ 18)"
                }
            }
        }
    }

    /// Applies this prebuilt preset to `config.encoder` and `config.replay.gop_secs`,
    /// preserving the user's selected GPU encoder, container, audio codec, and rescale choices.
    pub fn apply(&self, config: &mut AppConfig) {
        let enc = &mut config.encoder;
        let kind = enc.encoder;
        let can_10bit = kind.supports_10bit();
        enc.rate_control = RateControlMode::VbrCq;
        enc.cq_level = self.cq_for(kind);
        enc.b_frames = 0; // Strict IPPP order = zero B-frame reordering jitter & lower VRAM
        config.replay.gop_secs = 2;

        match self {
            Self::Performance => {
                enc.nvenc_preset = NvencPreset::P2;
                enc.nvenc_tune = NvencTune::Ll;
                enc.multipass = MultipassMode::Disabled;
                enc.ten_bit = false;
                enc.spatial_aq = false;
                enc.rc_lookahead = 0;
                enc.amf_quality = AmfQuality::Speed;
                enc.cpu_preset = CpuPreset::Ultrafast;
                enc.audio_bitrate_kbps = 160;
            }
            Self::Balanced => {
                enc.nvenc_preset = NvencPreset::P4;
                enc.nvenc_tune = NvencTune::Hq;
                enc.multipass = MultipassMode::QuarterRes;
                enc.ten_bit = false;
                enc.spatial_aq = true;
                enc.rc_lookahead = 0;
                enc.amf_quality = AmfQuality::Balanced;
                enc.cpu_preset = CpuPreset::Veryfast;
                enc.audio_bitrate_kbps = 192;
            }
            Self::Optimized => {
                enc.nvenc_preset = NvencPreset::P4;
                enc.nvenc_tune = NvencTune::Hq;
                enc.multipass = MultipassMode::QuarterRes;
                enc.ten_bit = can_10bit;
                enc.spatial_aq = true;
                // Keep lookahead = 0 so Direct zero-copy WGC -> NVENC stays active with minimum VRAM!
                enc.rc_lookahead = 0;
                enc.amf_quality = AmfQuality::Balanced;
                enc.cpu_preset = CpuPreset::Faster;
                enc.audio_bitrate_kbps = 192;
            }
            Self::Quality => {
                enc.nvenc_preset = NvencPreset::P6;
                enc.nvenc_tune = NvencTune::Hq;
                enc.multipass = MultipassMode::FullRes;
                enc.ten_bit = can_10bit;
                enc.spatial_aq = true;
                enc.rc_lookahead = 8;
                enc.amf_quality = AmfQuality::Quality;
                enc.cpu_preset = CpuPreset::Medium;
                enc.audio_bitrate_kbps = 256;
            }
        }
    }

    /// Returns which prebuilt preset matches the active `AppConfig`, or `None` if customized.
    /// 100% zero-allocation stack comparison (safe to call every UI frame).
    pub fn detect_match(config: &AppConfig) -> Option<Self> {
        let cur = &config.encoder;
        if cur.rate_control != RateControlMode::VbrCq
            || cur.b_frames != 0
            || config.replay.gop_secs != 2
        {
            return None;
        }
        let kind = cur.encoder;
        let can_10bit = kind.supports_10bit();

        let matches_preset = |preset: Self,
                              abr: u32,
                              ten_bit: bool,
                              nv_p: NvencPreset,
                              nv_t: NvencTune,
                              mp: MultipassMode,
                              aq: bool,
                              la: u32,
                              amf_q: AmfQuality,
                              cpu_p: CpuPreset|
         -> bool {
            if cur.cq_level != preset.cq_for(kind) || cur.audio_bitrate_kbps != abr {
                return false;
            }
            if can_10bit && cur.ten_bit != ten_bit {
                return false;
            }
            if kind.is_nvenc() {
                cur.nvenc_preset == nv_p
                    && cur.nvenc_tune == nv_t
                    && cur.multipass == mp
                    && cur.spatial_aq == aq
                    && cur.rc_lookahead == la
            } else if kind.is_amf() {
                cur.amf_quality == amf_q
            } else {
                cur.cpu_preset == cpu_p
            }
        };

        if matches_preset(
            Self::Performance,
            160,
            false,
            NvencPreset::P2,
            NvencTune::Ll,
            MultipassMode::Disabled,
            false,
            0,
            AmfQuality::Speed,
            CpuPreset::Ultrafast,
        ) {
            Some(Self::Performance)
        } else if matches_preset(
            Self::Balanced,
            192,
            false,
            NvencPreset::P4,
            NvencTune::Hq,
            MultipassMode::QuarterRes,
            true,
            0,
            AmfQuality::Balanced,
            CpuPreset::Veryfast,
        ) {
            Some(Self::Balanced)
        } else if matches_preset(
            Self::Optimized,
            192,
            can_10bit,
            NvencPreset::P4,
            NvencTune::Hq,
            MultipassMode::QuarterRes,
            true,
            0,
            AmfQuality::Balanced,
            CpuPreset::Faster,
        ) {
            Some(Self::Optimized)
        } else if matches_preset(
            Self::Quality,
            256,
            can_10bit,
            NvencPreset::P6,
            NvencTune::Hq,
            MultipassMode::FullRes,
            true,
            8,
            AmfQuality::Quality,
            CpuPreset::Medium,
        ) {
            Some(Self::Quality)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Unknown,
}

impl GpuVendor {
    pub fn section_title(&self) -> &'static str {
        match self {
            Self::Nvidia => "NVIDIA Hardware Encoders (NVENC)",
            Self::Amd => "AMD Radeon Hardware Encoders (AMF)",
            Self::Intel => "Intel Hardware Encoders (QuickSync)",
            Self::Unknown => "Hardware Encoders",
        }
    }
}

/// Detected primary GPU vendor & hardware-compatible video encoders for this machine.
#[derive(Debug, Clone)]
pub struct GpuEncoderSupport {
    pub vendor: GpuVendor,
    pub gpu_name: String,
    pub hw_encoders: Vec<VideoEncoderKind>,
    pub cpu_encoders: Vec<VideoEncoderKind>,
    pub recommended: VideoEncoderKind,
}

impl GpuEncoderSupport {
    /// Detects the primary GPU vendor from PCI vendor ID (`0x10DE` NVIDIA, `0x1002` AMD, `0x8086` Intel)
    /// and adapter name, returning ONLY the hardware encoders compatible with that GPU + CPU fallbacks.
    pub fn detect(vendor_id: u32, gpu_name: &str) -> Self {
        let lower = gpu_name.to_lowercase();
        let vendor = match vendor_id {
            0x10DE => GpuVendor::Nvidia,
            0x1002 => GpuVendor::Amd,
            0x8086 => GpuVendor::Intel,
            _ => {
                if lower.contains("nvidia")
                    || lower.contains("geforce")
                    || lower.contains("quadro")
                    || lower.contains("rtx")
                    || lower.contains("gtx")
                {
                    GpuVendor::Nvidia
                } else if lower.contains("amd") || lower.contains("radeon") {
                    GpuVendor::Amd
                } else if lower.contains("intel")
                    || lower.contains("iris")
                    || lower.contains("uhd graphics")
                    || lower.contains("arc")
                {
                    GpuVendor::Intel
                } else {
                    GpuVendor::Unknown
                }
            }
        };

        let mut hw_encoders = Vec::with_capacity(3);
        match vendor {
            GpuVendor::Nvidia => {
                if nvidia_supports_av1(&lower) {
                    hw_encoders.push(VideoEncoderKind::NvencAv1);
                }
                if nvidia_supports_hevc(&lower) {
                    hw_encoders.push(VideoEncoderKind::NvencHevc);
                }
                hw_encoders.push(VideoEncoderKind::NvencH264);
            }
            GpuVendor::Amd => {
                if amd_supports_av1(&lower) {
                    hw_encoders.push(VideoEncoderKind::AmfAv1);
                }
                hw_encoders.push(VideoEncoderKind::AmfHevc);
                hw_encoders.push(VideoEncoderKind::AmfH264);
            }
            GpuVendor::Intel => {
                if intel_supports_av1(&lower) {
                    hw_encoders.push(VideoEncoderKind::QsvAv1);
                }
                hw_encoders.push(VideoEncoderKind::QsvHevc);
                hw_encoders.push(VideoEncoderKind::QsvH264);
            }
            GpuVendor::Unknown => {}
        }

        let cpu_encoders = vec![VideoEncoderKind::SvtAv1, VideoEncoderKind::X264];
        let recommended = hw_encoders
            .first()
            .copied()
            .unwrap_or(VideoEncoderKind::X264);

        Self {
            vendor,
            gpu_name: gpu_name.to_string(),
            hw_encoders,
            cpu_encoders,
            recommended,
        }
    }

    pub fn supports(&self, kind: VideoEncoderKind) -> bool {
        self.hw_encoders.contains(&kind) || self.cpu_encoders.contains(&kind)
    }
}

fn extract_first_model_number(s: &str, prefix: &str) -> Option<u32> {
    let idx = s.find(prefix)?;
    let rest = &s[idx + prefix.len()..];
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.len() >= 3 {
        digits.parse::<u32>().ok()
    } else {
        None
    }
}

fn nvidia_supports_av1(lower: &str) -> bool {
    if lower.contains("ada")
        || lower.contains("blackwell")
        || lower.contains(" l4 ")
        || lower.ends_with(" l4")
        || lower.contains("l40")
        || lower.contains("b100")
        || lower.contains("b200")
    {
        return true;
    }
    // Workstation RTX A-series (A4000/A5000/A6000) are Ampere (no hardware AV1 encode)
    if lower.contains("rtx a") {
        return false;
    }
    if let Some(num) = extract_first_model_number(lower, "rtx pro") {
        return num >= 2000;
    }
    if let Some(num) = extract_first_model_number(lower, "rtx") {
        return (4000..10000).contains(&num);
    }
    false
}

fn nvidia_supports_hevc(lower: &str) -> bool {
    if lower.contains("rtx") || lower.contains("ada") || lower.contains("blackwell") {
        return true;
    }
    if let Some(num) = extract_first_model_number(lower, "gtx") {
        return num >= 1000 || num == 950 || num == 960;
    }
    true
}

fn amd_supports_av1(lower: &str) -> bool {
    if lower.contains("rdna 3")
        || lower.contains("rdna 4")
        || lower.contains("780m")
        || lower.contains("760m")
        || lower.contains("740m")
        || lower.contains("880m")
        || lower.contains("890m")
        || lower.contains("8060s")
        || lower.contains("8050s")
        || lower.contains("pro w7")
        || lower.contains("pro w9")
    {
        return true;
    }
    if let Some(num) = extract_first_model_number(lower, "rx") {
        return num >= 7000;
    }
    false
}

fn intel_supports_av1(lower: &str) -> bool {
    lower.contains("arc")
        || lower.contains("battlemage")
        || lower.contains("alchemist")
        || lower.contains("140v")
        || lower.contains("130v")
        || lower.contains("140t")
}

#[cfg(test)]
mod gpu_encoder_detect_tests {
    use super::*;

    #[test]
    fn detects_nvidia_generations_and_hides_other_vendors() {
        let rtx5070 = GpuEncoderSupport::detect(0x10DE, "NVIDIA GeForce RTX 5070 (Dx12)");
        assert_eq!(rtx5070.vendor, GpuVendor::Nvidia);
        assert_eq!(rtx5070.recommended, VideoEncoderKind::NvencAv1);
        assert_eq!(
            rtx5070.hw_encoders,
            vec![
                VideoEncoderKind::NvencAv1,
                VideoEncoderKind::NvencHevc,
                VideoEncoderKind::NvencH264
            ]
        );
        assert!(!rtx5070.supports(VideoEncoderKind::AmfAv1));
        assert!(!rtx5070.supports(VideoEncoderKind::QsvAv1));

        let rtx3080 = GpuEncoderSupport::detect(0x10DE, "NVIDIA GeForce RTX 3080 (Dx12)");
        assert_eq!(rtx3080.recommended, VideoEncoderKind::NvencHevc);
        assert!(!rtx3080.supports(VideoEncoderKind::NvencAv1));
        assert!(rtx3080.supports(VideoEncoderKind::NvencHevc));
        assert!(rtx3080.supports(VideoEncoderKind::NvencH264));

        let gtx970 = GpuEncoderSupport::detect(0x10DE, "NVIDIA GeForce GTX 970 (Dx12)");
        assert_eq!(gtx970.recommended, VideoEncoderKind::NvencH264);
        assert_eq!(gtx970.hw_encoders, vec![VideoEncoderKind::NvencH264]);
    }

    #[test]
    fn detects_amd_generations_and_hides_other_vendors() {
        let rx7900 = GpuEncoderSupport::detect(0x1002, "AMD Radeon RX 7900 XTX (Dx12)");
        assert_eq!(rx7900.vendor, GpuVendor::Amd);
        assert_eq!(rx7900.recommended, VideoEncoderKind::AmfAv1);
        assert!(!rx7900.supports(VideoEncoderKind::NvencAv1));
        assert!(!rx7900.supports(VideoEncoderKind::QsvHevc));

        let rx9070 = GpuEncoderSupport::detect(0x1002, "AMD Radeon RX 9070 XT (Dx12)");
        assert_eq!(rx9070.recommended, VideoEncoderKind::AmfAv1);

        let rx6800 = GpuEncoderSupport::detect(0x1002, "AMD Radeon RX 6800 XT (Dx12)");
        assert_eq!(rx6800.recommended, VideoEncoderKind::AmfHevc);
        assert!(!rx6800.supports(VideoEncoderKind::AmfAv1));
        assert!(rx6800.supports(VideoEncoderKind::AmfHevc));
    }

    #[test]
    fn detects_intel_generations_and_hides_other_vendors() {
        let arc_b580 = GpuEncoderSupport::detect(0x8086, "Intel(R) Arc(TM) B580 Graphics (Dx12)");
        assert_eq!(arc_b580.vendor, GpuVendor::Intel);
        assert_eq!(arc_b580.recommended, VideoEncoderKind::QsvAv1);
        assert!(!arc_b580.supports(VideoEncoderKind::NvencH264));
        assert!(!arc_b580.supports(VideoEncoderKind::AmfH264));

        let uhd770 = GpuEncoderSupport::detect(0x8086, "Intel(R) UHD Graphics 770 (Dx12)");
        assert_eq!(uhd770.recommended, VideoEncoderKind::QsvHevc);
        assert!(!uhd770.supports(VideoEncoderKind::QsvAv1));
    }

    #[test]
    fn unknown_gpu_falls_back_to_cpu() {
        let basic = GpuEncoderSupport::detect(0x1414, "Microsoft Basic Render Driver");
        assert_eq!(basic.vendor, GpuVendor::Unknown);
        assert!(basic.hw_encoders.is_empty());
        assert_eq!(basic.recommended, VideoEncoderKind::X264);
        assert!(basic.supports(VideoEncoderKind::SvtAv1));
        assert!(basic.supports(VideoEncoderKind::X264));
    }

    #[test]
    fn encoder_profile_presets_roundtrip_all_vendors() {
        for kind in [
            VideoEncoderKind::NvencAv1,
            VideoEncoderKind::NvencH264,
            VideoEncoderKind::AmfAv1,
            VideoEncoderKind::QsvAv1,
            VideoEncoderKind::X264,
        ] {
            for preset in EncoderProfilePreset::ALL {
                let mut cfg = AppConfig::default();
                cfg.encoder.encoder = kind;
                preset.apply(&mut cfg);
                assert_eq!(EncoderProfilePreset::detect_match(&cfg), Some(preset));
                let (lo, hi) = kind.cq_range();
                assert!(cfg.encoder.cq_level >= lo && cfg.encoder.cq_level <= hi);
                // Tweaking CQ switches cleanly to Custom (None)
                cfg.encoder.cq_level += 1;
                assert_eq!(EncoderProfilePreset::detect_match(&cfg), None);
            }
        }
    }

    #[test]
    fn replay_budget_and_vbr_ceiling_fit_full_duration() {
        let mut cfg = AppConfig::default();
        cfg.replay.duration_secs = 115;
        cfg.replay.max_memory_mb = 700;
        cfg.encoder.audio_bitrate_kbps = 192;

        let cap_1080_replay = cfg.effective_vbr_max_bitrate_kbps(1920, 1080, 60, true);
        // 700 MiB * 8192 / 115s * 0.88 - audio ~= 43.3 Mbps, guaranteeing full 1:55 fits in 700 MB
        assert!(cap_1080_replay >= 40_000 && cap_1080_replay <= 45_000);

        let cap_tight = {
            cfg.replay.duration_secs = 300;
            cfg.replay.max_memory_mb = 512;
            cfg.effective_vbr_max_bitrate_kbps(1920, 1080, 60, true)
        };
        assert!(cap_tight >= 10_000 && cap_tight <= 13_000);

        // Recording-only (replay_active=false) uses smooth resolution ceiling (44-100 Mbps)
        let cap_4k_rec = cfg.effective_vbr_max_bitrate_kbps(3840, 2160, 60, false);
        assert_eq!(cap_4k_rec, 100_000);
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum AmfQuality {
    Speed,
    #[default]
    Balanced,
    Quality,
}

impl AmfQuality {
    pub const ALL: [Self; 3] = [Self::Speed, Self::Balanced, Self::Quality];

    pub fn ffmpeg_arg(&self) -> &'static str {
        match self {
            Self::Speed => "speed",
            Self::Balanced => "balanced",
            Self::Quality => "quality",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Speed => "Speed (Lowest Latency)",
            Self::Balanced => "Balanced (Recommended)",
            Self::Quality => "Quality (Best Visuals)",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum CpuPreset {
    Ultrafast,
    Superfast,
    #[default]
    Veryfast,
    Faster,
    Fast,
    Medium,
}

impl CpuPreset {
    pub const ALL: [Self; 6] = [
        Self::Ultrafast,
        Self::Superfast,
        Self::Veryfast,
        Self::Faster,
        Self::Fast,
        Self::Medium,
    ];

    pub fn x264_arg(&self) -> &'static str {
        match self {
            Self::Ultrafast => "ultrafast",
            Self::Superfast => "superfast",
            Self::Veryfast => "veryfast",
            Self::Faster => "faster",
            Self::Fast => "fast",
            Self::Medium => "medium",
        }
    }

    pub fn qsv_arg(&self) -> &'static str {
        match self {
            Self::Ultrafast | Self::Superfast | Self::Veryfast => "veryfast",
            Self::Faster => "faster",
            Self::Fast => "fast",
            Self::Medium => "medium",
        }
    }

    pub fn svt_arg(&self) -> &'static str {
        match self {
            Self::Ultrafast => "10",
            Self::Superfast => "9",
            Self::Veryfast => "8",
            Self::Faster => "7",
            Self::Fast => "6",
            Self::Medium => "5",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Ultrafast => "Ultrafast",
            Self::Superfast => "Superfast",
            Self::Veryfast => "Veryfast (Recommended)",
            Self::Faster => "Faster",
            Self::Fast => "Fast",
            Self::Medium => "Medium (Higher CPU)",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum NvencPreset {
    P1,
    P2,
    P3,
    P4,
    P5,
    P6,
    P7,
}

impl NvencPreset {
    pub const ALL: [Self; 7] = [
        Self::P1,
        Self::P2,
        Self::P3,
        Self::P4,
        Self::P5,
        Self::P6,
        Self::P7,
    ];

    pub fn ffmpeg_arg(&self) -> &'static str {
        match self {
            Self::P1 => "p1",
            Self::P2 => "p2",
            Self::P3 => "p3",
            Self::P4 => "p4",
            Self::P5 => "p5",
            Self::P6 => "p6",
            Self::P7 => "p7",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::P1 => "P1 — Fastest",
            Self::P2 => "P2 — Faster",
            Self::P3 => "P3 — Fast",
            Self::P4 => "P4 — Medium (Balanced)",
            Self::P5 => "P5 — Slow (Good Quality)",
            Self::P6 => "P6 — Slower (Better Quality)",
            Self::P7 => "P7 — Slowest (Best Quality)",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum NvencTune {
    Hq,
    Uhq,
    Ll,
    Ull,
}

impl NvencTune {
    pub const ALL: [Self; 4] = [Self::Hq, Self::Uhq, Self::Ll, Self::Ull];

    pub fn ffmpeg_arg(&self) -> &'static str {
        match self {
            Self::Hq => "hq",
            Self::Uhq => "uhq",
            Self::Ll => "ll",
            Self::Ull => "ull",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Hq => "High Quality (HQ)",
            Self::Uhq => "Ultra High Quality (UHQ)",
            Self::Ll => "Low Latency (LL)",
            Self::Ull => "Ultra Low Latency (ULL)",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RateControlMode {
    VbrCq,
    ConstQp,
    Cbr,
}

impl RateControlMode {
    pub const ALL: [Self; 3] = [Self::VbrCq, Self::ConstQp, Self::Cbr];

    pub fn label(&self) -> &'static str {
        match self {
            Self::VbrCq => "VBR + Constant Quality (CQ)",
            Self::ConstQp => "Constant QP (CQP)",
            Self::Cbr => "Constant Bitrate (CBR)",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum MultipassMode {
    Disabled,
    QuarterRes,
    FullRes,
}

impl MultipassMode {
    pub const ALL: [Self; 3] = [Self::Disabled, Self::QuarterRes, Self::FullRes];

    pub fn ffmpeg_arg(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::QuarterRes => "qres",
            Self::FullRes => "fullres",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Disabled => "Single Pass",
            Self::QuarterRes => "Two Pass (Quarter Res)",
            Self::FullRes => "Two Pass (Full Res)",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum AudioCodecKind {
    Aac,
    Opus,
}

impl AudioCodecKind {
    pub const ALL: [Self; 2] = [Self::Aac, Self::Opus];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Aac => "AAC (Universal Compatibility)",
            Self::Opus => "Opus (Best Quality/Size)",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ContainerFormat {
    Mkv,
    Mp4,
}

impl ContainerFormat {
    pub const ALL: [Self; 2] = [Self::Mkv, Self::Mp4];

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4 => "mp4",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Mp4 => "MP4 (.mp4) — Faststart Multi-Track (Recommended)",
            Self::Mkv => "Matroska (.mkv) — Multi-Track",
        }
    }
}

fn default_rescale_w() -> u32 {
    1920
}
fn default_rescale_h() -> u32 {
    1080
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncoderConfig {
    pub encoder: VideoEncoderKind,
    pub nvenc_preset: NvencPreset,
    pub nvenc_tune: NvencTune,
    pub rate_control: RateControlMode,
    /// Quality target for VBR-CQ / CQP (lower = higher quality, 18-28 typical)
    pub cq_level: u32,
    /// Target bitrate in kbps (used for CBR, or maxrate cap if > 0)
    pub bitrate_kbps: u32,
    /// 10-bit encoding where supported by encoder
    pub ten_bit: bool,
    pub multipass: MultipassMode,
    pub spatial_aq: bool,
    pub rc_lookahead: u32,
    #[serde(default)]
    pub b_frames: u32,
    #[serde(default)]
    pub amf_quality: AmfQuality,
    #[serde(default)]
    pub cpu_preset: CpuPreset,
    #[serde(default)]
    pub rescale_enabled: bool,
    #[serde(default = "default_rescale_w")]
    pub rescale_width: u32,
    #[serde(default = "default_rescale_h")]
    pub rescale_height: u32,
    #[serde(default)]
    pub custom_encoder_args: String,
    #[serde(default)]
    pub custom_muxer_args: String,
    pub audio_codec: AudioCodecKind,
    pub audio_bitrate_kbps: u32,
    pub container: ContainerFormat,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            encoder: VideoEncoderKind::NvencAv1,
            nvenc_preset: NvencPreset::P4,
            nvenc_tune: NvencTune::Hq,
            rate_control: RateControlMode::VbrCq,
            cq_level: 30,
            bitrate_kbps: 15000,
            ten_bit: true,
            multipass: MultipassMode::QuarterRes,
            spatial_aq: true,
            rc_lookahead: 0,
            b_frames: 0,
            amf_quality: AmfQuality::Balanced,
            cpu_preset: CpuPreset::Faster,
            rescale_enabled: false,
            rescale_width: 1920,
            rescale_height: 1080,
            custom_encoder_args: String::new(),
            custom_muxer_args: String::new(),
            audio_codec: AudioCodecKind::Aac,
            audio_bitrate_kbps: 192,
            container: ContainerFormat::Mp4,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayConfig {
    pub duration_secs: u32,
    pub max_memory_mb: u32,
    pub gop_secs: u32,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_true")]
    pub sound_cue_on_save: bool,
}

impl Default for ReplayConfig {
    fn default() -> Self {
        Self {
            duration_secs: 30,
            max_memory_mb: 512,
            gop_secs: 2,
            auto_start: false,
            sound_cue_on_save: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HotkeyBinding {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Windows Virtual Key code (e.g., 0x52 = 'R', 0x78 = F9)
    pub vk: u32,
    pub label: String,
}

impl HotkeyBinding {
    pub fn new(ctrl: bool, shift: bool, alt: bool, vk: u32, key_name: &str) -> Self {
        let mut parts = Vec::new();
        if ctrl {
            parts.push("Ctrl");
        }
        if shift {
            parts.push("Shift");
        }
        if alt {
            parts.push("Alt");
        }
        parts.push(key_name);
        Self {
            ctrl,
            shift,
            alt,
            vk,
            label: parts.join("+"),
        }
    }

    pub fn unbound() -> Self {
        Self {
            ctrl: false,
            shift: false,
            alt: false,
            vk: 0,
            label: "Not Bound".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HotkeysConfig {
    pub toggle_recording: HotkeyBinding,
    pub toggle_replay_buffer: HotkeyBinding,
    pub save_replay: HotkeyBinding,
    pub toggle_mic_mute: HotkeyBinding,
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            toggle_recording: HotkeyBinding::new(true, true, false, 0x52, "R"),
            toggle_replay_buffer: HotkeyBinding::new(true, true, false, 0x42, "B"),
            save_replay: HotkeyBinding::new(false, false, true, 0x34, "4"),
            toggle_mic_mute: HotkeyBinding::new(true, true, false, 0x4D, "M"),
        }
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        let scene_id = Uuid::new_v4().to_string();
        let default_display = SourceConfig {
            id: Uuid::new_v4().to_string(),
            name: "Primary Display".to_string(),
            visible: true,
            locked: false,
            kind: SourceKind::Display {
                device_name: r"\\.\DISPLAY1".to_string(),
                friendly_name: "Primary Monitor".to_string(),
                capture_cursor: true,
            },
            transform: SourceTransform::full_canvas(1920, 1080),
            filters: SourceFilters::default(),
        };

        let main_scene = Scene {
            id: scene_id.clone(),
            name: "Main Scene".to_string(),
            sources: vec![default_display],
        };

        let gaming_scene = Scene {
            id: Uuid::new_v4().to_string(),
            name: "Gameplay + Sharpen".to_string(),
            sources: vec![SourceConfig {
                id: Uuid::new_v4().to_string(),
                name: "Primary Display".to_string(),
                visible: true,
                locked: false,
                kind: SourceKind::Display {
                    device_name: r"\\.\DISPLAY1".to_string(),
                    friendly_name: "Primary Monitor".to_string(),
                    capture_cursor: true,
                },
                transform: SourceTransform::full_canvas(1920, 1080),
                filters: SourceFilters::new_source_default(),
            }],
        };

        let desktop_audio = AudioSourceConfig {
            id: GLOBAL_DESKTOP_1_ID.to_string(),
            name: "Desktop Audio".to_string(),
            kind: AudioSourceKind::DesktopLoopback {
                device_id: None,
                device_name: "Default".to_string(),
            },
            volume_db: 0.0,
            muted: false,
            noise_gate_enabled: false,
            noise_gate_threshold_db: -45.0,
            tracks: [true, true, false, false],
        };

        let mic_audio = AudioSourceConfig {
            id: GLOBAL_MIC_1_ID.to_string(),
            name: "Mic/Auxiliary Audio".to_string(),
            kind: AudioSourceKind::Microphone {
                device_id: None,
                device_name: "Default".to_string(),
            },
            volume_db: 0.0,
            muted: false,
            noise_gate_enabled: false,
            noise_gate_threshold_db: -45.0,
            tracks: [true, false, true, false],
        };

        let output_dir = dirs::video_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("StudioLite")
            .to_string_lossy()
            .to_string();

        Self {
            scenes: vec![main_scene, gaming_scene],
            active_scene_id: scene_id,
            audio_sources: vec![desktop_audio, mic_audio],
            audio_track_names: [
                "Track 1 (Mix)".to_string(),
                "Track 2 (Desktop)".to_string(),
                "Track 3 (Mic)".to_string(),
                "Track 4 (App)".to_string(),
            ],
            video: VideoConfig::default(),
            encoder: EncoderConfig::default(),
            replay: ReplayConfig::default(),
            hotkeys: HotkeysConfig::default(),
            output_dir,
            theme: ThemeKind::default(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("StudioLite")
            .join("config.json")
    }

    fn legacy_config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("KestrelRec")
            .join("config.json")
    }

    pub fn load() -> Self {
        let primary = Self::config_path();
        let legacy = Self::legacy_config_path();
        for path in [&primary, &legacy] {
            if let Ok(data) = std::fs::read_to_string(path) {
                if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&data) {
                    if !cfg.scenes.is_empty() {
                        cfg.migrate_global_audio_slots();
                        return cfg;
                    }
                }
            }
        }
        Self::default()
    }

    /// Promotes legacy UUID desktop/mic sources from earlier config.json files into
    /// canonical OBS-style Global Audio Device slot IDs without losing volume/mute/tracks.
    fn migrate_global_audio_slots(&mut self) {
        let has_global_desktop = self
            .audio_sources
            .iter()
            .any(|s| s.id == GLOBAL_DESKTOP_1_ID || s.id == GLOBAL_DESKTOP_2_ID);
        if !has_global_desktop {
            let mut slot = 0usize;
            for src in &mut self.audio_sources {
                if matches!(src.kind, AudioSourceKind::DesktopLoopback { .. }) {
                    if slot == 0 {
                        src.id = GLOBAL_DESKTOP_1_ID.to_string();
                        slot += 1;
                    } else if slot == 1 {
                        src.id = GLOBAL_DESKTOP_2_ID.to_string();
                        slot += 1;
                    } else {
                        break;
                    }
                }
            }
        }

        let has_global_mic = self.audio_sources.iter().any(|s| {
            matches!(
                s.id.as_str(),
                GLOBAL_MIC_1_ID | GLOBAL_MIC_2_ID | GLOBAL_MIC_3_ID | GLOBAL_MIC_4_ID
            )
        });
        if !has_global_mic {
            let mic_ids = [
                GLOBAL_MIC_1_ID,
                GLOBAL_MIC_2_ID,
                GLOBAL_MIC_3_ID,
                GLOBAL_MIC_4_ID,
            ];
            let mut slot = 0usize;
            for src in &mut self.audio_sources {
                if matches!(src.kind, AudioSourceKind::Microphone { .. }) && slot < mic_ids.len() {
                    src.id = mic_ids[slot].to_string();
                    slot += 1;
                }
            }
        }
    }

    pub fn get_global_audio_device(&self, slot_id: &str) -> GlobalDeviceSelection {
        let Some(src) = self.audio_sources.iter().find(|s| s.id == slot_id) else {
            return GlobalDeviceSelection::Disabled;
        };
        match &src.kind {
            AudioSourceKind::DesktopLoopback {
                device_id: Some(id),
                device_name,
            }
            | AudioSourceKind::Microphone {
                device_id: Some(id),
                device_name,
            } => GlobalDeviceSelection::Device {
                id: id.clone(),
                name: device_name.clone(),
            },
            AudioSourceKind::DesktopLoopback {
                device_id: None, ..
            }
            | AudioSourceKind::Microphone {
                device_id: None, ..
            } => GlobalDeviceSelection::Default,
            AudioSourceKind::ProcessLoopback { .. } => GlobalDeviceSelection::Disabled,
        }
    }

    pub fn set_global_audio_device(&mut self, slot: &GlobalAudioSlot, sel: GlobalDeviceSelection) {
        match sel {
            GlobalDeviceSelection::Disabled => {
                self.audio_sources.retain(|s| s.id != slot.id);
            }
            GlobalDeviceSelection::Default | GlobalDeviceSelection::Device { .. } => {
                let (device_id, device_name) = match sel {
                    GlobalDeviceSelection::Default => (None, "Default".to_string()),
                    GlobalDeviceSelection::Device { id, name } => (Some(id), name),
                    GlobalDeviceSelection::Disabled => unreachable!(),
                };
                let new_kind = if slot.is_render {
                    AudioSourceKind::DesktopLoopback {
                        device_id,
                        device_name,
                    }
                } else {
                    AudioSourceKind::Microphone {
                        device_id,
                        device_name,
                    }
                };

                if let Some(existing) = self.audio_sources.iter_mut().find(|s| s.id == slot.id) {
                    existing.kind = new_kind;
                } else {
                    // Insert in canonical OBS Global Audio Devices slot order before custom sources
                    let target_rank = GLOBAL_AUDIO_SLOTS
                        .iter()
                        .position(|s| s.id == slot.id)
                        .unwrap_or(GLOBAL_AUDIO_SLOTS.len());
                    let insert_pos = self
                        .audio_sources
                        .iter()
                        .position(|s| {
                            let rank = GLOBAL_AUDIO_SLOTS
                                .iter()
                                .position(|g| g.id == s.id)
                                .unwrap_or(GLOBAL_AUDIO_SLOTS.len());
                            rank > target_rank
                        })
                        .unwrap_or(self.audio_sources.len());

                    self.audio_sources.insert(
                        insert_pos,
                        AudioSourceConfig {
                            id: slot.id.to_string(),
                            name: slot.label.to_string(),
                            kind: new_kind,
                            volume_db: 0.0,
                            muted: false,
                            noise_gate_enabled: false,
                            noise_gate_threshold_db: -45.0,
                            tracks: slot.default_tracks,
                        },
                    );
                }
            }
        }
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            // Skip redundant SSD write if config.json on disk is already byte-identical!
            if let Ok(existing) = std::fs::read_to_string(&path) {
                if existing == json {
                    return;
                }
            }
            let tmp_path = path.with_extension("json.tmp");
            if std::fs::write(&tmp_path, &json).is_ok() {
                if std::fs::rename(&tmp_path, &path).is_err() {
                    let _ = std::fs::write(&path, &json);
                    let _ = std::fs::remove_file(&tmp_path);
                }
            } else {
                let _ = std::fs::write(&path, &json);
            }
        }
    }

    pub fn active_scene(&self) -> Option<&Scene> {
        self.scenes
            .iter()
            .find(|s| s.id == self.active_scene_id)
            .or_else(|| self.scenes.first())
    }

    pub fn active_scene_mut(&mut self) -> Option<&mut Scene> {
        let id = self.active_scene_id.clone();
        if let Some(idx) = self.scenes.iter().position(|s| s.id == id) {
            Some(&mut self.scenes[idx])
        } else {
            self.scenes.first_mut()
        }
    }

    /// Automatically rescales and fits every source across all scenes when the recording/canvas
    /// resolution changes (`(old_w, old_h)` -> `(self.video.canvas_width, self.video.canvas_height)`).
    /// Full-canvas sources snap cleanly with zero rounding drift; overlays/PiPs scale proportionally
    /// without aspect distortion.
    pub fn rescale_sources_for_canvas(
        &mut self,
        old_w: u32,
        old_h: u32,
        native_sizes: &std::collections::HashMap<String, (u32, u32)>,
    ) {
        let new_w = self.video.canvas_width;
        let new_h = self.video.canvas_height;
        if old_w < 64 || old_h < 64 || new_w < 64 || new_h < 64 || (old_w == new_w && old_h == new_h)
        {
            return;
        }

        let old_wf = old_w as f32;
        let old_hf = old_h as f32;
        let new_wf = new_w as f32;
        let new_hf = new_h as f32;
        let sx = new_wf / old_wf;
        let sy = new_hf / old_hf;
        let same_aspect = ((sx - sy).abs() / sx.max(sy)) < 0.01;

        for scene in &mut self.scenes {
            for src in &mut scene.sources {
                let t = &mut src.transform;
                let was_full = t.x.abs() <= 2.0
                    && t.y.abs() <= 2.0
                    && (t.width - old_wf).abs() <= 2.0
                    && (t.height - old_hf).abs() <= 2.0;

                if was_full {
                    if same_aspect {
                        t.x = 0.0;
                        t.y = 0.0;
                        t.width = new_wf;
                        t.height = new_hf;
                    } else if let Some(&(nw, nh)) = native_sizes.get(&src.id) {
                        if nw > 0 && nh > 0 {
                            let crop_w = (1.0 - t.crop_left - t.crop_right).max(0.05);
                            let crop_h = (1.0 - t.crop_top - t.crop_bottom).max(0.05);
                            let eff_w = (nw as f32) * crop_w;
                            let eff_h = (nh as f32) * crop_h;
                            let scale = (new_wf / eff_w).min(new_hf / eff_h);
                            t.width = eff_w * scale;
                            t.height = eff_h * scale;
                            t.x = (new_wf - t.width) * 0.5;
                            t.y = (new_hf - t.height) * 0.5;
                        } else {
                            t.x = 0.0;
                            t.y = 0.0;
                            t.width = new_wf;
                            t.height = new_hf;
                        }
                    } else {
                        t.x = 0.0;
                        t.y = 0.0;
                        t.width = new_wf;
                        t.height = new_hf;
                    }
                } else if same_aspect {
                    t.x *= sx;
                    t.y *= sy;
                    t.width = (t.width * sx).max(32.0);
                    t.height = (t.height * sy).max(32.0);
                } else {
                    // Preserve overlay/PiP aspect ratio while keeping relative screen anchor
                    let cx = t.x + t.width * 0.5;
                    let cy = t.y + t.height * 0.5;
                    let uni = sx.min(sy);
                    t.width = (t.width * uni).max(32.0);
                    t.height = (t.height * uni).max(32.0);
                    t.x = cx * sx - t.width * 0.5;
                    t.y = cy * sy - t.height * 0.5;
                }
            }
        }
    }

    /// Returns which audio track indices (0..4) have at least one audio source routed to them.
    pub fn active_audio_tracks(&self) -> Vec<usize> {
        let mut tracks = Vec::new();
        for t in 0..NUM_AUDIO_TRACKS {
            if self.audio_sources.iter().any(|s| s.tracks[t]) {
                tracks.push(t);
            }
        }
        if tracks.is_empty() {
            tracks.push(0);
        }
        tracks
    }

    /// Sustainable video bitrate (kbps) that guarantees the full `replay.duration_secs` fits inside
    /// `replay.max_memory_mb` (leaving 12% margin for fMP4 muxing overhead, keyframe variance & audio).
    pub fn replay_video_budget_kbps(&self) -> u32 {
        let tracks = self.active_audio_tracks().len().max(1) as u64;
        let audio_kbps = tracks.saturating_mul(self.encoder.audio_bitrate_kbps as u64);
        let total_kbps = (self.replay.max_memory_mb as u64).saturating_mul(8_192)
            / (self.replay.duration_secs.max(5) as u64);
        let usable = (total_kbps * 88 / 100).saturating_sub(audio_kbps);
        usable.clamp(3_000, 100_000) as u32
    }

    /// Smooth VBR `maxBitRate` ceiling (kbps) for `VbrCq` mode.
    /// Eliminates NVIDIA NVENC AV1's broken `maxBitRate=0` level cliff (`CQ<=22` unconstrained 90+ Mbps
    /// runaway vs `CQ>=23` Level 4.1 20 Mbps clamp) AND keeps Replay Buffer spikes strictly within RAM budget.
    pub fn effective_vbr_max_bitrate_kbps(
        &self,
        width: u32,
        height: u32,
        fps: u32,
        replay_active: bool,
    ) -> u32 {
        let pps = (width as u64)
            .saturating_mul(height as u64)
            .saturating_mul(fps.max(1) as u64);
        // 1080p60 -> ~44.4 Mbps, 1440p60 -> ~79 Mbps, 4K60 -> 100 Mbps
        let res_cap_kbps = (pps / 2_800).clamp(25_000, 100_000) as u32;
        if replay_active {
            res_cap_kbps.min(self.replay_video_budget_kbps())
        } else {
            res_cap_kbps
        }
    }
}
