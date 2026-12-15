pub mod filters_modal;
pub mod panels;
pub mod preview;
pub mod settings_modal;
pub mod theme;
pub mod window_host;

use crate::audio::AudioMixerEngine;
use crate::compositor::{EngineThread, SharedGpuContext};
use crate::config::AppConfig;
use crate::encoder::EncoderController;
use crate::hotkeys::GlobalHotkeyThread;
use crate::state::SharedRuntime;
use egui::{Color32, RichText};
use panels::{ControlsAction, PanelDialogs};
use parking_lot::RwLock;
use preview::PreviewState;
use settings_modal::{SettingsModalState, SettingsTab};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use window_host::HostNotifier;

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
    settings_state: SettingsModalState,
    selected_source_id: Option<String>,
    filter_window_source_id: Option<String>,
    cached_ui_rev: u64,
    cached_scene_label: String,
    cached_encoder_badge: String,
    cached_fps_key: (u32, u32),
    cached_fps_label: String,
    cached_enc_stat_key: (u32, u64),
    cached_enc_stat_label: String,
    config_save_due: Option<Instant>,
}

impl KestrelApp {
    pub fn new(
        egui_ctx: &egui::Context,
        shared_gpu: SharedGpuContext,
        notifier: HostNotifier,
    ) -> Self {
        theme::apply_studio_theme(egui_ctx);
        // Disable software edge feathering to cut egui CPU tessellation work nearly in half
        egui_ctx.tessellation_options_mut(|o| {
            o.feathering = false;
        });

        let initial_cfg = AppConfig::load();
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
            settings_state: SettingsModalState::default(),
            selected_source_id: initial_sel,
            filter_window_source_id: None,
            cached_ui_rev: 0,
            cached_scene_label: String::new(),
            cached_encoder_badge: String::new(),
            cached_fps_key: (u32::MAX, u32::MAX),
            cached_fps_label: String::new(),
            cached_enc_stat_key: (u32::MAX, u64::MAX),
            cached_enc_stat_label: String::new(),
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
        self.runtime.shutdown.store(true, Ordering::Relaxed);
        self.hotkey_thread.join();
        self.engine_thread.join();
        self.audio.stop_all();
    }
}

impl KestrelApp {
    pub fn update(&mut self, ctx: &egui::Context) {
        let stats = self.runtime.stats.read().snapshot();
        let mut config_dirty = false;

        let cur_rev = self.runtime.config_revision.load(Ordering::Relaxed);
        if cur_rev != self.cached_ui_rev {
            let cfg = self.config.read();
            let scene_name = cfg
                .active_scene()
                .map(|s| s.name.as_str())
                .unwrap_or("");
            self.cached_scene_label = format!("Scene: {}", scene_name);
            self.cached_encoder_badge = format!(
                "{} • {} • {}",
                cfg.encoder.encoder.label(),
                cfg.encoder.nvenc_preset.ffmpeg_arg().to_uppercase(),
                cfg.encoder.container.extension().to_uppercase()
            );
            self.cached_ui_rev = cur_rev;
        }

        // Top studio header bar
        egui::TopBottomPanel::top("kestrel-top-bar")
            .exact_height(34.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_PANEL)
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new("KESTREL")
                            .strong()
                            .size(14.0)
                            .color(theme::ACCENT_CYAN),
                    );
                    ui.label(
                        RichText::new("AV1 STUDIO RECORDER")
                            .size(10.5)
                            .color(theme::TEXT_MUTED),
                    );

                    ui.separator();

                    ui.label(
                        RichText::new(&self.cached_scene_label)
                            .size(12.0)
                            .color(theme::TEXT_PRIMARY),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(&self.cached_encoder_badge)
                                .size(11.0)
                                .color(theme::ACCENT_CYAN),
                        );
                    });
                });
            });

        // Bottom telemetry status bar
        egui::TopBottomPanel::bottom("kestrel-status-bar")
            .exact_height(26.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(15, 18, 25))
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                    .inner_margin(egui::Margin::symmetric(10, 3)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let rt_stats = self.runtime.stats.read();
                    let msg_col = if rt_stats.last_status_is_error {
                        theme::ACCENT_RED
                    } else {
                        theme::TEXT_PRIMARY
                    };
                    ui.label(
                        RichText::new(&rt_stats.last_status_message)
                            .size(11.5)
                            .color(msg_col),
                    );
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

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(&rt_stats.gpu_adapter_name)
                                .size(11.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.separator();
                        let fps_key = (
                            (stats.compositor_fps * 10.0).round() as u32,
                            (stats.compositor_frame_ms * 10.0).round() as u32,
                        );
                        if self.cached_fps_key != fps_key {
                            self.cached_fps_label = format!(
                                "{:.1} FPS  ({:.1} ms)",
                                stats.compositor_fps, stats.compositor_frame_ms
                            );
                            self.cached_fps_key = fps_key;
                        }
                        ui.label(
                            RichText::new(&self.cached_fps_label)
                                .monospace()
                                .size(11.0)
                                .color(theme::ACCENT_GREEN),
                        );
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
                                    .color(theme::ACCENT_CYAN),
                            );
                        }
                    });
                });
            });

        // Bottom Studio Docks (Scenes | Sources | Multi-Track Audio Mixer | Controls)
        let mut pending_controls_action: Option<ControlsAction> = None;
        egui::TopBottomPanel::bottom("kestrel-studio-docks")
            .resizable(true)
            .default_height(248.0)
            .min_height(190.0)
            .max_height(420.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_DEEP)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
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
                                self.settings_state.open_on_tab(SettingsTab::Audio);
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
                    let tab = self.settings_state.tab;
                    self.settings_state.open_on_tab(tab);
                }
                ControlsAction::OpenFilters(id) => {
                    self.filter_window_source_id = Some(id);
                }
            }
        }

        // Main Center Live GPU Preview Viewport
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_DEEP)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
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
                }
            });

        // Floating modals & inspectors
        {
            let mut cfg = self.config.write();
            config_dirty |= panels::show_add_dialogs(
                ctx,
                &mut cfg,
                &mut self.dialogs,
                &mut self.selected_source_id,
            );
            config_dirty |= filters_modal::show_filters_window(
                ctx,
                &mut cfg,
                &mut self.filter_window_source_id,
                &self.runtime,
                &self.notifier,
            );
            config_dirty |= settings_modal::show_settings_modal(
                ctx,
                &mut cfg,
                &mut self.settings_state,
                self.encoder.is_active(),
            );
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
}
