use crate::audio::devices::{enumerate_audio_devices, AudioDeviceInfo};
use crate::config::{
    AppConfig, AudioCodecKind, ContainerFormat, GlobalDeviceSelection, HotkeyBinding,
    MultipassMode, NvencPreset, NvencTune, RateControlMode, VideoEncoderKind, GLOBAL_AUDIO_SLOTS,
    NUM_AUDIO_TRACKS,
};
use crate::ui::theme;
use egui::{Color32, CornerRadius, Margin, RichText, Stroke, Vec2};

#[derive(Default)]
pub struct SettingsModalState {
    pub open: bool,
    pub tab: SettingsTab,
    pub render_devices: Vec<AudioDeviceInfo>,
    pub capture_devices: Vec<AudioDeviceInfo>,
    devices_loaded: bool,
    /// Index of the hotkey slot currently capturing a live key combination (0..4).
    listening_hotkey: Option<usize>,
}

impl SettingsModalState {
    pub fn open_on_tab(&mut self, tab: SettingsTab) {
        self.tab = tab;
        self.open = true;
        self.refresh_audio_devices();
    }

    pub fn refresh_audio_devices(&mut self) {
        self.render_devices = enumerate_audio_devices(true);
        self.capture_devices = enumerate_audio_devices(false);
        self.devices_loaded = true;
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    Audio,
    Encoder,
    Video,
    Replay,
    Hotkeys,
}

pub fn show_settings_modal(
    ctx: &egui::Context,
    config: &mut AppConfig,
    state: &mut SettingsModalState,
    is_encoding: bool,
) -> bool {
    if !state.open {
        return false;
    }

    if !state.devices_loaded {
        state.refresh_audio_devices();
    }

    let mut dirty = false;
    let mut keep_open = true;

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if state.listening_hotkey.is_some() {
            state.listening_hotkey = None;
        } else {
            state.open = false;
            return false;
        }
    }

    let screen = ctx.screen_rect();
    let safe_bounds = screen.shrink2(Vec2::new(16.0, 28.0));
    let max_w = safe_bounds.width().max(500.0);
    let max_h = safe_bounds.height().max(320.0);
    let modal_w = 720.0_f32.min(max_w);
    let modal_h = 500.0_f32.min(max_h);
    let content_h = (modal_h - if is_encoding { 116.0 } else { 82.0 }).max(220.0);
    let initial_pos = egui::Pos2::new(
        (screen.center().x - modal_w * 0.5).max(safe_bounds.left()),
        (screen.center().y - modal_h * 0.5).max(safe_bounds.top()),
    );

    egui::Window::new("⚙ Settings")
        .open(&mut keep_open)
        .collapsible(false)
        .resizable(true)
        .movable(true)
        .constrain_to(safe_bounds)
        .default_pos(initial_pos)
        .default_size(Vec2::new(modal_w, modal_h))
        .min_size(Vec2::new(500.0_f32.min(max_w), 300.0_f32.min(max_h)))
        .max_size(Vec2::new(max_w, max_h))
        .show(ctx, |ui| {
            if is_encoding {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(245, 158, 11, 35))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Encoder is active — Audio device changes apply live, while Video/AV1 changes apply on next Start.")
                                .size(11.5)
                                .color(theme::ACCENT_AMBER),
                        );
                    });
                ui.add_space(6.0);
            }

            ui.horizontal_top(|ui| {
                // OBS-style left settings sidebar
                egui::Frame::new()
                    .fill(theme::BG_DEEP)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.set_width(142.0);
                        ui.set_min_height(content_h);
                        ui.vertical(|ui| {
                            sidebar_tab(ui, &mut state.tab, SettingsTab::Audio, "🔊  Audio");
                            sidebar_tab(ui, &mut state.tab, SettingsTab::Encoder, "🎞  AV1 NVENC");
                            sidebar_tab(ui, &mut state.tab, SettingsTab::Video, "🖥  Video");
                            sidebar_tab(ui, &mut state.tab, SettingsTab::Replay, "↺  Replay");
                            sidebar_tab(ui, &mut state.tab, SettingsTab::Hotkeys, "⌨  Hotkeys");
                        });
                    });

                ui.add_space(6.0);

                // Right settings body
                ui.vertical(|ui| {
                    ui.set_min_height(content_h);
                    egui::ScrollArea::vertical()
                        .id_salt("settings-body-scroll")
                        .max_height(content_h)
                        .show(ui, |ui| match state.tab {
                            SettingsTab::Audio => {
                                dirty |= show_audio_tab(ui, config, state);
                            }
                            SettingsTab::Encoder => {
                                dirty |= show_encoder_tab(ui, config);
                            }
                            SettingsTab::Video => {
                                dirty |= show_video_tab(ui, config);
                            }
                            SettingsTab::Replay => {
                                dirty |= show_replay_tab(ui, config);
                            }
                            SettingsTab::Hotkeys => {
                                dirty |= show_hotkeys_tab(ctx, ui, config, &mut state.listening_hotkey);
                            }
                        });
                        if state.tab != SettingsTab::Hotkeys {
                            state.listening_hotkey = None;
                        }
                });
            });

            ui.add_space(6.0);
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Done").clicked() {
                    state.open = false;
                }
            });
        });

    if !keep_open {
        state.open = false;
        state.listening_hotkey = None;
    }

    dirty
}

fn sidebar_tab(
    ui: &mut egui::Ui,
    current: &mut SettingsTab,
    target: SettingsTab,
    label: &str,
) {
    let selected = *current == target;
    let btn = egui::Button::new(
        RichText::new(label)
            .size(12.5)
            .color(if selected {
                Color32::WHITE
            } else {
                theme::TEXT_PRIMARY
            }),
    )
    .fill(if selected {
        Color32::from_rgb(37, 99, 235)
    } else {
        Color32::TRANSPARENT
    })
    .stroke(if selected {
        Stroke::new(1.0_f32, theme::ACCENT_CYAN)
    } else {
        Stroke::NONE
    })
    .corner_radius(CornerRadius::same(5))
    .min_size(Vec2::new(ui.available_width(), 28.0));

    if ui.add(btn).clicked() {
        *current = target;
    }
}

fn show_audio_tab(
    ui: &mut egui::Ui,
    config: &mut AppConfig,
    state: &mut SettingsModalState,
) -> bool {
    let mut dirty = false;

    // OBS-style Global Audio Devices card
    egui::Frame::new()
        .fill(theme::BG_CARD)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Global Audio Devices").strong().size(13.5));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("↻ Refresh Devices")
                        .on_hover_text("Re-scan connected Windows playback and microphone devices")
                        .clicked()
                    {
                        state.refresh_audio_devices();
                    }
                });
            });
            ui.add_space(6.0);

            let combo_w = (ui.available_width() - 165.0).max(260.0);

            egui::Grid::new("global-audio-grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    for slot in &GLOBAL_AUDIO_SLOTS {
                        // Right-aligned OBS-style label
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.set_min_width(142.0);
                            ui.label(RichText::new(slot.label).size(12.0));
                        });

                        let devices = if slot.is_render {
                            &state.render_devices
                        } else {
                            &state.capture_devices
                        };

                        let current_sel = config.get_global_audio_device(slot.id);
                        let selected_text = match &current_sel {
                            GlobalDeviceSelection::Disabled => "Disabled".to_string(),
                            GlobalDeviceSelection::Default => "Default".to_string(),
                            GlobalDeviceSelection::Device { id, name } => {
                                if let Some(live) = devices.iter().find(|d| d.id == *id) {
                                    live.name.clone()
                                } else {
                                    format!("{} (Disconnected)", name)
                                }
                            }
                        };

                        let mut new_sel: Option<GlobalDeviceSelection> = None;

                        egui::ComboBox::from_id_salt(format!("global-audio-{}", slot.id))
                            .width(combo_w)
                            .selected_text(selected_text)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        matches!(current_sel, GlobalDeviceSelection::Disabled),
                                        "Disabled",
                                    )
                                    .clicked()
                                {
                                    new_sel = Some(GlobalDeviceSelection::Disabled);
                                }
                                if ui
                                    .selectable_label(
                                        matches!(current_sel, GlobalDeviceSelection::Default),
                                        "Default",
                                    )
                                    .clicked()
                                {
                                    new_sel = Some(GlobalDeviceSelection::Default);
                                }
                                if !devices.is_empty() {
                                    ui.separator();
                                    for dev in devices {
                                        let is_this = matches!(
                                            &current_sel,
                                            GlobalDeviceSelection::Device { id, .. } if *id == dev.id
                                        );
                                        if ui.selectable_label(is_this, &dev.name).clicked() {
                                            new_sel = Some(GlobalDeviceSelection::Device {
                                                id: dev.id.clone(),
                                                name: dev.name.clone(),
                                            });
                                        }
                                    }
                                }
                            });

                        if let Some(chosen) = new_sel {
                            if chosen != current_sel {
                                config.set_global_audio_device(slot, chosen);
                                dirty = true;
                            }
                        }

                        ui.end_row();
                    }
                });

            ui.add_space(4.0);
            ui.label(
                RichText::new("Changes take effect immediately in the Audio Mixer while preserving volume, mute, and track routing.")
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
            );
        });

    ui.add_space(10.0);

    // Audio Encoding & Track Titles card
    egui::Frame::new()
        .fill(theme::BG_CARD)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.label(RichText::new("Audio Tracks & Encoding").strong().size(13.0));
            ui.add_space(6.0);

            egui::Grid::new("audio-enc-grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Audio Codec:");
                    egui::ComboBox::from_id_salt("audio-codec")
                        .selected_text(config.encoder.audio_codec.label())
                        .show_ui(ui, |ui| {
                            for c in AudioCodecKind::ALL {
                                dirty |= ui
                                    .selectable_value(
                                        &mut config.encoder.audio_codec,
                                        c,
                                        c.label(),
                                    )
                                    .changed();
                            }
                        });
                    ui.end_row();

                    ui.label("Audio Bitrate (per track):");
                    dirty |= ui
                        .add(
                            egui::Slider::new(&mut config.encoder.audio_bitrate_kbps, 96..=320)
                                .suffix(" kbps"),
                        )
                        .changed();
                    ui.end_row();

                    for i in 0..NUM_AUDIO_TRACKS {
                        ui.label(format!("Track {} Name:", i + 1));
                        dirty |= ui
                            .add(
                                egui::TextEdit::singleline(&mut config.audio_track_names[i])
                                    .desired_width(240.0),
                            )
                            .changed();
                        ui.end_row();
                    }
                });
        });

    dirty
}

fn show_encoder_tab(ui: &mut egui::Ui, config: &mut AppConfig) -> bool {
    let mut dirty = false;

    egui::Frame::new()
        .fill(theme::BG_CARD)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.label(RichText::new("RTX 50 / AV1 Hardware Encoder").strong().size(13.5));
            ui.add_space(6.0);

            egui::Grid::new("enc-grid")
                .num_columns(2)
                .spacing([14.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Video Encoder:");
                    egui::ComboBox::from_id_salt("enc-kind")
                        .selected_text(config.encoder.encoder.label())
                        .show_ui(ui, |ui| {
                            dirty |= ui
                                .selectable_value(
                                    &mut config.encoder.encoder,
                                    VideoEncoderKind::NvencAv1,
                                    VideoEncoderKind::NvencAv1.label(),
                                )
                                .changed();
                            dirty |= ui
                                .selectable_value(
                                    &mut config.encoder.encoder,
                                    VideoEncoderKind::SvtAv1,
                                    VideoEncoderKind::SvtAv1.label(),
                                )
                                .changed();
                        });
                    ui.end_row();

                    if config.encoder.encoder == VideoEncoderKind::NvencAv1 {
                        ui.label("NVENC Preset:");
                        egui::ComboBox::from_id_salt("nvenc-preset")
                            .selected_text(config.encoder.nvenc_preset.label())
                            .show_ui(ui, |ui| {
                                for p in NvencPreset::ALL {
                                    dirty |= ui
                                        .selectable_value(
                                            &mut config.encoder.nvenc_preset,
                                            p,
                                            p.label(),
                                        )
                                        .changed();
                                }
                            });
                        ui.end_row();

                        ui.label("NVENC Tuning:");
                        egui::ComboBox::from_id_salt("nvenc-tune")
                            .selected_text(config.encoder.nvenc_tune.label())
                            .show_ui(ui, |ui| {
                                for t in NvencTune::ALL {
                                    dirty |= ui
                                        .selectable_value(&mut config.encoder.nvenc_tune, t, t.label())
                                        .changed();
                                }
                            });
                        ui.end_row();

                        ui.label("Rate Control:");
                        egui::ComboBox::from_id_salt("nvenc-rc")
                            .selected_text(config.encoder.rate_control.label())
                            .show_ui(ui, |ui| {
                                for rc in RateControlMode::ALL {
                                    dirty |= ui
                                        .selectable_value(
                                            &mut config.encoder.rate_control,
                                            rc,
                                            rc.label(),
                                        )
                                        .changed();
                                }
                            });
                        ui.end_row();

                        match config.encoder.rate_control {
                            RateControlMode::VbrCq | RateControlMode::ConstQp => {
                                ui.label("CQ / QP Level (lower = sharper):");
                                dirty |= ui
                                    .add(
                                        egui::Slider::new(&mut config.encoder.cq_level, 12..=45)
                                            .text("CQ"),
                                    )
                                    .changed();
                                ui.end_row();
                            }
                            RateControlMode::Cbr => {
                                ui.label("Target Bitrate:");
                                dirty |= ui
                                    .add(
                                        egui::Slider::new(
                                            &mut config.encoder.bitrate_kbps,
                                            2000..=80000,
                                        )
                                        .suffix(" kbps"),
                                    )
                                    .changed();
                                ui.end_row();
                            }
                        }

                        ui.label("Multipass Mode:");
                        egui::ComboBox::from_id_salt("nvenc-mp")
                            .selected_text(config.encoder.multipass.label())
                            .show_ui(ui, |ui| {
                                for mp in MultipassMode::ALL {
                                    dirty |= ui
                                        .selectable_value(
                                            &mut config.encoder.multipass,
                                            mp,
                                            mp.label(),
                                        )
                                        .changed();
                                }
                            });
                        ui.end_row();

                        ui.label("RC Lookahead:");
                        dirty |= ui
                            .add(
                                egui::Slider::new(&mut config.encoder.rc_lookahead, 0..=32)
                                    .suffix(" frames"),
                            )
                            .changed();
                        ui.end_row();

                        ui.label("RTX 50 Options:");
                        ui.vertical(|ui| {
                            dirty |= ui
                                .checkbox(
                                    &mut config.encoder.ten_bit,
                                    "10-bit AV1 High Bit Depth (-highbitdepth 1)",
                                )
                                .changed();
                            dirty |= ui
                                .checkbox(
                                    &mut config.encoder.spatial_aq,
                                    "Spatial Adaptive Quantization (Spatial AQ)",
                                )
                                .changed();
                        });
                        ui.end_row();
                    } else {
                        ui.label("SVT-AV1 CRF:");
                        dirty |= ui
                            .add(egui::Slider::new(&mut config.encoder.cq_level, 16..=45))
                            .changed();
                        ui.end_row();
                    }
                });
        });

    dirty
}

fn show_video_tab(ui: &mut egui::Ui, config: &mut AppConfig) -> bool {
    let mut dirty = false;

    egui::Frame::new()
        .fill(theme::BG_CARD)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.label(RichText::new("Video & Recording Output").strong().size(13.5));
            ui.add_space(6.0);

            egui::Grid::new("video-grid")
                .num_columns(2)
                .spacing([14.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Canvas / Output Resolution:");
                    ui.horizontal(|ui| {
                        for (lbl, w, h) in [
                            ("720p", 1280u32, 720u32),
                            ("1080p", 1920, 1080),
                            ("1440p", 2560, 1440),
                            ("4K", 3840, 2160),
                        ] {
                            let sel = config.video.canvas_width == w
                                && config.video.canvas_height == h;
                            if ui.selectable_label(sel, lbl).clicked() {
                                config.video.canvas_width = w;
                                config.video.canvas_height = h;
                                dirty = true;
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("Custom W × H:");
                    ui.horizontal(|ui| {
                        dirty |= ui
                            .add(
                                egui::DragValue::new(&mut config.video.canvas_width)
                                    .range(320..=7680)
                                    .speed(4),
                            )
                            .changed();
                        ui.label("×");
                        dirty |= ui
                            .add(
                                egui::DragValue::new(&mut config.video.canvas_height)
                                    .range(240..=4320)
                                    .speed(2),
                            )
                            .changed();
                    });
                    ui.end_row();

                    ui.label("Framerate (FPS):");
                    ui.horizontal(|ui| {
                        for fps in [30u32, 60, 120] {
                            if ui
                                .selectable_label(config.video.fps == fps, format!("{} FPS", fps))
                                .clicked()
                            {
                                config.video.fps = fps;
                                dirty = true;
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("Container Format:");
                    egui::ComboBox::from_id_salt("container-fmt")
                        .selected_text(config.encoder.container.label())
                        .show_ui(ui, |ui| {
                            for c in ContainerFormat::ALL {
                                dirty |= ui
                                    .selectable_value(&mut config.encoder.container, c, c.label())
                                    .changed();
                            }
                        });
                    ui.end_row();

                    ui.label("Output Folder:");
                    ui.horizontal(|ui| {
                        dirty |= ui
                            .add(
                                egui::TextEdit::singleline(&mut config.output_dir)
                                    .desired_width(250.0),
                            )
                            .changed();
                        if ui.button("Browse...").clicked() {
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                config.output_dir = dir.to_string_lossy().to_string();
                                dirty = true;
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("Live Preview:");
                    dirty |= ui
                        .checkbox(
                            &mut config.video.preview_enabled,
                            "Enable live GPU preview (disable for zero preview overhead on 2nd monitor)",
                        )
                        .changed();
                    ui.end_row();
                });
        });

    dirty
}

fn show_replay_tab(ui: &mut egui::Ui, config: &mut AppConfig) -> bool {
    let mut dirty = false;

    egui::Frame::new()
        .fill(theme::BG_CARD)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.label(RichText::new("Zero-Disk In-Memory Replay Buffer").strong().size(13.5));
            ui.add_space(6.0);

            egui::Grid::new("replay-grid")
                .num_columns(2)
                .spacing([14.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Replay Duration:");
                    dirty |= ui
                        .add(
                            egui::Slider::new(&mut config.replay.duration_secs, 5..=300)
                                .suffix(" sec"),
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Max RAM Budget:");
                    dirty |= ui
                        .add(
                            egui::Slider::new(&mut config.replay.max_memory_mb, 64..=4096)
                                .suffix(" MB"),
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Keyframe / GOP Interval:");
                    dirty |= ui
                        .add(egui::Slider::new(&mut config.replay.gop_secs, 1..=4).suffix(" sec"))
                        .changed();
                    ui.end_row();

                    ui.label("Automation:");
                    ui.vertical(|ui| {
                        dirty |= ui
                            .checkbox(
                                &mut config.replay.auto_start,
                                "Auto-start Replay Buffer when Kestrel launches",
                            )
                            .changed();
                        dirty |= ui
                            .checkbox(
                                &mut config.replay.sound_cue_on_save,
                                "Play confirmation chime when Replay clip saves",
                            )
                            .changed();
                    });
                    ui.end_row();
                });
        });

    dirty
}

fn show_hotkeys_tab(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    config: &mut AppConfig,
    listening: &mut Option<usize>,
) -> bool {
    let mut dirty = false;

    // If a slot is listening, capture any pressed key combo directly (OBS-style click-to-bind!)
    if let Some(slot_idx) = *listening {
        if let Some(captured) = capture_pressed_hotkey(ctx) {
            match slot_idx {
                0 => config.hotkeys.toggle_recording = captured,
                1 => config.hotkeys.toggle_replay_buffer = captured,
                2 => config.hotkeys.save_replay = captured,
                3 => config.hotkeys.toggle_mic_mute = captured,
                _ => {}
            }
            *listening = None;
            dirty = true;
        }
    }

    egui::Frame::new()
        .fill(theme::BG_CARD)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.label(RichText::new("Global Hotkeys").strong().size(13.5));
            ui.label(
                RichText::new("Click any binding and press your desired key combo (Esc cancels, × clears).")
                    .size(11.5)
                    .color(theme::TEXT_MUTED),
            );
            ui.add_space(6.0);

            egui::Grid::new("hk-grid")
                .num_columns(2)
                .spacing([14.0, 8.0])
                .show(ui, |ui| {
                    dirty |= hotkey_binder_row(
                        ui,
                        0,
                        "Start / Stop Recording:",
                        &mut config.hotkeys.toggle_recording,
                        listening,
                    );
                    dirty |= hotkey_binder_row(
                        ui,
                        1,
                        "Start / Stop Replay Buffer:",
                        &mut config.hotkeys.toggle_replay_buffer,
                        listening,
                    );
                    dirty |= hotkey_binder_row(
                        ui,
                        2,
                        "Save Replay Clip:",
                        &mut config.hotkeys.save_replay,
                        listening,
                    );
                    dirty |= hotkey_binder_row(
                        ui,
                        3,
                        "Toggle Mic Mute:",
                        &mut config.hotkeys.toggle_mic_mute,
                        listening,
                    );
                });
        });

    dirty
}

fn hotkey_binder_row(
    ui: &mut egui::Ui,
    slot_idx: usize,
    label: &str,
    binding: &mut HotkeyBinding,
    listening: &mut Option<usize>,
) -> bool {
    let mut changed = false;
    let is_listening = *listening == Some(slot_idx);
    ui.label(label);
    ui.horizontal(|ui| {
        let btn_text = if is_listening {
            RichText::new("Press any key combo... (Esc)")
                .strong()
                .color(Color32::from_rgb(15, 15, 15))
        } else if binding.vk == 0 {
            RichText::new("Not Bound").color(theme::TEXT_MUTED)
        } else {
            RichText::new(&binding.label)
                .strong()
                .monospace()
                .color(Color32::WHITE)
        };
        let btn = egui::Button::new(btn_text)
            .fill(if is_listening {
                theme::ACCENT_AMBER
            } else {
                theme::BG_DEEP
            })
            .stroke(Stroke::new(
                1.0_f32,
                if is_listening {
                    theme::ACCENT_AMBER
                } else {
                    theme::BORDER_SUBTLE
                },
            ))
            .min_size(Vec2::new(205.0, 26.0));
        if ui
            .add(btn)
            .on_hover_text("Click then press any key or Ctrl/Shift/Alt combination")
            .clicked()
        {
            *listening = if is_listening { None } else { Some(slot_idx) };
        }

        if ui
            .add_enabled(
                binding.vk != 0,
                egui::Button::new(RichText::new("×").size(13.0)).min_size(Vec2::new(26.0, 26.0)),
            )
            .on_hover_text("Clear hotkey binding")
            .clicked()
        {
            *binding = HotkeyBinding::unbound();
            if is_listening {
                *listening = None;
            }
            changed = true;
        }
    });
    ui.end_row();
    changed
}

fn capture_pressed_hotkey(ctx: &egui::Context) -> Option<HotkeyBinding> {
    ctx.input(|input| {
        for ev in &input.events {
            if let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = ev
            {
                if let Some((vk, name)) = egui_key_to_win32_vk(*key) {
                    return Some(HotkeyBinding::new(
                        modifiers.ctrl,
                        modifiers.shift,
                        modifiers.alt,
                        vk,
                        name,
                    ));
                }
            }
        }
        None
    })
}

fn egui_key_to_win32_vk(key: egui::Key) -> Option<(u32, &'static str)> {
    use egui::Key::*;
    Some(match key {
        A => (0x41, "A"), B => (0x42, "B"), C => (0x43, "C"), D => (0x44, "D"),
        E => (0x45, "E"), F => (0x46, "F"), G => (0x47, "G"), H => (0x48, "H"),
        I => (0x49, "I"), J => (0x4A, "J"), K => (0x4B, "K"), L => (0x4C, "L"),
        M => (0x4D, "M"), N => (0x4E, "N"), O => (0x4F, "O"), P => (0x50, "P"),
        Q => (0x51, "Q"), R => (0x52, "R"), S => (0x53, "S"), T => (0x54, "T"),
        U => (0x55, "U"), V => (0x56, "V"), W => (0x57, "W"), X => (0x58, "X"),
        Y => (0x59, "Y"), Z => (0x5A, "Z"),
        Num0 => (0x30, "0"), Num1 => (0x31, "1"), Num2 => (0x32, "2"), Num3 => (0x33, "3"),
        Num4 => (0x34, "4"), Num5 => (0x35, "5"), Num6 => (0x36, "6"), Num7 => (0x37, "7"),
        Num8 => (0x38, "8"), Num9 => (0x39, "9"),
        F1 => (0x70, "F1"), F2 => (0x71, "F2"), F3 => (0x72, "F3"), F4 => (0x73, "F4"),
        F5 => (0x74, "F5"), F6 => (0x75, "F6"), F7 => (0x76, "F7"), F8 => (0x77, "F8"),
        F9 => (0x78, "F9"), F10 => (0x79, "F10"), F11 => (0x7A, "F11"), F12 => (0x7B, "F12"),
        Insert => (0x2D, "Insert"),
        Delete => (0x2E, "Delete"),
        Home => (0x24, "Home"),
        End => (0x23, "End"),
        PageUp => (0x21, "PageUp"),
        PageDown => (0x22, "PageDown"),
        Space => (0x20, "Space"),
        Minus => (0xBD, "-"),
        Equals => (0xBB, "="),
        OpenBracket => (0xDB, "["),
        CloseBracket => (0xDD, "]"),
        Backslash => (0xDC, "\\"),
        Semicolon => (0xBA, ";"),
        Quote => (0xDE, "'"),
        Comma => (0xBC, ","),
        Period => (0xBE, "."),
        Slash => (0xBF, "/"),
        Backtick => (0xC0, "`"),
        ArrowUp => (0x26, "Up"),
        ArrowDown => (0x28, "Down"),
        ArrowLeft => (0x25, "Left"),
        ArrowRight => (0x27, "Right"),
        _ => return None,
    })
}
