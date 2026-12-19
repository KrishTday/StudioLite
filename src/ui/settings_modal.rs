use crate::audio::devices::{enumerate_audio_devices, AudioDeviceInfo};
use crate::config::{
    AmfQuality, AppConfig, AudioCodecKind, ContainerFormat, CpuPreset, EncoderProfilePreset,
    GlobalDeviceSelection, GpuEncoderSupport, GpuVendor, HotkeyBinding, MultipassMode,
    NvencPreset, NvencTune, RateControlMode, ThemeKind, VideoEncoderKind, GLOBAL_AUDIO_SLOTS,
    NUM_AUDIO_TRACKS,
};
use crate::ui::theme;
use egui::{Color32, CornerRadius, Margin, RichText, Stroke, Vec2};

#[derive(Default)]
pub struct SettingsModalState {
    pub tab: SettingsTab,
    pub render_devices: Vec<AudioDeviceInfo>,
    pub capture_devices: Vec<AudioDeviceInfo>,
    devices_loaded: bool,
    /// Index of the hotkey slot currently capturing a live key combination (0..4).
    listening_hotkey: Option<usize>,
}

impl SettingsModalState {
    pub fn set_tab(&mut self, tab: SettingsTab) {
        self.tab = tab;
        // Lazily enumerate WASAPI devices only when actually viewing the Audio tab (0.1ms instant open!)
        if tab == SettingsTab::Audio {
            self.refresh_audio_devices();
        }
    }

    pub fn refresh_audio_devices(&mut self) {
        self.render_devices = enumerate_audio_devices(true);
        self.capture_devices = enumerate_audio_devices(false);
        self.devices_loaded = true;
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    #[default]
    Output,
    Audio,
    Video,
    Replay,
    Hotkeys,
}

/// Renders the full edge-to-edge StudioLite Settings UI inside its own detachable native OS window.
/// Returns `(config_dirty, close_requested)`.
pub fn show_settings_panel(
    ctx: &egui::Context,
    config: &mut AppConfig,
    state: &mut SettingsModalState,
    is_encoding: bool,
    gpu_support: &GpuEncoderSupport,
    native_sizes: &std::collections::HashMap<String, (u32, u32)>,
) -> (bool, bool) {
    if state.tab == SettingsTab::Audio && !state.devices_loaded {
        state.refresh_audio_devices();
    }

    let mut dirty = false;
    let mut close_requested = false;

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if state.listening_hotkey.is_some() {
            state.listening_hotkey = None;
        } else {
            return (false, true);
        }
    }

    // Bottom footer bar with Done button (always pinned cleanly at any window height)
    egui::TopBottomPanel::bottom("settings-win-footer")
        .exact_height(42.0)
        .frame(
            egui::Frame::new()
                .fill(theme::bg_panel())
                .stroke(Stroke::new(1.0_f32, theme::border_subtle()))
                .inner_margin(Margin::symmetric(12, 7)),
        )
        .show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let done_btn = egui::Button::new(
                    RichText::new("Done").strong().color(Color32::WHITE),
                )
                .fill(theme::selection_bg())
                .min_size(Vec2::new(82.0, 26.0));
                if ui.add(done_btn).clicked() {
                    close_requested = true;
                }
            });
        });

    // Optional live-encoding notice banner at top
    if is_encoding {
        egui::TopBottomPanel::top("settings-win-encoding-banner")
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_deep())
                    .inner_margin(Margin {
                        left: 12,
                        right: 12,
                        top: 10,
                        bottom: 2,
                    }),
            )
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(245, 158, 11, 32))
                    .stroke(Stroke::new(1.0_f32, theme::ACCENT_AMBER))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Encoder is active — Theme & Audio changes apply live; Output/Video encoder settings apply on next Start.")
                                .size(11.5)
                                .color(theme::ACCENT_AMBER),
                        );
                    });
            });
    }

    // Left OBS-style category rail
    egui::SidePanel::left("settings-win-sidebar")
        .resizable(false)
        .exact_width(172.0)
        .frame(
            egui::Frame::new()
                .fill(theme::bg_panel())
                .stroke(Stroke::new(1.0_f32, theme::border_subtle()))
                .inner_margin(Margin::same(10)),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            sidebar_tab(ui, &mut state.tab, SettingsTab::General, "General");
            sidebar_tab(ui, &mut state.tab, SettingsTab::Output, "Output");
            sidebar_tab(ui, &mut state.tab, SettingsTab::Audio, "Audio");
            sidebar_tab(ui, &mut state.tab, SettingsTab::Video, "Video");
            sidebar_tab(ui, &mut state.tab, SettingsTab::Replay, "Replay Buffer");
            sidebar_tab(ui, &mut state.tab, SettingsTab::Hotkeys, "Hotkeys");
        });

    // Main scrollable settings body filling the rest of the OS window
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::bg_deep())
                .inner_margin(Margin::same(12)),
        )
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("settings-body-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| match state.tab {
                    SettingsTab::General => {
                        dirty |= show_general_tab(ctx, ui, config, &gpu_support.gpu_name);
                    }
                    SettingsTab::Output => {
                        dirty |= show_output_tab(ui, config, gpu_support);
                    }
                    SettingsTab::Audio => {
                        dirty |= show_audio_tab(ui, config, state);
                    }
                    SettingsTab::Video => {
                        dirty |= show_video_tab(ui, config, native_sizes);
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

    if close_requested {
        state.listening_hotkey = None;
    }

    (dirty, close_requested)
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
                theme::text_primary()
            }),
    )
    .fill(if selected {
        theme::selection_bg()
    } else {
        Color32::TRANSPARENT
    })
    .stroke(if selected {
        Stroke::new(1.0_f32, theme::accent())
    } else {
        Stroke::NONE
    })
    .corner_radius(CornerRadius::same(6))
    .min_size(Vec2::new(ui.available_width(), 30.0));

    if ui.add(btn).clicked() {
        *current = target;
    }
}

fn form_label(ui: &mut egui::Ui, text: &str, width: f32) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.set_min_width(width);
        ui.label(RichText::new(text).size(12.0).color(theme::text_primary()));
    });
}

fn show_general_tab(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    config: &mut AppConfig,
    gpu_name: &str,
) -> bool {
    let mut dirty = false;

    theme::card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("Appearance & Themes")
                .strong()
                .size(14.0)
                .color(theme::text_primary()),
        );
        ui.label(
            RichText::new("Choose a studio theme — applies instantaneously across the entire app.")
                .size(11.5)
                .color(theme::text_muted()),
        );
        ui.add_space(10.0);

        let card_w = ((ui.available_width() - 16.0) / 2.0).max(180.0);
        egui::Grid::new("theme-picker-grid")
            .num_columns(2)
            .spacing([10.0, 10.0])
            .show(ui, |ui| {
                for (i, kind) in ThemeKind::ALL.iter().copied().enumerate() {
                    let pal = theme::ThemePalette::for_kind(kind);
                    let selected = config.theme == kind;
                    let stroke = if selected {
                        Stroke::new(2.0_f32, pal.accent)
                    } else {
                        Stroke::new(1.0_f32, theme::border_subtle())
                    };

                    let resp = egui::Frame::new()
                        .fill(pal.bg_panel)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(card_w - 22.0);
                            ui.horizontal(|ui| {
                                // Mini live theme preview swatches (bg + card + accent)
                                let (r, _) = ui.allocate_exact_size(
                                    Vec2::new(34.0, 22.0),
                                    egui::Sense::hover(),
                                );
                                let p = ui.painter();
                                p.rect_filled(r, CornerRadius::same(4), pal.bg_deep);
                                p.rect_stroke(
                                    r,
                                    CornerRadius::same(4),
                                    Stroke::new(1.0_f32, pal.border_subtle),
                                    egui::StrokeKind::Inside,
                                );
                                p.circle_filled(
                                    egui::pos2(r.left() + 11.0, r.center().y),
                                    5.5,
                                    pal.accent,
                                );
                                p.circle_filled(
                                    egui::pos2(r.right() - 10.0, r.center().y),
                                    4.5,
                                    pal.selection_bg,
                                );

                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.label(
                                        RichText::new(kind.label())
                                            .strong()
                                            .size(12.0)
                                            .color(pal.text_primary),
                                    );
                                    if selected {
                                        ui.label(
                                            RichText::new("Active")
                                                .size(10.0)
                                                .color(pal.accent),
                                        );
                                    }
                                });
                            });
                        })
                        .response
                        .interact(egui::Sense::click());

                    if resp.clicked() && !selected {
                        config.theme = kind;
                        theme::apply_studio_theme(ctx, kind);
                        dirty = true;
                    }

                    if i % 2 == 1 {
                        ui.end_row();
                    }
                }
            });
    });

    ui.add_space(10.0);

    theme::card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("System & Studio Info")
                .strong()
                .size(13.5)
                .color(theme::text_primary()),
        );
        ui.add_space(6.0);
        egui::Grid::new("sys-info-grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                form_label(ui, "Detected GPU:", 140.0);
                ui.label(
                    RichText::new(if gpu_name.is_empty() {
                        "DirectX 12 Hardware GPU"
                    } else {
                        gpu_name
                    })
                    .strong()
                    .color(theme::accent()),
                );
                ui.end_row();

                form_label(ui, "Config Location:", 140.0);
                ui.label(
                    RichText::new(AppConfig::config_path().display().to_string())
                        .size(11.0)
                        .color(theme::text_muted()),
                );
                ui.end_row();
            });
    });

    dirty
}

fn show_output_tab(
    ui: &mut egui::Ui,
    config: &mut AppConfig,
    gpu_support: &GpuEncoderSupport,
) -> bool {
    let mut dirty = false;
    let label_w = 172.0;
    let field_w = (ui.available_width() - label_w - 44.0).clamp(220.0, 420.0);

    // Card 1: OBS-style Recording Settings
    theme::card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("Recording Settings")
                .strong()
                .size(14.0)
                .color(theme::text_primary()),
        );
        ui.add_space(8.0);

        egui::Grid::new("recording-settings-grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                form_label(ui, "Recording Path", label_w);
                ui.horizontal(|ui| {
                    dirty |= ui
                        .add(
                            egui::TextEdit::singleline(&mut config.output_dir)
                                .desired_width((field_w - 78.0).max(160.0)),
                        )
                        .changed();
                    if ui.button("Browse").clicked() {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            config.output_dir = dir.to_string_lossy().to_string();
                            dirty = true;
                        }
                    }
                });
                ui.end_row();

                form_label(ui, "Recording Format", label_w);
                egui::ComboBox::from_id_salt("out-container-fmt")
                    .width(field_w)
                    .selected_text(config.encoder.container.label())
                    .show_ui(ui, |ui| {
                        for c in ContainerFormat::ALL {
                            dirty |= ui
                                .selectable_value(&mut config.encoder.container, c, c.label())
                                .changed();
                        }
                    });
                ui.end_row();

                form_label(ui, "Video Encoder", label_w);
                let prev_encoder = config.encoder.encoder;
                let prev_preset = EncoderProfilePreset::detect_match(config);
                egui::ComboBox::from_id_salt("out-video-encoder")
                    .width(field_w)
                    .selected_text(config.encoder.encoder.label())
                    .show_ui(ui, |ui| {
                        if !gpu_support.hw_encoders.is_empty() {
                            let hdr_col = match gpu_support.vendor {
                                GpuVendor::Amd => theme::ACCENT_RED,
                                _ => theme::accent(),
                            };
                            ui.label(
                                RichText::new(gpu_support.vendor.section_title())
                                    .strong()
                                    .size(10.5)
                                    .color(hdr_col),
                            );
                            for &e in &gpu_support.hw_encoders {
                                dirty |= ui
                                    .selectable_value(&mut config.encoder.encoder, e, e.label())
                                    .changed();
                            }
                            ui.separator();
                        }
                        ui.label(
                            RichText::new("Software (CPU — Universal)")
                                .strong()
                                .size(10.5)
                                .color(theme::text_muted()),
                        );
                        for &e in &gpu_support.cpu_encoders {
                            dirty |= ui
                                .selectable_value(&mut config.encoder.encoder, e, e.label())
                                .changed();
                        }
                    });
                if config.encoder.encoder != prev_encoder {
                    if let Some(p) = prev_preset {
                        // Re-calibrate CQ & 10-bit cleanly when switching codecs on a prebuilt preset
                        p.apply(config);
                    } else {
                        let (lo, hi) = config.encoder.encoder.cq_range();
                        config.encoder.cq_level = config.encoder.cq_level.clamp(lo, hi);
                    }
                    dirty = true;
                }
                ui.end_row();

                form_label(ui, "Audio Encoder", label_w);
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("out-audio-codec")
                        .width((field_w - 120.0).max(160.0))
                        .selected_text(config.encoder.audio_codec.label())
                        .show_ui(ui, |ui| {
                            for c in AudioCodecKind::ALL {
                                dirty |= ui
                                    .selectable_value(&mut config.encoder.audio_codec, c, c.label())
                                    .changed();
                            }
                        });
                    dirty |= ui
                        .add(
                            egui::DragValue::new(&mut config.encoder.audio_bitrate_kbps)
                                .range(96..=320)
                                .speed(8)
                                .suffix(" kbps"),
                        )
                        .changed();
                });
                ui.end_row();

                form_label(ui, "Active Audio Tracks", label_w);
                ui.horizontal(|ui| {
                    let active = config.active_audio_tracks();
                    for t in 0..NUM_AUDIO_TRACKS {
                        let on = active.contains(&t);
                        let chip = egui::Frame::new()
                            .fill(if on { theme::selection_bg() } else { theme::bg_deep() })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if on { theme::accent() } else { theme::border_subtle() },
                            ))
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(7, 2));
                        chip.show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("{}", t + 1))
                                    .size(11.5)
                                    .strong()
                                    .color(if on { Color32::WHITE } else { theme::text_muted() }),
                            );
                        });
                    }
                    ui.label(
                        RichText::new("(routed via Audio Mixer [1–4])")
                            .size(10.5)
                            .color(theme::text_muted()),
                    );
                });
                ui.end_row();

                form_label(ui, "Rescale Output", label_w);
                ui.horizontal(|ui| {
                    dirty |= ui
                        .checkbox(&mut config.encoder.rescale_enabled, "")
                        .changed();
                    ui.add_enabled_ui(config.encoder.rescale_enabled, |ui| {
                        let res_label = format!(
                            "{}x{}",
                            config.encoder.rescale_width, config.encoder.rescale_height
                        );
                        egui::ComboBox::from_id_salt("out-rescale-preset")
                            .width(140.0)
                            .selected_text(res_label)
                            .show_ui(ui, |ui| {
                                for (w, h) in [(1280u32, 720u32), (1920, 1080), (2560, 1440), (3840, 2160)] {
                                    let is_cur = config.encoder.rescale_width == w
                                        && config.encoder.rescale_height == h;
                                    if ui.selectable_label(is_cur, format!("{}x{}", w, h)).clicked() {
                                        config.encoder.rescale_width = w;
                                        config.encoder.rescale_height = h;
                                        dirty = true;
                                    }
                                }
                            });
                    });
                });
                ui.end_row();

                form_label(ui, "Custom Muxer Settings", label_w);
                dirty |= ui
                    .add(
                        egui::TextEdit::singleline(&mut config.encoder.custom_muxer_args)
                            .hint_text("Optional extra FFmpeg muxer flags")
                            .desired_width(field_w),
                    )
                    .changed();
                ui.end_row();
            });
    });

    ui.add_space(10.0);

    // Card 2: OBS-style Encoder Settings with 1-click Prebuilt Presets
    theme::card_frame().show(ui, |ui| {
        let active_preset = EncoderProfilePreset::detect_match(config);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Encoder Settings — {}", config.encoder.encoder.short_label()))
                    .strong()
                    .size(14.0)
                    .color(theme::text_primary()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let badge_txt = active_preset.map(|p| p.label()).unwrap_or("Custom");
                egui::Frame::new()
                    .fill(if active_preset.is_some() {
                        theme::accent_tint(32)
                    } else {
                        theme::bg_deep()
                    })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if active_preset.is_some() {
                            theme::accent()
                        } else {
                            theme::border_subtle()
                        },
                    ))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(badge_txt)
                                .size(10.5)
                                .strong()
                                .color(if active_preset.is_some() {
                                    theme::accent()
                                } else {
                                    theme::text_muted()
                                }),
                        );
                    });
            });
        });

        ui.add_space(6.0);
        ui.label(
            RichText::new("Quick Presets")
                .size(11.5)
                .color(theme::text_muted()),
        );
        ui.add_space(3.0);

        let gap = 7.0;
        let card_w = ((ui.available_width() - gap * 3.0) / 4.0).max(110.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for preset in EncoderProfilePreset::ALL {
                let is_sel = active_preset == Some(preset);
                let is_rec = preset == EncoderProfilePreset::Optimized;
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(card_w, 46.0), egui::Sense::click());
                let hovered = resp.hovered();
                let fill = if is_sel {
                    theme::accent_tint(40)
                } else if hovered {
                    theme::palette().bg_hover
                } else {
                    theme::bg_deep()
                };
                let stroke = if is_sel {
                    Stroke::new(1.5_f32, theme::accent())
                } else if hovered {
                    Stroke::new(1.0_f32, theme::accent_tint(160))
                } else {
                    Stroke::new(1.0_f32, theme::border_subtle())
                };
                ui.painter().rect(
                    rect,
                    CornerRadius::same(6),
                    fill,
                    stroke,
                    egui::StrokeKind::Inside,
                );

                let inner = rect.shrink2(Vec2::new(8.0, 5.0));
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(preset.label())
                                    .strong()
                                    .size(12.0)
                                    .color(if is_sel {
                                        Color32::WHITE
                                    } else {
                                        theme::text_primary()
                                    }),
                            );
                            if is_rec {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new("BEST")
                                                .strong()
                                                .size(9.0)
                                                .color(theme::accent()),
                                        );
                                    },
                                );
                            }
                        });
                        ui.add(
                            egui::Label::new(
                                RichText::new(preset.subtitle())
                                    .size(10.0)
                                    .color(theme::text_muted()),
                            )
                            .truncate(),
                        );
                    },
                );

                let resp = resp
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(preset.profile_summary(config.encoder.encoder));
                if resp.clicked() {
                    preset.apply(config);
                    dirty = true;
                }
            }
        });

        ui.add_space(4.0);
        let summary = active_preset
            .map(|p| p.profile_summary(config.encoder.encoder))
            .unwrap_or("Custom encoder parameters — click any preset above to apply tuned defaults.");
        ui.label(RichText::new(summary).size(10.5).color(theme::text_muted()));
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        let enc_kind = config.encoder.encoder;
        egui::Grid::new("encoder-settings-grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                // Rate Control
                form_label(ui, "Rate Control", label_w);
                egui::ComboBox::from_id_salt("enc-rc-mode")
                    .width(field_w)
                    .selected_text(config.encoder.rate_control.label())
                    .show_ui(ui, |ui| {
                        for rc in RateControlMode::ALL {
                            dirty |= ui
                                .selectable_value(&mut config.encoder.rate_control, rc, rc.label())
                                .changed();
                        }
                    });
                ui.end_row();

                // Constant QP / CQ or Bitrate
                match config.encoder.rate_control {
                    RateControlMode::VbrCq | RateControlMode::ConstQp => {
                        let qp_lbl = if enc_kind.is_cpu() {
                            "CRF Quality"
                        } else if config.encoder.rate_control == RateControlMode::ConstQp {
                            "Constant QP"
                        } else {
                            "CQ Level"
                        };
                        form_label(ui, qp_lbl, label_w);
                        let (cq_lo, cq_hi) = enc_kind.cq_range();
                        ui.horizontal(|ui| {
                            dirty |= ui
                                .add(
                                    egui::DragValue::new(&mut config.encoder.cq_level)
                                        .range(cq_lo..=cq_hi)
                                        .speed(0.2),
                                )
                                .changed();
                            dirty |= ui
                                .add(
                                    egui::Slider::new(&mut config.encoder.cq_level, cq_lo..=cq_hi)
                                        .show_value(false),
                                )
                                .changed();
                            let scale_hint = if enc_kind.is_av1() {
                                "(AV1 14–63, lower = sharper)"
                            } else {
                                "(lower = sharper)"
                            };
                            ui.label(
                                RichText::new(scale_hint)
                                    .size(10.5)
                                    .color(theme::text_muted()),
                            );
                        });
                        ui.end_row();
                    }
                    RateControlMode::Cbr => {
                        form_label(ui, "Bitrate", label_w);
                        ui.horizontal(|ui| {
                            dirty |= ui
                                .add(
                                    egui::DragValue::new(&mut config.encoder.bitrate_kbps)
                                        .range(1000..=100000)
                                        .speed(250)
                                        .suffix(" kbps"),
                                )
                                .changed();
                            dirty |= ui
                                .add(
                                    egui::Slider::new(&mut config.encoder.bitrate_kbps, 2000..=80000)
                                        .show_value(false),
                                )
                                .changed();
                        });
                        ui.end_row();
                    }
                }

                // Keyframe Interval (shared with Replay GOP)
                form_label(ui, "Keyframe Interval (sec)", label_w);
                ui.horizontal(|ui| {
                    dirty |= ui
                        .add(
                            egui::DragValue::new(&mut config.replay.gop_secs)
                                .range(1..=5)
                                .suffix(" s"),
                        )
                        .changed();
                    ui.label(
                        RichText::new("(2 s recommended for Replay & seeking)")
                            .size(10.5)
                            .color(theme::text_muted()),
                    );
                });
                ui.end_row();

                // Vendor-specific Preset / Tuning / Multipass / Profile
                if enc_kind.is_nvenc() {
                    form_label(ui, "Preset", label_w);
                    egui::ComboBox::from_id_salt("enc-nvenc-preset")
                        .width(field_w)
                        .selected_text(config.encoder.nvenc_preset.label())
                        .show_ui(ui, |ui| {
                            for p in NvencPreset::ALL {
                                dirty |= ui
                                    .selectable_value(&mut config.encoder.nvenc_preset, p, p.label())
                                    .changed();
                            }
                        });
                    ui.end_row();

                    form_label(ui, "Tuning", label_w);
                    egui::ComboBox::from_id_salt("enc-nvenc-tune")
                        .width(field_w)
                        .selected_text(config.encoder.nvenc_tune.label())
                        .show_ui(ui, |ui| {
                            for t in NvencTune::ALL {
                                dirty |= ui
                                    .selectable_value(&mut config.encoder.nvenc_tune, t, t.label())
                                    .changed();
                            }
                        });
                    ui.end_row();

                    form_label(ui, "Multipass Mode", label_w);
                    egui::ComboBox::from_id_salt("enc-nvenc-mp")
                        .width(field_w)
                        .selected_text(config.encoder.multipass.label())
                        .show_ui(ui, |ui| {
                            for mp in MultipassMode::ALL {
                                dirty |= ui
                                    .selectable_value(&mut config.encoder.multipass, mp, mp.label())
                                    .changed();
                            }
                        });
                    ui.end_row();

                    if enc_kind.supports_10bit() {
                        form_label(ui, "Profile / Bit Depth", label_w);
                        dirty |= ui
                            .checkbox(&mut config.encoder.ten_bit, "main10 (10-bit High Bit Depth)")
                            .changed();
                        ui.end_row();
                    }

                    form_label(ui, "Look-ahead", label_w);
                    ui.horizontal(|ui| {
                        let mut la_on = config.encoder.rc_lookahead > 0;
                        if ui.checkbox(&mut la_on, "Enable").changed() {
                            config.encoder.rc_lookahead = if la_on { 16 } else { 0 };
                            dirty = true;
                        }
                        if la_on {
                            dirty |= ui
                                .add(
                                    egui::DragValue::new(&mut config.encoder.rc_lookahead)
                                        .range(1..=32)
                                        .suffix(" frames"),
                                )
                                .changed();
                        }
                    });
                    ui.end_row();

                    form_label(ui, "Adaptive Quantization", label_w);
                    dirty |= ui
                        .checkbox(&mut config.encoder.spatial_aq, "Spatial AQ (improves complex scenes in VBR/CBR)")
                        .changed();
                    ui.end_row();
                } else if enc_kind.is_amf() {
                    form_label(ui, "AMD Quality Preset", label_w);
                    egui::ComboBox::from_id_salt("enc-amf-qual")
                        .width(field_w)
                        .selected_text(config.encoder.amf_quality.label())
                        .show_ui(ui, |ui| {
                            for q in AmfQuality::ALL {
                                dirty |= ui
                                    .selectable_value(&mut config.encoder.amf_quality, q, q.label())
                                    .changed();
                            }
                        });
                    ui.end_row();
                } else {
                    form_label(ui, "Speed Preset", label_w);
                    egui::ComboBox::from_id_salt("enc-cpu-preset")
                        .width(field_w)
                        .selected_text(config.encoder.cpu_preset.label())
                        .show_ui(ui, |ui| {
                            for p in CpuPreset::ALL {
                                dirty |= ui
                                    .selectable_value(&mut config.encoder.cpu_preset, p, p.label())
                                    .changed();
                            }
                        });
                    ui.end_row();
                }

                // B-Frames (except SVT-AV1 and AMD HEVC)
                if !matches!(enc_kind, VideoEncoderKind::SvtAv1 | VideoEncoderKind::AmfHevc) {
                    form_label(ui, "Max B-Frames", label_w);
                    ui.horizontal(|ui| {
                        dirty |= ui
                            .add(egui::DragValue::new(&mut config.encoder.b_frames).range(0..=4))
                            .changed();
                        if enc_kind == VideoEncoderKind::NvencAv1 {
                            ui.label(
                                RichText::new("(zero-copy AV1 enforces 0 for zero-jitter IPPP order)")
                                    .size(10.5)
                                    .color(theme::text_muted()),
                            );
                        }
                    });
                    ui.end_row();
                }

                form_label(ui, "Custom Encoder Options", label_w);
                dirty |= ui
                    .add(
                        egui::TextEdit::singleline(&mut config.encoder.custom_encoder_args)
                            .hint_text("Optional extra FFmpeg flags (e.g. -aq-strength 8)")
                            .desired_width(field_w),
                    )
                    .changed();
                ui.end_row();
            });
    });

    dirty
}

fn show_audio_tab(
    ui: &mut egui::Ui,
    config: &mut AppConfig,
    state: &mut SettingsModalState,
) -> bool {
    let mut dirty = false;

    theme::card_frame().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Global Audio Devices")
                    .strong()
                    .size(14.0)
                    .color(theme::text_primary()),
            );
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

        let combo_w = (ui.available_width() - 172.0).max(240.0);

        egui::Grid::new("global-audio-grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                for slot in &GLOBAL_AUDIO_SLOTS {
                    form_label(ui, slot.label, 148.0);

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
                .color(theme::text_muted()),
        );
    });

    ui.add_space(10.0);

    theme::card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("Audio Track Labels")
                .strong()
                .size(13.5)
                .color(theme::text_primary()),
        );
        ui.add_space(6.0);

        egui::Grid::new("audio-enc-grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                for i in 0..NUM_AUDIO_TRACKS {
                    form_label(ui, &format!("Track {} Name", i + 1), 148.0);
                    dirty |= ui
                        .add(
                            egui::TextEdit::singleline(&mut config.audio_track_names[i])
                                .desired_width(280.0),
                        )
                        .changed();
                    ui.end_row();
                }
            });
    });

    dirty
}

fn show_video_tab(
    ui: &mut egui::Ui,
    config: &mut AppConfig,
    native_sizes: &std::collections::HashMap<String, (u32, u32)>,
) -> bool {
    let mut dirty = false;
    let prev_w = config.video.canvas_width;
    let prev_h = config.video.canvas_height;

    theme::card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("Canvas & Frame Rate")
                .strong()
                .size(14.0)
                .color(theme::text_primary()),
        );
        ui.label(
            RichText::new("Changing the recording resolution automatically resizes the preview and fits all sources to match.")
                .size(11.0)
                .color(theme::text_muted()),
        );
        ui.add_space(8.0);

        egui::Grid::new("video-grid")
            .num_columns(2)
            .spacing([14.0, 9.0])
            .show(ui, |ui| {
                form_label(ui, "Base (Canvas) Resolution", 168.0);
                ui.horizontal(|ui| {
                    for (lbl, w, h) in [
                        ("720p", 1280u32, 720u32),
                        ("1080p", 1920, 1080),
                        ("1440p", 2560, 1440),
                        ("4K", 3840, 2160),
                    ] {
                        let sel = config.video.canvas_width == w && config.video.canvas_height == h;
                        if ui.selectable_label(sel, lbl).clicked() {
                            config.video.canvas_width = w;
                            config.video.canvas_height = h;
                            dirty = true;
                        }
                    }
                });
                ui.end_row();

                form_label(ui, "Custom Dimensions", 168.0);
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

                form_label(ui, "Common FPS Values", 168.0);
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

                form_label(ui, "Live Preview", 168.0);
                dirty |= ui
                    .checkbox(
                        &mut config.video.preview_enabled,
                        "Enable live GPU preview canvas (uncheck for 0% preview GPU overhead)",
                    )
                    .changed();
                ui.end_row();

                form_label(ui, "Preview Overlays", 168.0);
                dirty |= ui
                    .checkbox(
                        &mut config.video.preview_overlays,
                        "Show REC / Replay / resolution badges on top of preview",
                    )
                    .changed();
                ui.end_row();
            });
    });

    if config.video.canvas_width != prev_w || config.video.canvas_height != prev_h {
        config.rescale_sources_for_canvas(prev_w, prev_h, native_sizes);
    }

    dirty
}

fn show_replay_tab(ui: &mut egui::Ui, config: &mut AppConfig) -> bool {
    let mut dirty = false;

    theme::card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("Zero-Disk In-Memory Replay Buffer")
                .strong()
                .size(14.0)
                .color(theme::text_primary()),
        );
        ui.label(
            RichText::new("Strict RAM-budget enforcement prevents capacity bloat — clips save straight to disk on hotkey.")
                .size(11.0)
                .color(theme::text_muted()),
        );
        ui.add_space(8.0);

        egui::Grid::new("replay-grid")
            .num_columns(2)
            .spacing([14.0, 9.0])
            .show(ui, |ui| {
                form_label(ui, "Maximum Replay Time", 168.0);
                dirty |= ui
                    .add(
                        egui::Slider::new(&mut config.replay.duration_secs, 5..=300)
                            .suffix(" sec"),
                    )
                    .changed();
                ui.end_row();

                form_label(ui, "Maximum Memory (RAM)", 168.0);
                ui.vertical(|ui| {
                    dirty |= ui
                        .add(
                            egui::Slider::new(&mut config.replay.max_memory_mb, 64..=4096)
                                .suffix(" MB"),
                        )
                        .changed();
                    let budget_mbps = config.replay_video_budget_kbps() as f32 / 1000.0;
                    ui.label(
                        RichText::new(format!(
                            "Fits full {}s up to {:.1} Mbps video (auto-capped in VBR-CQ)",
                            config.replay.duration_secs, budget_mbps
                        ))
                        .size(10.5)
                        .color(theme::text_muted()),
                    );
                });
                ui.end_row();

                form_label(ui, "Keyframe / GOP Interval", 168.0);
                dirty |= ui
                    .add(egui::Slider::new(&mut config.replay.gop_secs, 1..=5).suffix(" sec"))
                    .changed();
                ui.end_row();

                form_label(ui, "Automation", 168.0);
                ui.vertical(|ui| {
                    dirty |= ui
                        .checkbox(
                            &mut config.replay.auto_start,
                            "Auto-start Replay Buffer when StudioLite launches",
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

    theme::card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("Global Hotkeys")
                .strong()
                .size(14.0)
                .color(theme::text_primary()),
        );
        ui.label(
            RichText::new("Click any binding and press your desired key combo (Esc cancels, × clears).")
                .size(11.5)
                .color(theme::text_muted()),
        );
        ui.add_space(8.0);

        egui::Grid::new("hk-grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                dirty |= hotkey_binder_row(
                    ui,
                    0,
                    "Start / Stop Recording",
                    &mut config.hotkeys.toggle_recording,
                    listening,
                );
                dirty |= hotkey_binder_row(
                    ui,
                    1,
                    "Start / Stop Replay Buffer",
                    &mut config.hotkeys.toggle_replay_buffer,
                    listening,
                );
                dirty |= hotkey_binder_row(
                    ui,
                    2,
                    "Save Replay Clip",
                    &mut config.hotkeys.save_replay,
                    listening,
                );
                dirty |= hotkey_binder_row(
                    ui,
                    3,
                    "Toggle Mic Mute",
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
    form_label(ui, label, 168.0);
    ui.horizontal(|ui| {
        let btn_text = if is_listening {
            RichText::new("Press any key combo... (Esc)")
                .strong()
                .color(Color32::from_rgb(15, 15, 15))
        } else if binding.vk == 0 {
            RichText::new("Not Bound").color(theme::text_muted())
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
                theme::bg_deep()
            })
            .stroke(Stroke::new(
                1.0_f32,
                if is_listening {
                    theme::ACCENT_AMBER
                } else {
                    theme::border_subtle()
                },
            ))
            .min_size(Vec2::new(220.0, 26.0));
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
