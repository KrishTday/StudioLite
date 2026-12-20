pub mod dcomp_presenter;
pub mod filters_modal;
pub mod panels;
pub mod preview;
pub mod settings_modal;
pub mod theme;
pub mod window_host;

use crate::audio::AudioMixerEngine;
use crate::capture::enumerate::{enumerate_monitors, MonitorInfo};
use crate::compositor::{EngineThread, SharedGpuContext};
use crate::config::{AppConfig, GpuEncoderSupport, SourceTransform, ThemeKind};
use crate::encoder::EncoderController;
use crate::hotkeys::GlobalHotkeyThread;
use crate::state::SharedRuntime;
use egui::{Color32, RichText};
use panels::{ControlsAction, PanelDialogs};
use parking_lot::RwLock;
use preview::PreviewState;
use settings_modal::{SettingsModalState, SettingsTab};
use std::sync::Arc;
use std::time::{Duration, Instant};
use window_host::{AuxWindowKind, HostNotifier, ProjectorTarget};

/// Lightweight Win32 process CPU % sampler (1 Hz cadence, matches OBS Studio & Task Manager).
struct ProcessCpuSampler {
    last_wall: Instant,
    last_cpu_100ns: u64,
    num_cpus: f64,
    cached_pct: f32,
}

impl ProcessCpuSampler {
    fn new() -> Self {
        let num_cpus = std::thread::available_parallelism()
            .map(|n| n.get() as f64)
            .unwrap_or(1.0);
        Self {
            last_wall: Instant::now(),
            last_cpu_100ns: Self::read_cpu_100ns(),
            num_cpus,
            cached_pct: 0.0,
        }
    }

    fn read_cpu_100ns() -> u64 {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let mut create = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut create,
                &mut exit,
                &mut kernel,
                &mut user,
            )
            .is_ok()
        };
        if !ok {
            return 0;
        }
        let k = ((kernel.dwHighDateTime as u64) << 32) | (kernel.dwLowDateTime as u64);
        let u = ((user.dwHighDateTime as u64) << 32) | (user.dwLowDateTime as u64);
        k.saturating_add(u)
    }

    fn sample_pct(&mut self) -> f32 {
        let now = Instant::now();
        let dt = now.duration_since(self.last_wall).as_secs_f64();
        if dt >= 1.0 {
            let cur = Self::read_cpu_100ns();
            let d_cpu_secs = (cur.saturating_sub(self.last_cpu_100ns) as f64) * 1e-7;
            self.cached_pct = ((d_cpu_secs / (dt * self.num_cpus)) * 100.0).clamp(0.0, 100.0) as f32;
            self.last_cpu_100ns = cur;
            self.last_wall = now;
        }
        self.cached_pct
    }
}

pub struct KestrelApp {
    config: Arc<RwLock<AppConfig>>,
    runtime: Arc<SharedRuntime>,
    audio: Arc<AudioMixerEngine>,
    encoder: Arc<EncoderController>,
    engine_thread: EngineThread,
    hotkey_thread: GlobalHotkeyThread,
    notifier: HostNotifier,

    preview_state: PreviewState,
    dialogs: PanelDialogs,
    selected_source_id: Option<String>,
    filter_window_source_id: Option<String>,
    cached_gpu_name: String,
    gpu_support: GpuEncoderSupport,
    cached_menu_monitors: Vec<MonitorInfo>,
    cached_fps_key: (u32, u32),
    cached_fps_label: String,
    cpu_sampler: ProcessCpuSampler,
    cached_cpu_key: u32,
    cached_cpu_label: String,
    cached_rec_time_key: u64,
    cached_rec_time_label: String,
    cached_top_rec_label: String,
    cached_enc_stat_key: (u32, u64),
    cached_enc_stat_label: String,
    cached_replay_key: (u32, u32),
    cached_replay_label: String,
    config_save_due: Option<Instant>,
}

impl KestrelApp {
    pub fn new(
        egui_ctx: &egui::Context,
        shared_gpu: SharedGpuContext,
        notifier: HostNotifier,
    ) -> Self {
        let mut initial_cfg = AppConfig::load();
        theme::apply_studio_theme(egui_ctx, initial_cfg.theme);
        // Disable software edge feathering to cut egui CPU tessellation work nearly in half
        egui_ctx.tessellation_options_mut(|o| {
            o.feathering = false;
        });

        // Auto-detect primary GPU vendor & hardware-compatible encoders, and automatically switch
        // away from any incompatible encoder (e.g. first launch on AMD/Intel or older NVIDIA GPU).
        let gpu_support =
            GpuEncoderSupport::detect(shared_gpu.adapter_vendor, &shared_gpu.adapter_name);
        if !gpu_support.supports(initial_cfg.encoder.encoder) {
            log::info!(
                "Auto-switching incompatible encoder {:?} -> {:?} for detected GPU '{}'",
                initial_cfg.encoder.encoder,
                gpu_support.recommended,
                gpu_support.gpu_name
            );
            initial_cfg.encoder.encoder = gpu_support.recommended;
            initial_cfg.save();
        }

        let auto_start_replay = initial_cfg.replay.auto_start;
        let initial_sel = initial_cfg
            .active_scene()
            .and_then(|s| s.sources.first())
            .map(|s| s.id.clone());

        let config = Arc::new(RwLock::new(initial_cfg));
        let runtime = SharedRuntime::new();

        let ui_wake_notifier = notifier.clone();
        runtime.set_ui_wakeup(move || ui_wake_notifier.notify_ui_dirty());

        let preview_wake_notifier = notifier.clone();
        let preview_wakeup: Arc<dyn Fn() + Send + Sync> =
            Arc::new(move || preview_wake_notifier.notify_preview());

        let audio = AudioMixerEngine::new(config.clone(), runtime.clone());
        let encoder = EncoderController::new(config.clone(), runtime.clone());
        let initial_gpu_name = shared_gpu.adapter_name.clone();
        let engine_thread = EngineThread::spawn(
            config.clone(),
            runtime.clone(),
            audio.clone(),
            encoder.clone(),
            Some(shared_gpu),
            Some(preview_wakeup),
        );
        let hotkey_thread =
            GlobalHotkeyThread::spawn(config.clone(), runtime.clone(), encoder.clone());

        if auto_start_replay {
            if let Err(e) = encoder.start_replay_buffer() {
                log::warn!("Auto-start Replay Buffer failed: {e:#}");
                runtime.set_status(format!("Auto-start Replay Buffer failed: {e}"), true);
            }
        }

        Self {
            config,
            runtime,
            audio,
            encoder,
            engine_thread,
            hotkey_thread,
            notifier,
            preview_state: PreviewState::default(),
            dialogs: PanelDialogs::default(),
            selected_source_id: initial_sel,
            filter_window_source_id: None,
            cached_gpu_name: initial_gpu_name,
            gpu_support,
            cached_menu_monitors: Vec::new(),
            cached_fps_key: (u32::MAX, u32::MAX),
            cached_fps_label: String::new(),
            cpu_sampler: ProcessCpuSampler::new(),
            cached_cpu_key: u32::MAX,
            cached_cpu_label: String::new(),
            cached_rec_time_key: u64::MAX,
            cached_rec_time_label: String::new(),
            cached_top_rec_label: String::new(),
            cached_enc_stat_key: (u32::MAX, u64::MAX),
            cached_enc_stat_label: String::new(),
            cached_replay_key: (u32::MAX, u32::MAX),
            cached_replay_label: String::new(),
            config_save_due: None,
        }
    }

    pub fn runtime(&self) -> &Arc<SharedRuntime> {
        &self.runtime
    }

    pub fn is_encoder_active(&self) -> bool {
        self.encoder.is_active()
    }

    pub fn target_fps(&self) -> u32 {
        self.config.read().video.fps.clamp(15, 240)
    }
}

impl Drop for KestrelApp {
    fn drop(&mut self) {
        self.config.read().save();
        self.runtime.request_shutdown();
        self.hotkey_thread.join();
        self.engine_thread.join();
        self.audio.stop_all();
    }
}

impl KestrelApp {
    pub fn update(&mut self, ctx: &egui::Context) {
        let stats = self.runtime.stats.read().snapshot();
        let mut config_dirty = false;

        // Refresh GPU adapter name only if not yet resolved (zero per-frame heap alloc!)
        if self.cached_gpu_name.is_empty() || self.cached_gpu_name.starts_with("Initializing") {
            let rt = self.runtime.stats.read();
            if !rt.gpu_adapter_name.is_empty() && !rt.gpu_adapter_name.starts_with("Initializing") {
                self.cached_gpu_name = rt.gpu_adapter_name.clone();
            }
        }

        // Clean OBS-style top menu bar (File | Edit | View | Theme | Help)
        egui::TopBottomPanel::top("studiolite-menu-bar")
            .exact_height(26.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_panel())
                    .stroke(egui::Stroke::new(1.0_f32, theme::border_subtle()))
                    .inner_margin(egui::Margin::symmetric(8, 2)),
            )
            .show(ctx, |ui| {
                egui::menu::bar(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    ui.menu_button("File", |ui| {
                        ui.set_min_width(185.0);
                        if ui.button("Show Recordings").clicked() {
                            let dir = self.config.read().output_dir.clone();
                            let _ = std::fs::create_dir_all(&dir);
                            let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
                            ui.close_menu();
                        }
                        if ui.button("Settings...").clicked() {
                            self.notifier.open_settings(None);
                            ui.close_menu();
                        }
                        if ui.button("Show Config Folder").clicked() {
                            if let Some(parent) = AppConfig::config_path().parent() {
                                let _ = std::fs::create_dir_all(parent);
                                let _ = std::process::Command::new("explorer.exe")
                                    .arg(parent)
                                    .spawn();
                            }
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui.button("Exit").clicked() {
                            ui.close_menu();
                            self.notifier.request_exit();
                        }
                    });

                    ui.menu_button("Edit", |ui| {
                        ui.set_min_width(195.0);
                        let sel_id = self.selected_source_id.clone();
                        let has_sel = sel_id.is_some();

                        if ui
                            .add_enabled(has_sel, egui::Button::new("Source Properties..."))
                            .clicked()
                        {
                            if let Some(ref id) = sel_id {
                                let src_opt = self
                                    .config
                                    .read()
                                    .active_scene()
                                    .and_then(|s| s.sources.iter().find(|x| &x.id == id))
                                    .cloned();
                                if let Some(src) = src_opt {
                                    self.dialogs.open_edit_source(&src);
                                }
                            }
                            ui.close_menu();
                        }

                        if ui
                            .add_enabled(has_sel, egui::Button::new("Source Filters..."))
                            .clicked()
                        {
                            if let Some(id) = sel_id.clone() {
                                self.filter_window_source_id = Some(id);
                                self.notifier.open_aux_window(AuxWindowKind::Filters);
                            }
                            ui.close_menu();
                        }

                        ui.separator();

                        ui.add_enabled_ui(has_sel, |ui| {
                            ui.menu_button("Transform", |ui| {
                                ui.set_min_width(170.0);
                                if ui.button("Fit to Screen (Ctrl+F)").clicked() {
                                    if let Some(ref id) = sel_id {
                                        let native = self
                                            .runtime
                                            .source_native_sizes
                                            .read()
                                            .get(id)
                                            .copied();
                                        let mut cfg = self.config.write();
                                        let cw = cfg.video.canvas_width.max(1) as f32;
                                        let ch = cfg.video.canvas_height.max(1) as f32;
                                        if let Some(scene) = cfg.active_scene_mut() {
                                            if let Some(src) =
                                                scene.sources.iter_mut().find(|s| &s.id == id)
                                            {
                                                preview::fit_source_to_screen(src, cw, ch, native);
                                                config_dirty = true;
                                            }
                                        }
                                    }
                                    ui.close_menu();
                                }
                                if ui.button("Center to Screen").clicked() {
                                    if let Some(ref id) = sel_id {
                                        let mut cfg = self.config.write();
                                        let cw = cfg.video.canvas_width.max(1) as f32;
                                        let ch = cfg.video.canvas_height.max(1) as f32;
                                        if let Some(scene) = cfg.active_scene_mut() {
                                            if let Some(src) =
                                                scene.sources.iter_mut().find(|s| &s.id == id)
                                            {
                                                src.transform.x = (cw - src.transform.width) * 0.5;
                                                src.transform.y = (ch - src.transform.height) * 0.5;
                                                config_dirty = true;
                                            }
                                        }
                                    }
                                    ui.close_menu();
                                }
                                if ui.button("Reset Transform").clicked() {
                                    if let Some(ref id) = sel_id {
                                        let mut cfg = self.config.write();
                                        let cw = cfg.video.canvas_width;
                                        let ch = cfg.video.canvas_height;
                                        if let Some(scene) = cfg.active_scene_mut() {
                                            if let Some(src) =
                                                scene.sources.iter_mut().find(|s| &s.id == id)
                                            {
                                                src.transform =
                                                    SourceTransform::full_canvas(cw, ch);
                                                config_dirty = true;
                                            }
                                        }
                                    }
                                    ui.close_menu();
                                }
                            });
                        });
                    });

                    let view_resp = ui.menu_button("View", |ui| {
                        ui.set_min_width(210.0);
                        let mut preview_on = self.config.read().video.preview_enabled;
                        if ui.checkbox(&mut preview_on, "Enable Preview").changed() {
                            self.config.write().video.preview_enabled = preview_on;
                            config_dirty = true;
                            ui.close_menu();
                        }
                        let mut overlays_on = self.config.read().video.preview_overlays;
                        if ui
                            .checkbox(&mut overlays_on, "Show Preview Overlays")
                            .changed()
                        {
                            self.config.write().video.preview_overlays = overlays_on;
                            config_dirty = true;
                            ui.close_menu();
                        }

                        ui.separator();

                        ui.menu_button("Preview Projector", |ui| {
                            ui.set_min_width(220.0);
                            for m in &self.cached_menu_monitors {
                                let lbl = format!(
                                    "{}: {}x{} @ {},{}",
                                    m.friendly_name, m.width, m.height, m.x, m.y
                                );
                                if ui.button(lbl).clicked() {
                                    self.notifier.open_projector(ProjectorTarget::Monitor {
                                        name: m.friendly_name.clone(),
                                        x: m.x,
                                        y: m.y,
                                        width: m.width,
                                        height: m.height,
                                    });
                                    ui.close_menu();
                                }
                            }
                            if !self.cached_menu_monitors.is_empty() {
                                ui.separator();
                            }
                            if ui.button("Windowed Projector").clicked() {
                                self.notifier.open_projector(ProjectorTarget::Windowed);
                                ui.close_menu();
                            }
                        });

                        if ui.button("Save Preview Screenshot").clicked() {
                            let dir = self.config.read().output_dir.clone();
                            self.runtime.request_screenshot(dir);
                            ui.close_menu();
                        }
                    });
                    if view_resp.response.clicked() {
                        self.cached_menu_monitors = enumerate_monitors();
                    }

                    ui.menu_button("Theme", |ui| {
                        ui.set_min_width(182.0);
                        let cur_theme = theme::current_theme();
                        for kind in ThemeKind::ALL {
                            let pal = theme::ThemePalette::for_kind(kind);
                            let is_cur = cur_theme == kind;
                            let row_w = ui.available_width().max(166.0);
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(row_w, 24.0),
                                egui::Sense::click(),
                            );
                            if is_cur {
                                ui.painter().rect_filled(
                                    rect,
                                    egui::CornerRadius::same(4),
                                    theme::selection_bg(),
                                );
                            } else if resp.hovered() {
                                ui.painter().rect_filled(
                                    rect,
                                    egui::CornerRadius::same(4),
                                    theme::palette().bg_hover,
                                );
                            }
                            let dot_center = egui::pos2(rect.left() + 12.0, rect.center().y);
                            ui.painter().circle_filled(dot_center, 4.5, pal.accent);
                            if is_cur {
                                ui.painter().circle_stroke(
                                    dot_center,
                                    4.5,
                                    egui::Stroke::new(1.0_f32, Color32::WHITE),
                                );
                            }
                            let text_col = if is_cur {
                                Color32::WHITE
                            } else {
                                theme::text_primary()
                            };
                            ui.painter().text(
                                egui::pos2(rect.left() + 24.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                kind.label(),
                                egui::FontId::proportional(12.5),
                                text_col,
                            );
                            if resp.hovered() {
                                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                if !is_cur {
                                    self.config.write().theme = kind;
                                    theme::apply_studio_theme(ctx, kind);
                                    config_dirty = true;
                                }
                                ui.close_menu();
                            }
                        }
                    });

                    ui.menu_button("Help", |ui| {
                        ui.set_min_width(165.0);
                        if ui.button("About StudioLite").clicked() {
                            self.notifier.open_aux_window(AuxWindowKind::About);
                            ui.close_menu();
                        }
                    });

                    // Subtle live-only status indicator on far right (completely clean when idle)
                    if stats.is_recording || stats.is_replay_running {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if stats.is_recording {
                                let secs = stats
                                    .recording_started_at
                                    .map(|t| t.elapsed().as_secs())
                                    .unwrap_or(0);
                                if self.cached_rec_time_key != secs {
                                    let h = secs / 3600;
                                    let m = (secs % 3600) / 60;
                                    let s = secs % 60;
                                    self.cached_rec_time_label = format!("{:02}:{:02}:{:02}", h, m, s);
                                    self.cached_top_rec_label = format!("REC  {:02}:{:02}", secs / 60, s);
                                    self.cached_rec_time_key = secs;
                                }
                                ui.label(
                                    RichText::new(&self.cached_top_rec_label)
                                        .monospace()
                                        .strong()
                                        .size(11.0)
                                        .color(theme::ACCENT_RED),
                                );
                                let (dot_r, _) =
                                    ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
                                ui.painter()
                                    .circle_filled(dot_r.center(), 3.5, theme::ACCENT_RED);
                            }
                            if stats.is_replay_running {
                                if stats.is_recording {
                                    ui.separator();
                                }
                                let rep_secs = stats.replay_buffered_secs.round() as u32;
                                let rep_mb = (stats.replay_buffered_bytes / (1024 * 1024)) as u32;
                                let rep_key = (rep_secs, rep_mb);
                                if self.cached_replay_key != rep_key {
                                    self.cached_replay_label =
                                        format!("REPLAY  {}s  •  {} MB", rep_secs, rep_mb);
                                    self.cached_replay_key = rep_key;
                                }
                                ui.label(
                                    RichText::new(&self.cached_replay_label)
                                        .monospace()
                                        .size(11.0)
                                        .color(theme::ACCENT_AMBER),
                                );
                                let (dot_r, _) =
                                    ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
                                ui.painter()
                                    .circle_filled(dot_r.center(), 3.5, theme::ACCENT_AMBER);
                            }
                        });
                    }
                });
            });

        // Bottom telemetry status bar
        egui::TopBottomPanel::bottom("studiolite-status-bar")
            .exact_height(26.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_panel())
                    .stroke(egui::Stroke::new(1.0_f32, theme::border_subtle()))
                    .inner_margin(egui::Margin::symmetric(12, 3)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let rt_stats = self.runtime.stats.read();
                    if !rt_stats.last_status_message.is_empty() {
                        let msg_col = if rt_stats.last_status_is_error {
                            theme::ACCENT_RED
                        } else {
                            theme::text_primary()
                        };
                        ui.label(
                            RichText::new(&rt_stats.last_status_message)
                                .size(11.5)
                                .color(msg_col),
                        );
                    }
                    if let Some(ref saved_path) = rt_stats.last_saved_file {
                        if ui
                            .small_button("Show File")
                            .on_hover_text(saved_path)
                            .clicked()
                        {
                            use std::os::windows::process::CommandExt;
                            let _ = std::process::Command::new("explorer.exe")
                                .raw_arg(format!("/select,\"{}\"", saved_path))
                                .spawn();
                        }
                    }

                    // OBS-style bottom-right telemetry strip: [●] 00:00:00  |  CPU: 0.4%  |  60.00 / 60.00 FPS
                    let target_fps = self.target_fps();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let fps_key = ((stats.compositor_fps * 100.0).round() as u32, target_fps);
                        if self.cached_fps_key != fps_key {
                            self.cached_fps_label =
                                format!("{:.2} / {:.2} FPS", stats.compositor_fps, target_fps as f32);
                            self.cached_fps_key = fps_key;
                        }
                        ui.label(
                            RichText::new(&self.cached_fps_label)
                                .monospace()
                                .size(11.5)
                                .color(theme::text_primary()),
                        );

                        ui.separator();

                        let cpu_pct = self.cpu_sampler.sample_pct();
                        let cpu_key = (cpu_pct * 10.0).round() as u32;
                        if self.cached_cpu_key != cpu_key {
                            self.cached_cpu_label = format!("CPU: {:.1}%", cpu_pct);
                            self.cached_cpu_key = cpu_key;
                        }
                        ui.label(
                            RichText::new(&self.cached_cpu_label)
                                .monospace()
                                .size(11.5)
                                .color(theme::text_primary()),
                        );

                        ui.separator();

                        let rec_secs = if stats.is_recording {
                            stats
                                .recording_started_at
                                .map(|t| t.elapsed().as_secs())
                                .unwrap_or(0)
                        } else {
                            0
                        };
                        if self.cached_rec_time_key != rec_secs {
                            let h = rec_secs / 3600;
                            let m = (rec_secs % 3600) / 60;
                            let s = rec_secs % 60;
                            self.cached_rec_time_label = format!("{:02}:{:02}:{:02}", h, m, s);
                            self.cached_rec_time_key = rec_secs;
                        }
                        ui.label(
                            RichText::new(&self.cached_rec_time_label)
                                .monospace()
                                .size(11.5)
                                .color(if stats.is_recording {
                                    theme::text_primary()
                                } else {
                                    theme::text_muted()
                                }),
                        );
                        let (dot_rect, _) =
                            ui.allocate_exact_size(egui::vec2(12.0, 14.0), egui::Sense::hover());
                        let dot_col = if stats.is_recording {
                            theme::ACCENT_RED
                        } else {
                            Color32::from_rgb(92, 96, 108)
                        };
                        ui.painter().circle_filled(dot_rect.center(), 4.5, dot_col);

                        if stats.is_recording || stats.is_replay_running {
                            ui.separator();
                            let enc_key = (
                                ((stats.encoded_bitrate_kbps / 100.0).round() as u32),
                                stats.dropped_frames,
                            );
                            if self.cached_enc_stat_key != enc_key {
                                self.cached_enc_stat_label = format!(
                                    "{:.1} Mbps  •  Drop: {}",
                                    stats.encoded_bitrate_kbps / 1000.0,
                                    stats.dropped_frames
                                );
                                self.cached_enc_stat_key = enc_key;
                            }
                            ui.label(
                                RichText::new(&self.cached_enc_stat_label)
                                    .monospace()
                                    .size(11.0)
                                    .color(theme::accent()),
                            );
                        }
                    });
                });
            });

        // Bottom Studio Docks (Scenes | Sources | Multi-Track Audio Mixer | Controls)
        let mut pending_controls_action: Option<ControlsAction> = None;
        egui::TopBottomPanel::bottom("studiolite-studio-docks")
            .resizable(true)
            .default_height(256.0)
            .min_height(195.0)
            .max_height(420.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_deep())
                    .inner_margin(egui::Margin::symmetric(10, 8)),
            )
            .show(ctx, |ui| {
                let total_w = ui.available_width();
                let spacing = 8.0;
                let usable = (total_w - spacing * 3.0).max(400.0);
                let w_scenes = (usable * 0.16).max(145.0);
                let w_sources = (usable * 0.25).max(220.0);
                let w_controls = (usable * 0.21).max(200.0);
                let w_mixer = (usable - w_scenes - w_sources - w_controls).max(260.0);
                let dock_h = ui.available_height();

                let mut cfg = self.config.write();
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = spacing;

                    ui.allocate_ui_with_layout(
                        egui::vec2(w_scenes, dock_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            config_dirty |= panels::show_scenes_dock(
                                ui,
                                &mut cfg,
                                &mut self.dialogs,
                                &mut self.selected_source_id,
                            );
                        },
                    );

                    ui.allocate_ui_with_layout(
                        egui::vec2(w_sources, dock_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            let (d, open_fx) = panels::show_sources_dock(
                                ui,
                                &mut cfg,
                                &self.runtime,
                                &mut self.dialogs,
                                &mut self.selected_source_id,
                            );
                            config_dirty |= d;
                            if let Some(id) = open_fx {
                                self.filter_window_source_id = Some(id);
                                self.notifier.open_aux_window(AuxWindowKind::Filters);
                            }
                        },
                    );

                    ui.allocate_ui_with_layout(
                        egui::vec2(w_mixer, dock_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            let (d, open_audio_set) = panels::show_audio_mixer_dock(
                                ui,
                                &mut cfg,
                                &self.runtime,
                                &mut self.dialogs,
                            );
                            config_dirty |= d;
                            if open_audio_set {
                                self.notifier.open_settings(Some(SettingsTab::Audio));
                            }
                        },
                    );

                    ui.allocate_ui_with_layout(
                        egui::vec2(w_controls, dock_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            pending_controls_action = panels::show_controls_dock(
                                ui,
                                &cfg,
                                &stats,
                                &self.selected_source_id,
                            );
                        },
                    );
                });
            });

        // Execute deferred controls actions AFTER `self.config.write()` is released (zero deadlock!)
        if let Some(action) = pending_controls_action {
            match action {
                ControlsAction::ToggleRecording => self.encoder.toggle_recording(),
                ControlsAction::ToggleReplayBuffer => self.encoder.toggle_replay_buffer(),
                ControlsAction::SaveReplay => self.encoder.save_replay(),
                ControlsAction::OpenSettings => {
                    self.notifier.open_settings(None);
                }
                ControlsAction::OpenFilters(id) => {
                    self.filter_window_source_id = Some(id);
                    self.notifier.open_aux_window(AuxWindowKind::Filters);
                }
            }
        }

        // Main Center Live GPU Preview Viewport
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_deep())
                    .inner_margin(egui::Margin::symmetric(10, 8)),
            )
            .show(ctx, |ui| {
                let mut cfg = self.config.write();
                let (dirty, open_fx) = self.preview_state.show(
                    ui,
                    ctx,
                    &mut cfg,
                    &self.runtime,
                    &stats,
                    &mut self.selected_source_id,
                    &self.notifier,
                );
                config_dirty |= dirty;
                if let Some(id) = open_fx {
                    self.filter_window_source_id = Some(id);
                    self.notifier.open_aux_window(AuxWindowKind::Filters);
                }
            });

        // Open detachable native OS windows for any newly triggered dialogs
        if std::mem::take(&mut self.dialogs.just_opened_add_source) {
            self.notifier.open_aux_window(AuxWindowKind::AddSource);
        }
        if std::mem::take(&mut self.dialogs.just_opened_edit_source) {
            self.notifier.open_aux_window(AuxWindowKind::EditSource);
        }
        if std::mem::take(&mut self.dialogs.just_opened_add_audio) {
            self.notifier.open_aux_window(AuxWindowKind::AddAudio);
        }

        if config_dirty {
            self.runtime.bump_config_revision();
            // Debounce disk JSON writes (500ms) so dragging sliders never blocks UI on SSD I/O!
            self.config_save_due = Some(Instant::now() + Duration::from_millis(500));
            ctx.request_repaint_after(Duration::from_millis(520));
        }
        if let Some(due) = self.config_save_due {
            if Instant::now() >= due {
                self.config_save_due = None;
                self.config.read().save();
            }
        }
    }

    /// Returns the live titlebar string for a detachable auxiliary OS window.
    pub fn aux_window_title(&self, kind: AuxWindowKind) -> String {
        match kind {
            AuxWindowKind::Settings => "StudioLite Settings".to_string(),
            AuxWindowKind::About => "About StudioLite".to_string(),
            AuxWindowKind::Filters => {
                let src_name = self
                    .filter_window_source_id
                    .as_deref()
                    .and_then(|id| {
                        let cfg = self.config.read();
                        cfg.active_scene()
                            .and_then(|s| s.sources.iter().find(|x| x.id == id))
                            .map(|x| x.name.clone())
                    })
                    .unwrap_or_else(|| "Source".to_string());
                format!("GPU Filters — {}", src_name)
            }
            AuxWindowKind::AddSource => "Add Source to Scene".to_string(),
            AuxWindowKind::EditSource => "Source Properties".to_string(),
            AuxWindowKind::AddAudio => "Add Audio Source".to_string(),
        }
    }

    /// Cleans up dialog state when a detachable auxiliary OS window is closed via X or Esc.
    pub fn on_aux_window_closed(&mut self, kind: AuxWindowKind) {
        match kind {
            AuxWindowKind::Settings => self.flush_pending_config_save(),
            AuxWindowKind::About => {}
            AuxWindowKind::Filters => {
                self.filter_window_source_id = None;
                self.flush_pending_config_save();
            }
            AuxWindowKind::AddSource => {
                self.dialogs.show_add_source = false;
                self.dialogs.release_source_dialog_caches();
                self.flush_pending_config_save();
            }
            AuxWindowKind::EditSource => {
                self.dialogs.edit_source = None;
                self.dialogs.release_source_dialog_caches();
                self.flush_pending_config_save();
            }
            AuxWindowKind::AddAudio => {
                self.dialogs.show_add_audio = false;
                self.dialogs.release_audio_dialog_caches();
                self.flush_pending_config_save();
            }
        }
    }

    /// Renders any detachable native OS auxiliary window (`Settings`, `About`, `Filters`, `AddSource`,
    /// `EditSource`, `AddAudio`). Returns `(config_dirty, close_requested)`.
    pub fn render_aux_window(
        &mut self,
        kind: AuxWindowKind,
        ctx: &egui::Context,
        settings_state: &mut SettingsModalState,
    ) -> (bool, bool) {
        let (dirty, close_requested) = match kind {
            AuxWindowKind::Settings => {
                let mut cfg = self.config.write();
                let native_sizes = self.runtime.source_native_sizes.read();
                settings_modal::show_settings_panel(
                    ctx,
                    &mut cfg,
                    settings_state,
                    self.encoder.is_active(),
                    &self.gpu_support,
                    &native_sizes,
                )
            }
            AuxWindowKind::About => self.render_about_panel(ctx),
            AuxWindowKind::Filters => {
                let mut cfg = self.config.write();
                filters_modal::show_filters_panel(
                    ctx,
                    &mut cfg,
                    &mut self.filter_window_source_id,
                    &self.runtime,
                    &self.notifier,
                )
            }
            AuxWindowKind::AddSource => {
                let mut cfg = self.config.write();
                panels::show_add_source_panel(
                    ctx,
                    &mut cfg,
                    &mut self.dialogs,
                    &mut self.selected_source_id,
                )
            }
            AuxWindowKind::EditSource => {
                let mut cfg = self.config.write();
                panels::show_edit_source_panel(ctx, &mut cfg, &mut self.dialogs)
            }
            AuxWindowKind::AddAudio => {
                let mut cfg = self.config.write();
                panels::show_add_audio_panel(ctx, &mut cfg, &mut self.dialogs)
            }
        };

        if dirty {
            self.runtime.bump_config_revision();
            self.config_save_due = Some(Instant::now() + Duration::from_millis(350));
            ctx.request_repaint_after(Duration::from_millis(370));
        }
        if close_requested {
            self.flush_pending_config_save();
        } else if let Some(due) = self.config_save_due {
            if Instant::now() >= due {
                self.config_save_due = None;
                self.config.read().save();
            }
        }
        (dirty, close_requested)
    }

    fn render_about_panel(&mut self, ctx: &egui::Context) -> (bool, bool) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return (false, true);
        }
        let mut close_requested = false;

        egui::TopBottomPanel::bottom("about-win-footer")
            .exact_height(42.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_panel())
                    .stroke(egui::Stroke::new(1.0_f32, theme::border_subtle()))
                    .inner_margin(egui::Margin::symmetric(14, 8)),
            )
            .show(ctx, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let close_btn = egui::Button::new(
                        RichText::new("Close").strong().color(Color32::WHITE),
                    )
                    .fill(theme::selection_bg())
                    .min_size(egui::Vec2::new(78.0, 26.0));
                    if ui.add(close_btn).clicked() {
                        close_requested = true;
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_deep())
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("StudioLite")
                        .strong()
                        .size(19.0)
                        .color(theme::accent()),
                );
                ui.label(
                    RichText::new("Ultra-lightweight Rust GPU Studio Recorder & Replay Buffer")
                        .size(12.0)
                        .color(theme::text_muted()),
                );
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                let enc_lbl = self.config.read().encoder.encoder.label();
                ui.label(
                    RichText::new(format!(
                        "GPU: {}",
                        if self.cached_gpu_name.is_empty() {
                            "Detecting..."
                        } else {
                            &self.cached_gpu_name
                        }
                    ))
                    .size(12.0),
                );
                ui.add_space(2.0);
                ui.label(RichText::new(format!("Video Encoder: {}", enc_lbl)).size(12.0));
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "Config: {}",
                            AppConfig::config_path().display()
                        ))
                        .size(11.0)
                        .color(theme::text_muted()),
                    )
                    .truncate(),
                );
            });

        (false, close_requested)
    }

    pub fn flush_pending_config_save(&mut self) {
        if self.config_save_due.take().is_some() {
            self.config.read().save();
        }
    }
}
