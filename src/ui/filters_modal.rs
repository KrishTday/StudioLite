use crate::capture::enumerate::enumerate_monitors;
use crate::config::{AppConfig, ColorCorrectionFilter, SharpenFilter, SourceTransform};
use crate::state::SharedRuntime;
use crate::ui::theme;
use crate::ui::window_host::{HostNotifier, ProjectorTarget};
use egui::{Color32, RichText};

fn filter_slider(
    ui: &mut egui::Ui,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    label: &str,
    default_val: f32,
    decimals: usize,
    suffix: Option<&str>,
) -> bool {
    let mut slider = egui::Slider::new(value, range)
        .text(label)
        .fixed_decimals(decimals);
    if let Some(sfx) = suffix {
        slider = slider.suffix(sfx);
    }
    let resp = ui
        .add(slider)
        .on_hover_text("Drag to adjust live • Double-click to reset");
    if resp.double_clicked() {
        *value = default_val;
        true
    } else {
        resp.changed()
    }
}

/// Live GPU Filter & Transform Inspector rendered inside its own detachable native OS window.
/// Returns `(config_dirty, close_requested)`.
pub fn show_filters_panel(
    ctx: &egui::Context,
    config: &mut AppConfig,
    target_source_id: &mut Option<String>,
    runtime: &SharedRuntime,
    notifier: &HostNotifier,
) -> (bool, bool) {
    let Some(source_id) = target_source_id.clone() else {
        return (false, true);
    };

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        *target_source_id = None;
        return (false, true);
    }

    let mut dirty = false;
    let mut close_requested = false;
    let canvas_w = config.video.canvas_width;
    let canvas_h = config.video.canvas_height;
    let output_dir = config.output_dir.clone();

    egui::TopBottomPanel::bottom("filters-win-footer")
        .exact_height(40.0)
        .frame(
            egui::Frame::new()
                .fill(theme::bg_panel())
                .stroke(egui::Stroke::new(1.0_f32, theme::border_subtle()))
                .inner_margin(egui::Margin::symmetric(12, 6)),
        )
        .show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let done_btn = egui::Button::new(RichText::new("Done").strong().color(Color32::WHITE))
                    .fill(theme::selection_bg())
                    .min_size(egui::Vec2::new(76.0, 26.0));
                if ui.add(done_btn).clicked() {
                    close_requested = true;
                }
            });
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::bg_deep())
                .inner_margin(egui::Margin::same(12)),
        )
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("filters-body-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
            let Some(scene) = config.active_scene_mut() else {
                return;
            };
            let Some(src) = scene.sources.iter_mut().find(|s| s.id == source_id) else {
                ui.label("Selected source no longer exists in active scene.");
                return;
            };

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Live GPU filters — updates Projector live.")
                        .size(11.0)
                        .color(theme::text_muted()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("📷")
                        .on_hover_text("Save Preview Screenshot (with live filters)")
                        .clicked()
                    {
                        runtime.request_screenshot(output_dir.clone());
                    }
                    ui.menu_button("🖥 Projector", |ui| {
                        ui.set_min_width(210.0);
                        if ui.button("New window (live beside Filters)").clicked() {
                            notifier.open_projector(ProjectorTarget::Windowed);
                            ui.close_menu();
                        }
                        ui.separator();
                        for m in enumerate_monitors() {
                            let lbl = format!(
                                "{}: {}x{} @ {},{}",
                                m.friendly_name, m.width, m.height, m.x, m.y
                            );
                            if ui.button(lbl).clicked() {
                                notifier.open_projector(ProjectorTarget::Monitor {
                                    name: m.friendly_name,
                                    x: m.x,
                                    y: m.y,
                                    width: m.width,
                                    height: m.height,
                                });
                                ui.close_menu();
                            }
                        }
                    });
                });
            });
            ui.add_space(6.0);

            // --- 1. SHARPEN FILTER ---
            egui::Frame::new()
                .fill(theme::bg_card())
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .checkbox(
                                &mut src.filters.sharpen.enabled,
                                RichText::new("Sharpen (Contrast Adaptive)").strong(),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Reset").clicked() {
                                src.filters.sharpen = SharpenFilter {
                                    enabled: src.filters.sharpen.enabled,
                                    ..Default::default()
                                };
                                dirty = true;
                            }
                        });
                    });

                    ui.add_enabled_ui(src.filters.sharpen.enabled, |ui| {
                        dirty |= filter_slider(
                            ui,
                            &mut src.filters.sharpen.sharpness,
                            0.0..=1.0,
                            "Sharpness",
                            0.15,
                            2,
                            None,
                        );
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Presets:").size(11.0).color(theme::text_muted()));
                            for (lbl, val) in [("Subtle", 0.10), ("Crisp", 0.22), ("Strong", 0.45)] {
                                if ui.small_button(lbl).clicked() {
                                    src.filters.sharpen.sharpness = val;
                                    dirty = true;
                                }
                            }
                        });
                    });
                });

            ui.add_space(8.0);

            // --- 2. COLOR CORRECTION FILTER ---
            egui::Frame::new()
                .fill(theme::bg_card())
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .checkbox(
                                &mut src.filters.color_correction.enabled,
                                RichText::new("Color Correction").strong(),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Reset").clicked() {
                                src.filters.color_correction = ColorCorrectionFilter {
                                    enabled: src.filters.color_correction.enabled,
                                    ..Default::default()
                                };
                                dirty = true;
                            }
                        });
                    });

                    let cc = &mut src.filters.color_correction;
                    ui.add_enabled_ui(cc.enabled, |ui| {
                        dirty |= filter_slider(ui, &mut cc.gamma, -3.0..=3.0, "Gamma", 0.0, 2, None);
                        dirty |= filter_slider(ui, &mut cc.contrast, -2.0..=2.0, "Contrast", 0.0, 2, None);
                        dirty |= filter_slider(ui, &mut cc.brightness, -1.0..=1.0, "Brightness", 0.0, 2, None);
                        dirty |= filter_slider(ui, &mut cc.saturation, -1.0..=5.0, "Saturation", 0.0, 2, None);
                        dirty |= filter_slider(ui, &mut cc.hue_shift, -180.0..=180.0, "Hue Shift", 0.0, 0, Some("°"));
                        dirty |= filter_slider(ui, &mut cc.opacity, 0.0..=1.0, "Opacity", 1.0, 2, None);

                        ui.horizontal(|ui| {
                            ui.label("Color Multiply:");
                            let mut rgb = [
                                (cc.color_multiply[0] * 255.0) as u8,
                                (cc.color_multiply[1] * 255.0) as u8,
                                (cc.color_multiply[2] * 255.0) as u8,
                            ];
                            let mut c = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                            if ui.color_edit_button_srgba(&mut c).changed() {
                                rgb = [c.r(), c.g(), c.b()];
                                cc.color_multiply = [
                                    rgb[0] as f32 / 255.0,
                                    rgb[1] as f32 / 255.0,
                                    rgb[2] as f32 / 255.0,
                                ];
                                dirty = true;
                            }
                        });

                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Presets:").size(11.0).color(theme::text_muted()));
                            if ui.small_button("Vibrant").clicked() {
                                cc.gamma = 0.05;
                                cc.contrast = 0.08;
                                cc.brightness = 0.0;
                                cc.saturation = 0.25;
                                cc.hue_shift = 0.0;
                                dirty = true;
                            }
                            if ui.small_button("Cinematic").clicked() {
                                cc.gamma = -0.10;
                                cc.contrast = 0.16;
                                cc.brightness = -0.02;
                                cc.saturation = 0.10;
                                cc.hue_shift = 0.0;
                                dirty = true;
                            }
                            if ui.small_button("B&W").clicked() {
                                cc.saturation = -1.0;
                                dirty = true;
                            }
                        });
                    });
                });

            ui.add_space(8.0);

            // --- 3. CROP & TRANSFORM ---
            egui::Frame::new()
                .fill(theme::bg_card())
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Transform & Crop").strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Fit to Canvas").clicked() {
                                src.transform = SourceTransform::full_canvas(canvas_w, canvas_h);
                                dirty = true;
                            }
                        });
                    });

                    let t = &mut src.transform;
                    ui.horizontal(|ui| {
                        ui.label("X:");
                        dirty |= ui.add(egui::DragValue::new(&mut t.x).speed(2.0)).changed();
                        ui.label("Y:");
                        dirty |= ui.add(egui::DragValue::new(&mut t.y).speed(2.0)).changed();
                        ui.label("W:");
                        dirty |= ui
                            .add(egui::DragValue::new(&mut t.width).range(32.0..=7680.0).speed(2.0))
                            .changed();
                        ui.label("H:");
                        dirty |= ui
                            .add(egui::DragValue::new(&mut t.height).range(32.0..=4320.0).speed(2.0))
                            .changed();
                    });

                    dirty |= ui
                        .add(egui::Slider::new(&mut t.crop_left, 0.0..=0.45).text("Crop Left"))
                        .changed();
                    dirty |= ui
                        .add(egui::Slider::new(&mut t.crop_right, 0.0..=0.45).text("Crop Right"))
                        .changed();
                    dirty |= ui
                        .add(egui::Slider::new(&mut t.crop_top, 0.0..=0.45).text("Crop Top"))
                        .changed();
                    dirty |= ui
                        .add(egui::Slider::new(&mut t.crop_bottom, 0.0..=0.45).text("Crop Bottom"))
                        .changed();
                });
                });
        });

    if close_requested {
        *target_source_id = None;
    }

    (dirty, close_requested)
}
