use crate::capture::enumerate::{enumerate_monitors, MonitorInfo};
use crate::config::{AppConfig, SourceConfig, SourceTransform};
use crate::state::{SharedRuntime, TelemetrySnapshot};
use crate::ui::theme;
use crate::ui::window_host::{HostNotifier, ProjectorTarget};
use egui::{
    Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use std::sync::Arc;

#[derive(Default)]
pub struct PreviewState {
    dragging_mode: Option<DragMode>,
    cached_monitors: Vec<MonitorInfo>,
    cached_spec_key: (u32, u32, u32, bool, &'static str),
    cached_spec_galley: Option<Arc<egui::Galley>>,
    cached_rec_secs: u64,
    cached_rec_galley: Option<Arc<egui::Galley>>,
    cached_rep_key: (u32, u64),
    cached_rep_galley: Option<Arc<egui::Galley>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Move,
    ResizeBottomRight,
}

impl PreviewState {
    /// Renders the live GPU preview, handles direct manipulation and right-click context menu.
    /// Returns `(config_dirty, open_filters_for_source_id)`.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        config: &mut AppConfig,
        runtime: &Arc<SharedRuntime>,
        stats: &TelemetrySnapshot,
        selected_source_id: &mut Option<String>,
        notifier: &HostNotifier,
    ) -> (bool, Option<String>) {
        let mut config_dirty = false;
        let mut open_filters_for = None;

        let avail = ui.available_size();
        let canvas_w = config.video.canvas_width.max(1) as f32;
        let canvas_h = config.video.canvas_height.max(1) as f32;
        let aspect = canvas_w / canvas_h;

        let pad = 8.0;
        let inner_w = (avail.x - pad * 2.0).max(160.0);
        let inner_h = (avail.y - pad * 2.0).max(90.0);

        let (disp_w, disp_h) = if inner_w / inner_h > aspect {
            (inner_h * aspect, inner_h)
        } else {
            (inner_w, inner_w / aspect)
        };

        let (outer_rect, resp) = ui.allocate_exact_size(avail, Sense::click_and_drag());
        let painter = ui.painter_at(outer_rect);

        // Dark theater backdrop matching active theme
        painter.rect_filled(outer_rect, CornerRadius::same(8), theme::palette().extreme_bg);

        let viewport = Rect::from_center_size(outer_rect.center(), Vec2::new(disp_w, disp_h));
        let scale_x = viewport.width() / canvas_w;
        let scale_y = viewport.height() / canvas_h;

        // Render zero-copy native GPU texture directly from compositor (or sleek disabled-preview placeholder!)
        if !config.video.preview_enabled {
            painter.rect_filled(viewport, CornerRadius::ZERO, theme::bg_panel());
            painter.text(
                Pos2::new(viewport.center().x, viewport.center().y - 16.0),
                egui::Align2::CENTER_CENTER,
                "Preview Disabled  (Zero UI Preview GPU Overhead)",
                egui::FontId::proportional(14.5),
                theme::text_primary(),
            );
            painter.text(
                Pos2::new(viewport.center().x, viewport.center().y + 6.0),
                egui::Align2::CENTER_CENTER,
                "Right-click to re-enable • Recording & Replay Buffer run at full speed",
                egui::FontId::proportional(11.5),
                theme::text_muted(),
            );
            let btn_rect = Rect::from_center_size(
                Pos2::new(viewport.center().x, viewport.center().y + 38.0),
                Vec2::new(132.0, 28.0),
            );
            if ui
                .put(btn_rect, egui::Button::new("Enable Preview"))
                .clicked()
            {
                config.video.preview_enabled = true;
                config_dirty = true;
            }
        } else if let Some(tex_id) = *runtime.preview_texture_id.read() {
            painter.image(
                tex_id,
                viewport,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            painter.rect_filled(viewport, CornerRadius::ZERO, theme::bg_panel());
            painter.text(
                viewport.center(),
                egui::Align2::CENTER_CENTER,
                "Initializing GPU Live Preview...",
                egui::FontId::proportional(15.0),
                theme::text_muted(),
            );
        }

        // Crisp viewport frame border
        painter.rect_stroke(
            viewport,
            CornerRadius::ZERO,
            Stroke::new(
                1.5_f32,
                if stats.is_recording {
                    theme::ACCENT_RED
                } else if stats.is_replay_running {
                    theme::ACCENT_AMBER
                } else {
                    theme::border_subtle()
                },
            ),
            StrokeKind::Outside,
        );

        // Hit-test helper: topmost visible source containing pointer position
        let hit_test_source = |pos: Pos2, cfg: &AppConfig| -> Option<String> {
            let scene = cfg.active_scene()?;
            for src in &scene.sources {
                if !src.visible {
                    continue;
                }
                let r = source_viewport_rect(src, viewport, scale_x, scale_y);
                if r.contains(pos) {
                    return Some(src.id.clone());
                }
            }
            None
        };

        // Click or right-click to select source under cursor (and refresh monitor list once on right-click)
        if resp.secondary_clicked() {
            self.cached_monitors = enumerate_monitors();
        }
        if resp.clicked() || resp.secondary_clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                if let Some(hit_id) = hit_test_source(pos, config) {
                    *selected_source_id = Some(hit_id);
                } else if selected_source_id.is_none() {
                    *selected_source_id = config
                        .active_scene()
                        .and_then(|s| s.sources.first())
                        .map(|s| s.id.clone());
                }
            }
        }

        // Ctrl+F shortcut: OBS-style Fit to Screen for selected source
        if !ctx.wants_keyboard_input()
            && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::F))
        {
            if let Some(target_id) = selected_source_id.clone().or_else(|| {
                config
                    .active_scene()
                    .and_then(|s| s.sources.first())
                    .map(|s| s.id.clone())
            }) {
                let native = runtime.source_native_sizes.read().get(&target_id).copied();
                if let Some(scene) = config.active_scene_mut() {
                    if let Some(src) = scene.sources.iter_mut().find(|s| s.id == target_id) {
                        fit_source_to_screen(src, canvas_w, canvas_h, native);
                        config_dirty = true;
                    }
                }
            }
        }

        // Interactive source bounding box (drag to move, corner handle to resize)
        if config.video.preview_enabled {
        if let Some(sel_id) = selected_source_id.as_ref() {
            if let Some(scene) = config.active_scene_mut() {
                if let Some(src) = scene.sources.iter_mut().find(|s| &s.id == sel_id) {
                    let src_rect = source_viewport_rect(src, viewport, scale_x, scale_y);
                    let br_handle =
                        Rect::from_center_size(src_rect.right_bottom(), Vec2::splat(11.0));

                    let outline_col = if src.locked {
                        theme::text_muted()
                    } else {
                        theme::accent()
                    };
                    painter.rect_stroke(
                        src_rect,
                        CornerRadius::ZERO,
                        Stroke::new(1.5_f32, outline_col),
                        StrokeKind::Inside,
                    );

                    if !src.locked {
                        for corner in [
                            src_rect.left_top(),
                            src_rect.right_top(),
                            src_rect.left_bottom(),
                            src_rect.right_bottom(),
                        ] {
                            painter.rect_filled(
                                Rect::from_center_size(corner, Vec2::splat(7.0)),
                                CornerRadius::same(1),
                                theme::accent(),
                            );
                        }

                        if resp.drag_started_by(egui::PointerButton::Primary) {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                if br_handle.expand(6.0).contains(pos) {
                                    self.dragging_mode = Some(DragMode::ResizeBottomRight);
                                } else if src_rect.contains(pos) {
                                    self.dragging_mode = Some(DragMode::Move);
                                } else {
                                    self.dragging_mode = None;
                                }
                            }
                        }

                        if resp.dragged_by(egui::PointerButton::Primary) {
                            let delta = resp.drag_delta();
                            match self.dragging_mode {
                                Some(DragMode::Move) => {
                                    src.transform.x += delta.x / scale_x;
                                    src.transform.y += delta.y / scale_y;
                                    config_dirty = true;
                                }
                                Some(DragMode::ResizeBottomRight) => {
                                    src.transform.width =
                                        (src.transform.width + delta.x / scale_x).max(32.0);
                                    src.transform.height =
                                        (src.transform.height + delta.y / scale_y).max(32.0);
                                    config_dirty = true;
                                }
                                None => {}
                            }
                        }

                        if resp.drag_stopped() {
                            self.dragging_mode = None;
                        }
                    }
                }
            }
        }
        }

        // Right-click OBS-style Preview Projector, Screenshot, & Source Context Menu
        let monitors_snapshot = &self.cached_monitors;
        resp.context_menu(|ui| {
            ui.set_min_width(220.0);

            ui.menu_button("🖥  Open Preview Projector", |ui| {
                ui.set_min_width(230.0);
                for m in monitors_snapshot {
                    let lbl = format!("{}: {}x{} @ {},{}", m.friendly_name, m.width, m.height, m.x, m.y);
                    if ui.button(lbl).clicked() {
                        notifier.open_projector(ProjectorTarget::Monitor {
                            name: m.friendly_name.clone(),
                            x: m.x,
                            y: m.y,
                            width: m.width,
                            height: m.height,
                        });
                        ui.close_menu();
                    }
                }
                if !monitors_snapshot.is_empty() {
                    ui.separator();
                }
                if ui.button("New window").clicked() {
                    notifier.open_projector(ProjectorTarget::Windowed);
                    ui.close_menu();
                }
            });

            if ui.button("📷  Save Preview Screenshot").clicked() {
                runtime.request_screenshot(config.output_dir.clone());
                ui.close_menu();
            }

            let prev_lbl = if config.video.preview_enabled {
                "👁  Disable Preview  (Zero GPU UI)"
            } else {
                "👁  Enable Preview"
            };
            if ui.button(prev_lbl).clicked() {
                config.video.preview_enabled = !config.video.preview_enabled;
                config_dirty = true;
                ui.close_menu();
            }
            if ui
                .checkbox(&mut config.video.preview_overlays, "Show Preview Overlays")
                .changed()
            {
                config_dirty = true;
                ui.close_menu();
            }
            ui.separator();
            let menu_target_id = selected_source_id.clone().or_else(|| {
                config
                    .active_scene()
                    .and_then(|s| s.sources.first())
                    .map(|s| s.id.clone())
            });
            let Some(ref target_id) = menu_target_id else {
                ui.label(
                    RichText::new("No sources in active scene")
                        .size(12.0)
                        .color(theme::text_muted()),
                );
                return;
            };

            let native_size = runtime.source_native_sizes.read().get(target_id).copied();
            let Some(scene) = config.active_scene_mut() else {
                return;
            };
            let Some(src) = scene.sources.iter_mut().find(|s| &s.id == target_id) else {
                return;
            };

            ui.label(
                RichText::new(&src.name)
                    .strong()
                    .size(12.0)
                    .color(theme::accent()),
            );
            ui.separator();

            if ui.button("⛶  Fit to Screen   (Ctrl+F)").clicked() {
                fit_source_to_screen(src, canvas_w, canvas_h, native_size);
                config_dirty = true;
                ui.close_menu();
            }

            if ui.button("⛶  Stretch to Screen").clicked() {
                src.transform.x = 0.0;
                src.transform.y = 0.0;
                src.transform.width = canvas_w;
                src.transform.height = canvas_h;
                config_dirty = true;
                ui.close_menu();
            }

            if ui.button("⌖  Center to Screen").clicked() {
                src.transform.x = (canvas_w - src.transform.width) * 0.5;
                src.transform.y = (canvas_h - src.transform.height) * 0.5;
                config_dirty = true;
                ui.close_menu();
            }

            if ui.button("↺  Reset Transform & Crop").clicked() {
                src.transform = SourceTransform::full_canvas(canvas_w as u32, canvas_h as u32);
                fit_source_to_screen(src, canvas_w, canvas_h, native_size);
                config_dirty = true;
                ui.close_menu();
            }

            ui.separator();

            if ui.button("✨  Filters (Sharpen / Color)").clicked() {
                *selected_source_id = Some(src.id.clone());
                open_filters_for = Some(src.id.clone());
                ui.close_menu();
            }

            let lock_lbl = if src.locked {
                "🔓  Unlock Transform"
            } else {
                "🔒  Lock Transform"
            };
            if ui.button(lock_lbl).clicked() {
                src.locked = !src.locked;
                config_dirty = true;
                ui.close_menu();
            }

            let vis_lbl = if src.visible {
                "👁  Hide Source"
            } else {
                "👁  Show Source"
            };
            if ui.button(vis_lbl).clicked() {
                src.visible = !src.visible;
                config_dirty = true;
                ui.close_menu();
            }
        });

        // Optional floating HUD pills on top of viewport (off by default for a clean OBS-like canvas)
        if config.video.preview_overlays {
        let mut pill_x = viewport.left() + 10.0;
        let pill_y = viewport.top() + 10.0;

        if stats.is_recording {
            let elapsed = stats
                .recording_started_at
                .map(|t| t.elapsed().as_secs())
                .unwrap_or(0);
            if self.cached_rec_galley.is_none() || self.cached_rec_secs != elapsed {
                let txt = format!(
                    "REC  {:02}:{:02}:{:02}",
                    elapsed / 3600,
                    (elapsed % 3600) / 60,
                    elapsed % 60
                );
                self.cached_rec_galley = Some(painter.layout_no_wrap(
                    txt,
                    egui::FontId::proportional(12.0),
                    Color32::WHITE,
                ));
                self.cached_rec_secs = elapsed;
            }
            if let Some(ref galley) = self.cached_rec_galley {
                let dot_pad = 12.0;
                let pill_w = galley.size().x + 18.0 + dot_pad;
                let rect = Rect::from_min_size(Pos2::new(pill_x, pill_y), Vec2::new(pill_w, 22.0));
                painter.rect_filled(
                    rect,
                    CornerRadius::same(11),
                    Color32::from_rgba_unmultiplied(185, 28, 28, 225),
                );
                painter.circle_filled(
                    Pos2::new(rect.left() + 12.0, rect.center().y),
                    3.5,
                    Color32::WHITE,
                );
                painter.galley(
                    Pos2::new(rect.left() + 9.0 + dot_pad, rect.top() + 3.5),
                    galley.clone(),
                    Color32::WHITE,
                );
                pill_x += pill_w + 8.0;
            }
        }

        if stats.is_replay_running {
            let rep_key = (stats.replay_buffered_secs as u32, stats.replay_buffered_bytes >> 18);
            if self.cached_rep_galley.is_none() || self.cached_rep_key != rep_key {
                let txt = format!(
                    "↺ REPLAY  {:.0}s ({})",
                    stats.replay_buffered_secs,
                    theme::format_bytes(stats.replay_buffered_bytes)
                );
                self.cached_rep_galley = Some(painter.layout_no_wrap(
                    txt,
                    egui::FontId::proportional(12.0),
                    Color32::WHITE,
                ));
                self.cached_rep_key = rep_key;
            }
            if let Some(ref galley) = self.cached_rep_galley {
                draw_cached_hud_pill(
                    &painter,
                    Pos2::new(pill_x, pill_y),
                    galley,
                    Color32::from_rgba_unmultiplied(180, 100, 10, 225),
                    Color32::WHITE,
                );
            }
        }

        // Top-right video spec pill (cached galley — zero font shaping per frame!)
        let enc_short = config.encoder.encoder.short_label();
        let spec_key = (
            config.video.canvas_width,
            config.video.canvas_height,
            config.video.fps,
            config.encoder.ten_bit && config.encoder.encoder.supports_10bit(),
            enc_short,
        );
        if self.cached_spec_galley.is_none() || self.cached_spec_key != spec_key {
            let spec = format!(
                "{}x{}  •  {} FPS  •  {}{}",
                spec_key.0,
                spec_key.1,
                spec_key.2,
                spec_key.4,
                if spec_key.3 { " 10-bit" } else { "" }
            );
            self.cached_spec_galley = Some(painter.layout_no_wrap(
                spec,
                egui::FontId::proportional(11.5),
                Color32::from_rgb(210, 222, 240),
            ));
            self.cached_spec_key = spec_key;
        }
        if let Some(ref galley) = self.cached_spec_galley {
            let badge_w = galley.size().x + 16.0;
            let badge_rect = Rect::from_min_size(
                Pos2::new(viewport.right() - badge_w - 10.0, pill_y),
                Vec2::new(badge_w, 22.0),
            );
            painter.rect_filled(
                badge_rect,
                CornerRadius::same(11),
                Color32::from_rgba_unmultiplied(15, 19, 27, 200),
            );
            painter.galley(
                Pos2::new(badge_rect.left() + 8.0, badge_rect.top() + 4.0),
                galley.clone(),
                Color32::WHITE,
            );
        }
        }

        (config_dirty, open_filters_for)
    }
}

fn source_viewport_rect(
    src: &SourceConfig,
    viewport: Rect,
    scale_x: f32,
    scale_y: f32,
) -> Rect {
    let sx = viewport.left() + src.transform.x * scale_x;
    let sy = viewport.top() + src.transform.y * scale_y;
    let sw = src.transform.width * scale_x;
    let sh = src.transform.height * scale_y;
    Rect::from_min_size(Pos2::new(sx, sy), Vec2::new(sw, sh))
}

/// Scales the source to fit inside the canvas while preserving its native cropped aspect ratio
/// and centering it cleanly (matching OBS Studio's `Transform -> Fit to Screen`).
pub(crate) fn fit_source_to_screen(
    src: &mut SourceConfig,
    canvas_w: f32,
    canvas_h: f32,
    native_size: Option<(u32, u32)>,
) {
    let Some((nw, nh)) = native_size else {
        src.transform.x = 0.0;
        src.transform.y = 0.0;
        src.transform.width = canvas_w;
        src.transform.height = canvas_h;
        return;
    };

    if nw == 0 || nh == 0 {
        src.transform.x = 0.0;
        src.transform.y = 0.0;
        src.transform.width = canvas_w;
        src.transform.height = canvas_h;
        return;
    }

    let crop_w_frac = (1.0 - src.transform.crop_left - src.transform.crop_right).max(0.05);
    let crop_h_frac = (1.0 - src.transform.crop_top - src.transform.crop_bottom).max(0.05);
    let eff_w = (nw as f32) * crop_w_frac;
    let eff_h = (nh as f32) * crop_h_frac;

    let scale = (canvas_w / eff_w).min(canvas_h / eff_h);
    let new_w = eff_w * scale;
    let new_h = eff_h * scale;

    src.transform.width = new_w;
    src.transform.height = new_h;
    src.transform.x = (canvas_w - new_w) * 0.5;
    src.transform.y = (canvas_h - new_h) * 0.5;
}

fn draw_cached_hud_pill(
    painter: &egui::Painter,
    pos: Pos2,
    galley: &Arc<egui::Galley>,
    bg: Color32,
    fg: Color32,
) -> f32 {
    let w = galley.size().x + 16.0;
    let rect = Rect::from_min_size(pos, Vec2::new(w, 22.0));
    painter.rect_filled(rect, CornerRadius::same(11), bg);
    painter.galley(Pos2::new(rect.left() + 8.0, rect.top() + 3.5), galley.clone(), fg);
    w
}
