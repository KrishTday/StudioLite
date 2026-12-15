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
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            canvas_width: 1920,
            canvas_height: 1080,
            fps: 60,
            preview_enabled: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum VideoEncoderKind {
    NvencAv1,
    SvtAv1,
}

impl VideoEncoderKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::NvencAv1 => "NVIDIA NVENC AV1 (RTX 40/50)",
            Self::SvtAv1 => "SVT-AV1 (CPU Fallback)",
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncoderConfig {
    pub encoder: VideoEncoderKind,
    pub nvenc_preset: NvencPreset,
    pub nvenc_tune: NvencTune,
    pub rate_control: RateControlMode,
    /// Quality target for VBR-CQ / CQP (lower = higher quality, 18-28 typical for AV1)
    pub cq_level: u32,
    /// Target bitrate in kbps (used for CBR, or maxrate cap if > 0)
    pub bitrate_kbps: u32,
    /// RTX 50 / 40 10-bit AV1 encoding (-highbitdepth true)
    pub ten_bit: bool,
    pub multipass: MultipassMode,
    pub spatial_aq: bool,
    pub rc_lookahead: u32,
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
            cq_level: 22,
            bitrate_kbps: 15000,
            ten_bit: false,
            multipass: MultipassMode::Disabled,
            spatial_aq: true,
            rc_lookahead: 0,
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
            .join("Kestrel")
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
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("KestrelRec")
            .join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(data) = std::fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&data) {
                if !cfg.scenes.is_empty() {
                    cfg.migrate_global_audio_slots();
                    return cfg;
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
            let _ = std::fs::write(path, json);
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
}
