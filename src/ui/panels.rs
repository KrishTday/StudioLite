use crate::audio::devices::{
    enumerate_audio_devices, enumerate_running_processes, AudioDeviceInfo,
};
use crate::capture::enumerate::{enumerate_monitors, enumerate_windows, MonitorInfo, WindowInfo};
use crate::config::{
    AppConfig, AudioSourceConfig, AudioSourceKind, Scene, SourceConfig, SourceFilters, SourceKind,
    SourceTransform, NUM_AUDIO_TRACKS,
};
use crate::state::{AudioMeterLevel, SharedRuntime, TelemetrySnapshot};
use crate::ui::theme;
use egui::{Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use std::sync::Arc;
use uuid::Uuid;

pub struct EditSourceState {
    pub source_id: String,
    pub name: String,
    pub window_search: String,
    pub selected_window_idx: Option<usize>,
    pub selected_monitor_idx: usize,
    pub capture_cursor: bool,
    pub auto_rename_window: bool,
    pub image_path: String,
    pub color_rgba: [u8; 4],
}

pub struct PanelDialogs {
    pub show_add_source: bool,
    pub add_source_tab: AddSourceTab,
    pub cached_monitors: Vec<MonitorInfo>,
    pub cached_windows: Vec<WindowInfo>,
    pub selected_monitor_idx: usize,
    pub selected_window_idx: usize,
    pub window_search: String,
    pub capture_cursor: bool,
    pub color_rgba: [u8; 4],

    pub edit_source: Option<EditSourceState>,

    pub show_add_audio: bool,
    pub add_audio_tab: AddAudioTab,
    pub cached_render_devs: Vec<AudioDeviceInfo>,
    pub cached_capture_devs: Vec<AudioDeviceInfo>,
    pub cached_processes: Vec<String>,
    pub selected_audio_idx: usize,
    pub process_search: String,

    pub adding_scene_name: Option<String>,
    pub renaming_scene: Option<(String, String)>,

    pub just_opened_add_source: bool,
    pub just_opened_edit_source: bool,
    pub just_opened_add_audio: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AddSourceTab {
    Display,
    Window,
    Image,
    Color,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AddAudioTab {
    DesktopDevice,
    Microphone,
    AppProcess,
}

impl Default for PanelDialogs {
    fn default() -> Self {
        Self {
            show_add_source: false,
            add_source_tab: AddSourceTab::Display,
            cached_monitors: Vec::new(),
            cached_windows: Vec::new(),
            selected_monitor_idx: 0,
            selected_window_idx: 0,
            window_search: String::new(),
            capture_cursor: true,
            color_rgba: [24, 30, 44, 255],

            edit_source: None,

            show_add_audio: false,
            add_audio_tab: AddAudioTab::AppProcess,
            cached_render_devs: Vec::new(),
            cached_capture_devs: Vec::new(),
            cached_processes: Vec::new(),
            selected_audio_idx: 0,
            process_search: String::new(),

            adding_scene_name: None,
            renaming_scene: None,

            just_opened_add_source: false,
            just_opened_edit_source: false,
            just_opened_add_audio: false,
        }
    }
}

impl PanelDialogs {
    pub fn open_add_source(&mut self) {
        self.cached_monitors = enumerate_monitors();
        self.cached_windows = enumerate_windows();
        self.selected_monitor_idx = 0;
        self.selected_window_idx = 0;
        self.window_search.clear();
        self.show_add_source = true;
        self.just_opened_add_source = true;
    }

    pub fn open_edit_source(&mut self, src: &SourceConfig) {
        let mut selected_window_idx = None;
        let mut selected_monitor_idx = 0usize;
        let mut capture_cursor = true;
        let mut image_path = String::new();
        let mut color_rgba = [24, 30, 44, 255];

        match &src.kind {
            SourceKind::Window {
                title,
                process_name,
                capture_cursor: cur,
            } => {
                self.cached_windows = enumerate_windows();
                capture_cursor = *cur;
                selected_window_idx = self
                    .cached_windows
                    .iter()
                    .position(|w| {
                        w.process_name.eq_ignore_ascii_case(process_name)
                            && (w.title == *title || title.is_empty())
                    })
                    .or_else(|| {
                        self.cached_windows
                            .iter()
                            .position(|w| w.process_name.eq_ignore_ascii_case(process_name))
                    });
            }
            SourceKind::Display {
                device_name,
                capture_cursor: cur,
                ..
            } => {
                self.cached_monitors = enumerate_monitors();
                capture_cursor = *cur;
                selected_monitor_idx = self
                    .cached_monitors
                    .iter()
                    .position(|m| m.device_name == *device_name)
                    .unwrap_or(0);
            }
            SourceKind::Image { path } => {
                image_path = path.clone();
            }
            SourceKind::Color { rgba } => {
                color_rgba = *rgba;
            }
        }

        // Default auto-rename on if the source still uses the auto-generated `proc.exe (Title)` format
        let auto_rename_window = match &src.kind {
            SourceKind::Window { process_name, .. } => src.name.starts_with(process_name.as_str()),
            _ => false,
        };

        self.edit_source = Some(EditSourceState {
            source_id: src.id.clone(),
            name: src.name.clone(),
            window_search: String::new(),
            selected_window_idx,
            selected_monitor_idx,
            capture_cursor,
            auto_rename_window,
            image_path,
            color_rgba,
        });
        self.just_opened_edit_source = true;
    }

    pub fn open_add_audio(&mut self) {
        self.cached_render_devs = enumerate_audio_devices(true);
        self.cached_capture_devs = enumerate_audio_devices(false);
        self.cached_processes = enumerate_running_processes();
        self.selected_audio_idx = 0;
        self.process_search.clear();
        self.show_add_audio = true;
        self.just_opened_add_audio = true;
    }

    pub fn release_source_dialog_caches(&mut self) {
        if !self.show_add_source && self.edit_source.is_none() {
            self.cached_monitors.clear();
            self.cached_monitors.shrink_to_fit();
            self.cached_windows.clear();
            self.cached_windows.shrink_to_fit();
            self.window_search.clear();
            self.window_search.shrink_to_fit();
        }
    }

    pub fn release_audio_dialog_caches(&mut self) {
        if !self.show_add_audio {
            self.cached_render_devs.clear();
            self.cached_render_devs.shrink_to_fit();
            self.cached_capture_devs.clear();
            self.cached_capture_devs.shrink_to_fit();
            self.cached_processes.clear();
            self.cached_processes.shrink_to_fit();
            self.process_search.clear();
            self.process_search.shrink_to_fit();
        }
    }
}

/// Dock 1: Scenes list
pub fn show_scenes_dock(
    ui: &mut egui::Ui,
    config: &mut AppConfig,
    dialogs: &mut PanelDialogs,
    selected_source_id: &mut Option<String>,
) -> bool {
    let mut dirty = false;

    theme::dock_frame().show(ui, |ui| {
        ui.set_min_height(ui.available_height());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("SCENES")
                    .strong()
                    .size(11.5)
                    .color(theme::text_muted()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("+")
                    .on_hover_text("Add New Scene")
                    .clicked()
                {
                    dialogs.adding_scene_name =
                        Some(format!("Scene {}", config.scenes.len() + 1));
                }
                if config.scenes.len() > 1
                    && ui
                        .small_button("🗑")
                        .on_hover_text("Delete Active Scene")
                        .clicked()
                {
                    let active = config.active_scene_id.clone();
                    config.scenes.retain(|s| s.id != active);
                    if let Some(first) = config.scenes.first() {
                        config.active_scene_id = first.id.clone();
                    }
                    *selected_source_id = None;
                    dirty = true;
                }
            });
        });

        ui.separator();

        if let Some(ref mut new_name) = dialogs.adding_scene_name.clone() {
            let mut name_buf = new_name.clone();
            let mut commit = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut name_buf).desired_width(ui.available_width() - 52.0),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                if ui.small_button("OK").clicked() {
                    commit = true;
                }
                if ui.small_button("×").on_hover_text("Cancel").clicked() {
                    cancel = true;
                }
            });
            if commit {
                let trimmed = name_buf.trim();
                if !trimmed.is_empty() {
                    let id = Uuid::new_v4().to_string();
                    config.scenes.push(Scene {
                        id: id.clone(),
                        name: trimmed.to_string(),
                        sources: Vec::new(),
                    });
                    config.active_scene_id = id;
                    *selected_source_id = None;
                    dirty = true;
                }
                dialogs.adding_scene_name = None;
            } else if cancel {
                dialogs.adding_scene_name = None;
            } else {
                dialogs.adding_scene_name = Some(name_buf);
            }
        }

        if let Some((ren_id, mut ren_buf)) = dialogs.renaming_scene.clone() {
            let mut commit = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut ren_buf)
                        .desired_width((ui.available_width() - 52.0).max(60.0)),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                if ui.small_button("OK").clicked() {
                    commit = true;
                }
                if ui.small_button("×").on_hover_text("Cancel").clicked() {
                    cancel = true;
                }
            });
            if commit {
                let trimmed = ren_buf.trim();
                if !trimmed.is_empty() {
                    if let Some(scene) = config.scenes.iter_mut().find(|s| s.id == ren_id) {
                        scene.name = trimmed.to_string();
                        dirty = true;
                    }
                }
                dialogs.renaming_scene = None;
            } else if cancel {
                dialogs.renaming_scene = None;
            } else {
                dialogs.renaming_scene = Some((ren_id, ren_buf));
            }
        }

        egui::ScrollArea::vertical()
            .id_salt("scenes-scroll")
            .show(ui, |ui| {
                let mut switch_to = None;
                let mut rename_req: Option<(String, String)> = None;
                let mut dup_idx: Option<usize> = None;
                let mut move_up: Option<usize> = None;
                let mut move_down: Option<usize> = None;
                let mut delete_id: Option<String> = None;
                let scene_count = config.scenes.len();

                for (idx, scene) in config.scenes.iter().enumerate() {
                    let is_active = scene.id == config.active_scene_id;
                    let row_w = ui.available_width();
                    let (row_rect, resp) = ui.allocate_exact_size(
                        Vec2::new(row_w, 28.0),
                        Sense::click(),
                    );
                    let hovered = resp.hovered();
                    let fill = if is_active {
                        theme::accent_tint(38)
                    } else if hovered {
                        theme::palette().bg_hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    let stroke = if is_active {
                        Stroke::new(1.0_f32, theme::accent())
                    } else {
                        Stroke::NONE
                    };

                    let painter = ui.painter();
                    if fill != Color32::TRANSPARENT || stroke != Stroke::NONE {
                        painter.rect(
                            row_rect,
                            CornerRadius::same(5),
                            fill,
                            stroke,
                            egui::StrokeKind::Inside,
                        );
                    }

                    let text_rect = row_rect.shrink2(Vec2::new(9.0, 0.0));
                    ui.allocate_new_ui(
                        egui::UiBuilder::new()
                            .max_rect(text_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&scene.name).size(12.5).color(if is_active {
                                        Color32::WHITE
                                    } else {
                                        theme::text_primary()
                                    }),
                                )
                                .truncate()
                                .selectable(false),
                            );
                        },
                    );

                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);

                    if resp.double_clicked() {
                        rename_req = Some((scene.id.clone(), scene.name.clone()));
                    } else if resp.clicked() && !is_active {
                        switch_to = Some(scene.id.clone());
                    }

                    let scene_id = scene.id.as_str();
                    let scene_name = scene.name.as_str();
                    resp.context_menu(|ui| {
                        ui.set_min_width(165.0);
                        ui.label(
                            RichText::new(scene_name)
                                .strong()
                                .size(12.0)
                                .color(theme::accent()),
                        );
                        ui.separator();
                        if ui.button("Rename Scene").clicked() {
                            rename_req = Some((scene_id.to_string(), scene_name.to_string()));
                            ui.close_menu();
                        }
                        if ui.button("Duplicate Scene").clicked() {
                            dup_idx = Some(idx);
                            ui.close_menu();
                        }
                        if idx > 0 && ui.button("Move Up").clicked() {
                            move_up = Some(idx);
                            ui.close_menu();
                        }
                        if idx + 1 < scene_count && ui.button("Move Down").clicked() {
                            move_down = Some(idx);
                            ui.close_menu();
                        }
                        if scene_count > 1 {
                            ui.separator();
                            if ui
                                .button(RichText::new("🗑  Delete Scene").color(theme::ACCENT_RED))
                                .clicked()
                            {
                                delete_id = Some(scene_id.to_string());
                                ui.close_menu();
                            }
                        }
                    });
                }

                if let Some(req) = rename_req {
                    dialogs.adding_scene_name = None;
                    dialogs.renaming_scene = Some(req);
                }
                if let Some(i) = dup_idx {
                    let mut cloned = config.scenes[i].clone();
                    let new_id = Uuid::new_v4().to_string();
                    cloned.id = new_id.clone();
                    cloned.name = format!("{} (Copy)", cloned.name);
                    for src in &mut cloned.sources {
                        src.id = Uuid::new_v4().to_string();
                    }
                    let first_src = cloned.sources.first().map(|s| s.id.clone());
                    config.scenes.insert(i + 1, cloned);
                    config.active_scene_id = new_id;
                    *selected_source_id = first_src;
                    dirty = true;
                } else if let Some(i) = move_up {
                    config.scenes.swap(i, i - 1);
                    dirty = true;
                } else if let Some(i) = move_down {
                    config.scenes.swap(i, i + 1);
                    dirty = true;
                } else if let Some(del_id) = delete_id {
                    if config.scenes.len() > 1 {
                        config.scenes.retain(|s| s.id != del_id);
                        if config.active_scene_id == del_id {
                            if let Some(first) = config.scenes.first() {
                                config.active_scene_id = first.id.clone();
                                *selected_source_id =
                                    first.sources.first().map(|s| s.id.clone());
                            }
                        }
                        dirty = true;
                    }
                } else if let Some(id) = switch_to {
                    config.active_scene_id = id;
                    *selected_source_id = config
                        .active_scene()
                        .and_then(|s| s.sources.first())
                        .map(|s| s.id.clone());
                    dirty = true;
                }
            });
    });

    dirty
}

/// Dock 2: Sources list for active scene
pub fn show_sources_dock(
    ui: &mut egui::Ui,
    config: &mut AppConfig,
    runtime: &Arc<SharedRuntime>,
    dialogs: &mut PanelDialogs,
    selected_source_id: &mut Option<String>,
) -> (bool, Option<String>) {
    let mut dirty = false;
    let mut open_filters_for = None;
    let canvas_w = config.video.canvas_width;
    let canvas_h = config.video.canvas_height;
    let canvas_wf = canvas_w.max(1) as f32;
    let canvas_hf = canvas_h.max(1) as f32;

    theme::dock_frame().show(ui, |ui| {
        ui.set_min_height(ui.available_height());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("SOURCES")
                    .strong()
                    .size(11.5)
                    .color(theme::text_muted()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("+ Add")
                    .on_hover_text("Add Display, Window, Image, or Color Source")
                    .clicked()
                {
                    dialogs.open_add_source();
                }
                if let Some(sel) = selected_source_id.as_deref() {
                    if ui
                        .small_button("⚙ Edit")
                        .on_hover_text("Edit Selected Source Properties (change window/monitor/cursor)")
                        .clicked()
                    {
                        if let Some(src) = config
                            .active_scene()
                            .and_then(|s| s.sources.iter().find(|x| x.id == sel))
                            .cloned()
                        {
                            dialogs.open_edit_source(&src);
                        }
                    }
                    if ui
                        .small_button("Fit")
                        .on_hover_text("Fit Selected Source to Canvas (Ctrl+F)")
                        .clicked()
                    {
                        let native = runtime.source_native_sizes.read().get(sel).copied();
                        if let Some(scene) = config.active_scene_mut() {
                            if let Some(src) = scene.sources.iter_mut().find(|s| s.id == sel) {
                                crate::ui::preview::fit_source_to_screen(
                                    src, canvas_wf, canvas_hf, native,
                                );
                                dirty = true;
                            }
                        }
                    }
                }
            });
        });

        ui.separator();

        let mut move_up: Option<usize> = None;
        let mut move_down: Option<usize> = None;
        let mut delete_idx: Option<usize> = None;
        let mut edit_source_req: Option<SourceConfig> = None;

        egui::ScrollArea::vertical()
            .id_salt("sources-scroll")
            .show(ui, |ui| {
                if let Some(scene) = config.active_scene_mut() {
                    let len = scene.sources.len();
                    if len == 0 {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("No sources yet. Click '+ Add' to capture a Display or Window.")
                                .size(11.5)
                                .color(theme::text_muted()),
                        );
                    }
                    for (idx, src) in scene.sources.iter_mut().enumerate() {
                        let is_selected = selected_source_id.as_deref() == Some(src.id.as_str());
                        let has_fx =
                            src.filters.sharpen.enabled || src.filters.color_correction.enabled;

                        let fill = if is_selected {
                            theme::accent_tint(34)
                        } else {
                            Color32::TRANSPARENT
                        };
                        let stroke = if is_selected {
                            Stroke::new(1.0_f32, theme::accent())
                        } else {
                            Stroke::NONE
                        };

                        // IMPORTANT: Never call `.interact(Sense::click())` on the outer Frame
                        // response when buttons live inside it — that covers and steals clicks &
                        // hover tooltips from every button! Instead, lay out the right-hand
                        // buttons unobstructed and make the left icon+name region clickable &
                        // right-clickable.
                        egui::Frame::new()
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(5))
                            .inner_margin(egui::Margin::symmetric(6, 4))
                            .show(ui, |ui| {
                                let row_w = ui.available_width();
                                ui.allocate_ui_with_layout(
                                    Vec2::new(row_w, 22.0),
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("×")
                                            .on_hover_text("Remove Source")
                                            .clicked()
                                        {
                                            delete_idx = Some(idx);
                                        }
                                        if idx + 1 < len
                                            && arrow_small_button(ui, false, "Move Down")
                                        {
                                            move_down = Some(idx);
                                        }
                                        if idx > 0 && arrow_small_button(ui, true, "Move Up") {
                                            move_up = Some(idx);
                                        }

                                        // Filter button with automatic high-contrast text across all themes
                                        let fx_bg = if has_fx {
                                            theme::accent_secondary()
                                        } else {
                                            theme::bg_card()
                                        };
                                        let fx_btn = egui::Button::new(
                                            RichText::new("FX").strong().size(10.5).color(
                                                if has_fx {
                                                    theme::contrast_text(fx_bg)
                                                } else {
                                                    theme::text_muted()
                                                },
                                            ),
                                        )
                                        .fill(fx_bg);
                                        if ui
                                            .add(fx_btn)
                                            .on_hover_text(
                                                "Filters (Sharpen, Color Correction, Crop)",
                                            )
                                            .clicked()
                                        {
                                            *selected_source_id = Some(src.id.clone());
                                            open_filters_for = Some(src.id.clone());
                                        }

                                        let lock_lbl = if src.locked { "🔒" } else { "🔓" };
                                        let lock_tip = if src.locked {
                                            "Unlock Transform"
                                        } else {
                                            "Lock Transform"
                                        };
                                        if ui
                                            .small_button(lock_lbl)
                                            .on_hover_text(lock_tip)
                                            .clicked()
                                        {
                                            src.locked = !src.locked;
                                            dirty = true;
                                        }

                                        let vis_lbl = if src.visible { "👁" } else { "—" };
                                        let vis_tip = if src.visible {
                                            "Hide Source"
                                        } else {
                                            "Show Source"
                                        };
                                        if ui
                                            .small_button(vis_lbl)
                                            .on_hover_text(vis_tip)
                                            .clicked()
                                        {
                                            src.visible = !src.visible;
                                            dirty = true;
                                        }

                                        // Remaining left space: icon + source name (click selects,
                                        // double-click edits Properties, right-click opens context menu!)
                                        let label_w = ui.available_width().max(40.0);
                                        let label_resp = ui
                                            .allocate_ui_with_layout(
                                                Vec2::new(label_w, 20.0),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    let icon_color = if is_selected {
                                                        Color32::WHITE
                                                    } else if src.visible {
                                                        theme::text_primary()
                                                    } else {
                                                        theme::text_muted()
                                                    };
                                                    match src.kind {
                                                        SourceKind::Display { .. } => {
                                                            ui.label(
                                                                RichText::new("🖥").color(icon_color),
                                                            );
                                                        }
                                                        SourceKind::Window { .. } => {
                                                            // Crisp vector window glyph (avoids missing-glyph tofu boxes!)
                                                            let (r, _) = ui.allocate_exact_size(
                                                                Vec2::new(13.0, 11.0),
                                                                Sense::hover(),
                                                            );
                                                            let p = ui.painter();
                                                            p.rect_stroke(
                                                                r,
                                                                CornerRadius::same(2),
                                                                Stroke::new(1.2_f32, icon_color),
                                                                egui::StrokeKind::Inside,
                                                            );
                                                            let bar = Rect::from_min_max(
                                                                r.min,
                                                                Pos2::new(r.max.x, r.min.y + 3.2),
                                                            );
                                                            p.rect_filled(
                                                                bar,
                                                                CornerRadius::same(1),
                                                                icon_color,
                                                            );
                                                        }
                                                        SourceKind::Image { .. } => {
                                                            ui.label(
                                                                RichText::new("🖼").color(icon_color),
                                                            );
                                                        }
                                                        SourceKind::Color { rgba } => {
                                                            let (r, _) = ui.allocate_exact_size(
                                                                Vec2::new(11.0, 11.0),
                                                                Sense::hover(),
                                                            );
                                                            ui.painter().rect_filled(
                                                                r,
                                                                CornerRadius::same(2),
                                                                Color32::from_rgba_unmultiplied(
                                                                    rgba[0], rgba[1], rgba[2], 255,
                                                                ),
                                                            );
                                                        }
                                                    }

                                                    let name_color = if is_selected {
                                                        if src.visible {
                                                            Color32::WHITE
                                                        } else {
                                                            Color32::from_rgb(205, 228, 245)
                                                        }
                                                    } else if src.visible {
                                                        theme::text_primary()
                                                    } else {
                                                        theme::text_muted()
                                                    };
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&src.name)
                                                                .color(name_color),
                                                        )
                                                        .truncate()
                                                        .selectable(false),
                                                    );
                                                },
                                            )
                                            .response
                                            .interact(Sense::click())
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .on_hover_text(
                                                "Click to select • Double-click to edit Properties • Right-click for menu",
                                            );

                                        if label_resp.double_clicked() {
                                            *selected_source_id = Some(src.id.clone());
                                            edit_source_req = Some(src.clone());
                                        } else if label_resp.clicked()
                                            || label_resp.secondary_clicked()
                                        {
                                            *selected_source_id = Some(src.id.clone());
                                        }

                                        label_resp.context_menu(|ui| {
                                            ui.set_min_width(215.0);
                                            ui.label(
                                                RichText::new(&src.name)
                                                    .strong()
                                                    .size(12.0)
                                                    .color(theme::accent()),
                                            );
                                            ui.separator();

                                            if ui
                                                .button("⚙  Properties (Edit Source)")
                                                .clicked()
                                            {
                                                *selected_source_id = Some(src.id.clone());
                                                edit_source_req = Some(src.clone());
                                                ui.close_menu();
                                            }

                                            if ui.button("✨  Filters (Sharpen / Color)").clicked()
                                            {
                                                *selected_source_id = Some(src.id.clone());
                                                open_filters_for = Some(src.id.clone());
                                                ui.close_menu();
                                            }

                                            ui.menu_button("⛶  Transform", |ui| {
                                                let native = runtime
                                                    .source_native_sizes
                                                    .read()
                                                    .get(&src.id)
                                                    .copied();
                                                if ui.button("Fit to Screen (Ctrl+F)").clicked() {
                                                    crate::ui::preview::fit_source_to_screen(
                                                        src, canvas_wf, canvas_hf, native,
                                                    );
                                                    dirty = true;
                                                    ui.close_menu();
                                                }
                                                if ui.button("Stretch to Screen").clicked() {
                                                    src.transform.x = 0.0;
                                                    src.transform.y = 0.0;
                                                    src.transform.width = canvas_wf;
                                                    src.transform.height = canvas_hf;
                                                    dirty = true;
                                                    ui.close_menu();
                                                }
                                                if ui.button("Center to Screen").clicked() {
                                                    src.transform.x =
                                                        (canvas_wf - src.transform.width) * 0.5;
                                                    src.transform.y =
                                                        (canvas_hf - src.transform.height) * 0.5;
                                                    dirty = true;
                                                    ui.close_menu();
                                                }
                                                if ui.button("Reset Transform & Crop").clicked() {
                                                    src.transform = SourceTransform::full_canvas(
                                                        canvas_w, canvas_h,
                                                    );
                                                    crate::ui::preview::fit_source_to_screen(
                                                        src, canvas_wf, canvas_hf, native,
                                                    );
                                                    dirty = true;
                                                    ui.close_menu();
                                                }
                                            });

                                            ui.separator();

                                            let vis_txt = if src.visible {
                                                "👁  Hide Source"
                                            } else {
                                                "👁  Show Source"
                                            };
                                            if ui.button(vis_txt).clicked() {
                                                src.visible = !src.visible;
                                                dirty = true;
                                                ui.close_menu();
                                            }

                                            let lock_txt = if src.locked {
                                                "🔓  Unlock Transform"
                                            } else {
                                                "🔒  Lock Transform"
                                            };
                                            if ui.button(lock_txt).clicked() {
                                                src.locked = !src.locked;
                                                dirty = true;
                                                ui.close_menu();
                                            }

                                            if idx > 0 && ui.button("Move Up").clicked() {
                                                move_up = Some(idx);
                                                ui.close_menu();
                                            }
                                            if idx + 1 < len
                                                && ui.button("Move Down").clicked()
                                            {
                                                move_down = Some(idx);
                                                ui.close_menu();
                                            }

                                            ui.separator();
                                            if ui
                                                .button(
                                                    RichText::new("×  Remove Source")
                                                        .color(theme::ACCENT_RED),
                                                )
                                                .clicked()
                                            {
                                                delete_idx = Some(idx);
                                                ui.close_menu();
                                            }
                                        });
                                    },
                                );
                            });
                    }

                    if let Some(src) = edit_source_req {
                        dialogs.open_edit_source(&src);
                    }
                    if let Some(i) = move_up {
                        scene.sources.swap(i, i - 1);
                        dirty = true;
                    } else if let Some(i) = move_down {
                        scene.sources.swap(i, i + 1);
                        dirty = true;
                    } else if let Some(i) = delete_idx {
                        let removed = scene.sources.remove(i);
                        if selected_source_id.as_deref() == Some(removed.id.as_str()) {
                            *selected_source_id = scene.sources.first().map(|s| s.id.clone());
                        }
                        dirty = true;
                    }
                }
            });
    });

    (dirty, open_filters_for)
}

/// Dock 3: Multi-Track Audio Mixer with live stereo VU meters & [1][2][3][4] track pills.
/// Returns `(config_dirty, open_global_audio_settings)`.
pub fn show_audio_mixer_dock(
    ui: &mut egui::Ui,
    config: &mut AppConfig,
    runtime: &Arc<SharedRuntime>,
    dialogs: &mut PanelDialogs,
) -> (bool, bool) {
    let mut dirty = false;
    let mut open_audio_settings = false;
    let meters = runtime.audio_meters.read();
    let track_names = &config.audio_track_names;

    theme::dock_frame().show(ui, |ui| {
        ui.set_min_height(ui.available_height());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("MULTI-TRACK AUDIO MIXER")
                    .strong()
                    .size(11.5)
                    .color(theme::text_muted()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("+ Add App")
                    .on_hover_text("Add Per-App Process Audio or Extra Audio Device")
                    .clicked()
                {
                    dialogs.open_add_audio();
                }
                if ui
                    .small_button("⚙ Devices")
                    .on_hover_text("Configure Global Audio Devices (Desktop Audio 1–2, Mic/Aux 1–4)")
                    .clicked()
                {
                    open_audio_settings = true;
                }
            });
        });

        ui.separator();

        let mut remove_idx: Option<usize> = None;

        egui::ScrollArea::vertical()
            .id_salt("audio-mixer-scroll")
            .show(ui, |ui| {
                if config.audio_sources.is_empty() {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("All audio devices disabled. Click '⚙ Devices' to select Desktop Audio or Microphone.")
                            .size(11.5)
                            .color(theme::text_muted()),
                    );
                }
                for (idx, src) in config.audio_sources.iter_mut().enumerate() {
                    let meter = meters.get(&src.id).copied().unwrap_or_default();
                    let device_subtitle: &str = match &src.kind {
                        AudioSourceKind::DesktopLoopback { device_name, .. } => device_name.as_str(),
                        AudioSourceKind::Microphone { device_name, .. } => device_name.as_str(),
                        AudioSourceKind::ProcessLoopback { process_name } => process_name.as_str(),
                    };

                    egui::Frame::new()
                        .fill(theme::bg_card())
                        .stroke(Stroke::new(1.0_f32, theme::border_subtle()))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            // Top row: Name + Track pills [1][2][3][4] + Gate + Mute + Remove
                            ui.horizontal(|ui| {
                                let icon = match src.kind {
                                    AudioSourceKind::DesktopLoopback { .. } => "🔊",
                                    AudioSourceKind::Microphone { .. } => "♪",
                                    AudioSourceKind::ProcessLoopback { .. } => "🎮",
                                };
                                let dot_col = if meter.active && !src.muted {
                                    theme::ACCENT_GREEN
                                } else {
                                    theme::text_muted()
                                };
                                let (dot_rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                ui.painter().circle_filled(dot_rect.center(), 3.2, dot_col);
                                ui.label(icon);
                                ui.add(
                                    egui::Label::new(RichText::new(&src.name).strong().size(12.0))
                                        .truncate(),
                                )
                                .on_hover_ui(|ui| {
                                    ui.label(format!("Device: {}", device_subtitle));
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("×")
                                            .on_hover_text("Disable / Remove Audio Device")
                                            .clicked()
                                        {
                                            remove_idx = Some(idx);
                                        }

                                        let mute_btn = egui::Button::new(
                                            RichText::new(if src.muted { "MUTED" } else { "ON" })
                                                .size(10.0)
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(if src.muted {
                                            theme::ACCENT_RED
                                        } else {
                                            theme::palette().widget_fill
                                        });
                                        if ui.add(mute_btn).clicked() {
                                            src.muted = !src.muted;
                                            dirty = true;
                                        }

                                        // Noise Gate quick toggle
                                        let gate_btn = egui::Button::new(
                                            RichText::new("Gate").size(10.0).color(
                                                if src.noise_gate_enabled {
                                                    Color32::WHITE
                                                } else {
                                                    theme::text_muted()
                                                },
                                            ),
                                        )
                                        .fill(if src.noise_gate_enabled {
                                            theme::accent_secondary()
                                        } else {
                                            theme::bg_panel()
                                        });
                                        let gate_thresh = src.noise_gate_threshold_db;
                                        if ui
                                            .add(gate_btn)
                                            .on_hover_ui(|ui| {
                                                ui.label(format!(
                                                    "Noise Gate ({:.0} dB threshold)",
                                                    gate_thresh
                                                ));
                                            })
                                            .clicked()
                                        {
                                            src.noise_gate_enabled = !src.noise_gate_enabled;
                                            dirty = true;
                                        }

                                        // Track routing pills [4] [3] [2] [1] (right-to-left)
                                        const TRACK_NUMS: [&str; NUM_AUDIO_TRACKS] =
                                            ["1", "2", "3", "4"];
                                        for t in (0..NUM_AUDIO_TRACKS).rev() {
                                            let on = src.tracks[t];
                                            let pill_bg = if on {
                                                theme::accent()
                                            } else {
                                                theme::bg_panel()
                                            };
                                            let pill = egui::Button::new(
                                                RichText::new(TRACK_NUMS[t])
                                                    .size(10.0)
                                                    .strong()
                                                    .color(if on {
                                                        theme::contrast_text(pill_bg)
                                                    } else {
                                                        theme::text_muted()
                                                    }),
                                            )
                                            .fill(pill_bg)
                                            .min_size(Vec2::new(18.0, 18.0));

                                            let track_name = track_names[t].as_str();
                                            if ui
                                                .add(pill)
                                                .on_hover_ui(|ui| {
                                                    ui.label(format!("Route to {}", track_name));
                                                })
                                                .clicked()
                                            {
                                                src.tracks[t] = !src.tracks[t];
                                                dirty = true;
                                            }
                                        }
                                    },
                                );
                            });

                            // Subtle active device subtitle (shows exact hardware device like OBS)
                            ui.add(
                                egui::Label::new(
                                    RichText::new(device_subtitle)
                                        .size(10.0)
                                        .color(theme::text_muted()),
                                )
                                .truncate(),
                            );

                            // Animated stereo VU meter bar
                            draw_stereo_vu_meter(ui, &meter, src.muted);

                            // Volume fader in dB
                            ui.horizontal(|ui| {
                                let slider_w = (ui.available_width() - 62.0).max(80.0);
                                ui.spacing_mut().slider_width = slider_w;
                                let slider_resp = ui
                                    .add(
                                        egui::Slider::new(&mut src.volume_db, -60.0..=12.0)
                                            .show_value(false),
                                    )
                                    .on_hover_text("Drag to adjust gain • Double-click to reset to 0.0 dB");
                                if slider_resp.double_clicked() {
                                    src.volume_db = 0.0;
                                    dirty = true;
                                } else if slider_resp.changed() {
                                    dirty = true;
                                }
                                // Zero-allocation stack-formatted dB readout
                                let mut stack_buf = [0u8; 20];
                                let db_str: &str = if src.muted || src.volume_db <= -59.5 {
                                    "-∞ dB"
                                } else if src.volume_db.abs() < 0.05 {
                                    "+0.0 dB"
                                } else {
                                    use std::io::Write;
                                    let mut cur = std::io::Cursor::new(&mut stack_buf[..]);
                                    let _ = write!(cur, "{:+.1} dB", src.volume_db);
                                    let len = cur.position() as usize;
                                    std::str::from_utf8(&stack_buf[..len]).unwrap_or("+0.0 dB")
                                };
                                ui.label(
                                    RichText::new(db_str)
                                        .monospace()
                                        .size(11.0)
                                        .color(theme::text_muted()),
                                );
                            });
                        });
                    ui.add_space(4.0);
                }

                if let Some(i) = remove_idx {
                    config.audio_sources.remove(i);
                    dirty = true;
                }
            });
    });

    (dirty, open_audio_settings)
}

fn draw_stereo_vu_meter(ui: &mut egui::Ui, meter: &AudioMeterLevel, muted: bool) {
    let desired = Vec2::new(ui.available_width(), 14.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter();

    painter.rect_filled(rect, CornerRadius::same(3), theme::palette().extreme_bg);

    let bar_h = 5.0;
    let l_rect = Rect::from_min_size(Pos2::new(rect.left() + 1.0, rect.top() + 1.5), Vec2::new(rect.width() - 2.0, bar_h));
    let r_rect = Rect::from_min_size(Pos2::new(rect.left() + 1.0, rect.top() + 7.5), Vec2::new(rect.width() - 2.0, bar_h));

    if !muted {
        draw_single_vu_channel(painter, l_rect, meter.peak_l_db, meter.peak_hold_l_db);
        draw_single_vu_channel(painter, r_rect, meter.peak_r_db, meter.peak_hold_r_db);
    }

    // Subtle dB tick lines (-40, -20, -10, -6 dB)
    for db in [-40.0f32, -20.0, -10.0, -6.0] {
        let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let x = rect.left() + frac * rect.width();
        painter.line_segment(
            [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
            Stroke::new(0.75_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 25)),
        );
    }
}

fn draw_single_vu_channel(painter: &egui::Painter, rect: Rect, level_db: f32, hold_db: f32) {
    if level_db <= -59.9 && hold_db <= -59.9 {
        return;
    }
    let frac = ((level_db + 60.0) / 60.0).clamp(0.0, 1.0);
    let hold_frac = ((hold_db + 60.0) / 60.0).clamp(0.0, 1.0);

    // Green zone: 0.0 .. 0.70 (-60 .. -18 dB)
    // Yellow zone: 0.70 .. 0.90 (-18 .. -6 dB)
    // Red zone: 0.90 .. 1.00 (-6 .. 0 dB)
    let w = rect.width();
    let green_end = frac.min(0.70);
    if green_end > 0.001 {
        let r = Rect::from_min_size(rect.min, Vec2::new(w * green_end, rect.height()));
        painter.rect_filled(r, CornerRadius::same(1), theme::ACCENT_GREEN);
    }
    if frac > 0.70 {
        let yel_end = frac.min(0.90);
        let r = Rect::from_min_size(
            Pos2::new(rect.left() + w * 0.70, rect.top()),
            Vec2::new(w * (yel_end - 0.70), rect.height()),
        );
        painter.rect_filled(r, CornerRadius::ZERO, theme::ACCENT_AMBER);
    }
    if frac > 0.90 {
        let r = Rect::from_min_size(
            Pos2::new(rect.left() + w * 0.90, rect.top()),
            Vec2::new(w * (frac - 0.90), rect.height()),
        );
        painter.rect_filled(r, CornerRadius::ZERO, theme::ACCENT_RED);
    }

    if hold_frac > 0.02 {
        let hx = rect.left() + w * hold_frac;
        painter.line_segment(
            [Pos2::new(hx, rect.top()), Pos2::new(hx, rect.bottom())],
            Stroke::new(2.0_f32, Color32::WHITE),
        );
    }
}

/// Deferred action from the Controls dock so encoder operations never run while holding `config.write()`.
pub enum ControlsAction {
    ToggleRecording,
    ToggleReplayBuffer,
    SaveReplay,
    OpenSettings,
    OpenFilters(String),
}

/// Dock 4: Recording, Replay Buffer, Save Replay, Settings, Folder controls
pub fn show_controls_dock(
    ui: &mut egui::Ui,
    config: &AppConfig,
    stats: &TelemetrySnapshot,
    selected_source_id: &Option<String>,
) -> Option<ControlsAction> {
    let mut action = None;

    theme::dock_frame().show(ui, |ui| {
        ui.set_min_height(ui.available_height());
        ui.label(
            RichText::new("CONTROLS")
                .strong()
                .size(11.5)
                .color(theme::text_muted()),
        );
        ui.separator();

        let btn_w = ui.available_width();

        // Start / Stop Recording button
        let rec_label = if stats.is_recording {
            "Stop Recording"
        } else {
            "Start Recording"
        };
        let rec_btn = egui::Button::new(RichText::new(rec_label).strong().size(13.0).color(
            if stats.is_recording {
                Color32::WHITE
            } else {
                theme::text_primary()
            },
        ))
        .fill(if stats.is_recording {
            theme::ACCENT_RED
        } else {
            theme::bg_card()
        })
        .stroke(Stroke::new(
            1.2_f32,
            if stats.is_recording {
                theme::ACCENT_RED
            } else {
                theme::ACCENT_RED_DARK
            },
        ))
        .min_size(Vec2::new(btn_w, 32.0));

        let rec_hotkey = config.hotkeys.toggle_recording.label.as_str();
        if ui
            .add(rec_btn)
            .on_hover_ui(|ui| {
                ui.label(format!("Hotkey: {}", rec_hotkey));
            })
            .clicked()
        {
            action = Some(ControlsAction::ToggleRecording);
        }

        // Start / Stop Replay Buffer button
        let rep_label = if stats.is_replay_running {
            format!("Stop Replay Buffer ({:.0}s)", stats.replay_buffered_secs)
        } else {
            format!("↺  Start Replay Buffer ({}s)", config.replay.duration_secs)
        };
        let rep_btn = egui::Button::new(RichText::new(rep_label).strong().size(12.5).color(
            if stats.is_replay_running {
                Color32::from_rgb(15, 15, 15)
            } else {
                theme::text_primary()
            },
        ))
        .fill(if stats.is_replay_running {
            theme::ACCENT_AMBER
        } else {
            theme::bg_card()
        })
        .stroke(Stroke::new(1.0_f32, theme::ACCENT_AMBER))
        .min_size(Vec2::new(btn_w, 30.0));

        let rep_hotkey = config.hotkeys.toggle_replay_buffer.label.as_str();
        if ui
            .add(rep_btn)
            .on_hover_ui(|ui| {
                ui.label(format!(
                    "Zero-disk RAM Replay Buffer • Hotkey: {}",
                    rep_hotkey
                ));
            })
            .clicked()
        {
            action = Some(ControlsAction::ToggleReplayBuffer);
        }

        // Save Replay button
        let save_enabled = stats.is_replay_running;
        let save_bg = if save_enabled {
            theme::accent()
        } else {
            theme::bg_panel()
        };
        let save_btn = egui::Button::new(
            RichText::new(format!(
                "💾  Save Replay  [{}]",
                config.hotkeys.save_replay.label
            ))
            .strong()
            .size(12.0)
            .color(if save_enabled {
                theme::contrast_text(save_bg)
            } else {
                theme::text_muted()
            }),
        )
        .fill(save_bg)
        .min_size(Vec2::new(btn_w, 28.0));

        if ui.add_enabled(save_enabled, save_btn).clicked() {
            action = Some(ControlsAction::SaveReplay);
        }

        ui.add_space(4.0);

        ui.horizontal(|ui| {
            let half_w = (btn_w - 6.0) * 0.5;
            if ui
                .add_sized([half_w, 26.0], egui::Button::new("✨ Filters"))
                .clicked()
            {
                if let Some(id) = selected_source_id.clone().or_else(|| {
                    config
                        .active_scene()
                        .and_then(|s| s.sources.first())
                        .map(|s| s.id.clone())
                }) {
                    action = Some(ControlsAction::OpenFilters(id));
                }
            }
            if ui
                .add_sized([half_w, 26.0], egui::Button::new("⚙ Settings"))
                .clicked()
            {
                action = Some(ControlsAction::OpenSettings);
            }
        });

        if ui
            .add_sized([btn_w, 25.0], egui::Button::new("📂 Open Recordings Folder"))
            .clicked()
        {
            let _ = std::fs::create_dir_all(&config.output_dir);
            let _ = std::process::Command::new("explorer")
                .arg(&config.output_dir)
                .spawn();
        }
    });

    action
}

/// Detachable native OS window panel for adding a Video Source (`(config_dirty, close_requested)`).
pub fn show_add_source_panel(
    ctx: &egui::Context,
    config: &mut AppConfig,
    dialogs: &mut PanelDialogs,
    selected_source_id: &mut Option<String>,
) -> (bool, bool) {
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        dialogs.show_add_source = false;
        return (false, true);
    }

    let mut dirty = false;
    let mut close_requested = false;

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::bg_deep())
                .inner_margin(egui::Margin::same(12)),
        )
        .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(
                        &mut dialogs.add_source_tab,
                        AddSourceTab::Display,
                        "🖥 Display",
                    );
                    ui.selectable_value(
                        &mut dialogs.add_source_tab,
                        AddSourceTab::Window,
                        "Window",
                    );
                    ui.selectable_value(
                        &mut dialogs.add_source_tab,
                        AddSourceTab::Image,
                        "🖼 Image",
                    );
                    ui.selectable_value(
                        &mut dialogs.add_source_tab,
                        AddSourceTab::Color,
                        "■ Color",
                    );
                });
                ui.separator();

                let cw = config.video.canvas_width;
                let ch = config.video.canvas_height;

                match dialogs.add_source_tab {
                    AddSourceTab::Display => {
                        ui.horizontal(|ui| {
                            ui.label("Select Monitor:");
                            if ui.small_button("↻ Refresh").clicked() {
                                dialogs.cached_monitors = enumerate_monitors();
                            }
                        });
                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                            for (i, mon) in dialogs.cached_monitors.iter().enumerate() {
                                ui.selectable_value(
                                    &mut dialogs.selected_monitor_idx,
                                    i,
                                    &mon.friendly_name,
                                );
                            }
                        });
                        ui.checkbox(&mut dialogs.capture_cursor, "Capture Mouse Cursor");
                        ui.add_space(6.0);
                        if ui.button("Add Display Source").clicked() {
                            if let Some(mon) = dialogs.cached_monitors.get(dialogs.selected_monitor_idx) {
                                let id = Uuid::new_v4().to_string();
                                if let Some(scene) = config.active_scene_mut() {
                                    scene.sources.insert(
                                        0,
                                        SourceConfig {
                                            id: id.clone(),
                                            name: mon.friendly_name.clone(),
                                            visible: true,
                                            locked: false,
                                            kind: SourceKind::Display {
                                                device_name: mon.device_name.clone(),
                                                friendly_name: mon.friendly_name.clone(),
                                                capture_cursor: dialogs.capture_cursor,
                                            },
                                            transform: SourceTransform::full_canvas(cw, ch),
                                            filters: SourceFilters::new_source_default(),
                                        },
                                    );
                                    *selected_source_id = Some(id);
                                    dirty = true;
                                }
                                dialogs.show_add_source = false;
                                close_requested = true;
                            }
                        }
                    }
                    AddSourceTab::Window => {
                        ui.horizontal(|ui| {
                            ui.label("Filter:");
                            ui.add(
                                egui::TextEdit::singleline(&mut dialogs.window_search)
                                    .hint_text("Search game or app...")
                                    .desired_width(230.0),
                            );
                            if ui.small_button("↻ Refresh").clicked() {
                                dialogs.cached_windows = enumerate_windows();
                            }
                        });
                        let needle = dialogs.window_search.trim().to_lowercase();
                        egui::ScrollArea::vertical().max_height(210.0).show(ui, |ui| {
                            for (i, w) in dialogs.cached_windows.iter().enumerate() {
                                if !needle.is_empty()
                                    && !w.title.to_lowercase().contains(&needle)
                                    && !w.process_name.to_lowercase().contains(&needle)
                                {
                                    continue;
                                }
                                let label = format!(
                                    "[{}] {} ({}x{})",
                                    w.process_name, w.title, w.width, w.height
                                );
                                ui.selectable_value(&mut dialogs.selected_window_idx, i, label);
                            }
                        });
                        ui.checkbox(&mut dialogs.capture_cursor, "Capture Mouse Cursor");
                        ui.add_space(6.0);
                        if ui.button("Add Window Source").clicked() {
                            if let Some(w) = dialogs.cached_windows.get(dialogs.selected_window_idx) {
                                let id = Uuid::new_v4().to_string();
                                if let Some(scene) = config.active_scene_mut() {
                                    scene.sources.insert(
                                        0,
                                        SourceConfig {
                                            id: id.clone(),
                                            name: format!("{} ({})", w.process_name, w.title)
                                                .chars()
                                                .take(40)
                                                .collect(),
                                            visible: true,
                                            locked: false,
                                            kind: SourceKind::Window {
                                                title: w.title.clone(),
                                                process_name: w.process_name.clone(),
                                                capture_cursor: dialogs.capture_cursor,
                                            },
                                            transform: SourceTransform::full_canvas(cw, ch),
                                            filters: SourceFilters::new_source_default(),
                                        },
                                    );
                                    *selected_source_id = Some(id);
                                    dirty = true;
                                }
                                dialogs.show_add_source = false;
                                close_requested = true;
                            }
                        }
                    }
                    AddSourceTab::Image => {
                        ui.label("Add a PNG, JPEG, or WebP overlay/watermark to your scene.");
                        ui.add_space(8.0);
                        if ui.button("Browse Image File...").clicked() {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"])
                                .pick_file()
                            {
                                let fname = path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_else(|| "Image".to_string());
                                let id = Uuid::new_v4().to_string();
                                if let Some(scene) = config.active_scene_mut() {
                                    scene.sources.insert(
                                        0,
                                        SourceConfig {
                                            id: id.clone(),
                                            name: fname,
                                            visible: true,
                                            locked: false,
                                            kind: SourceKind::Image {
                                                path: path.to_string_lossy().to_string(),
                                            },
                                            transform: SourceTransform {
                                                x: 40.0,
                                                y: 40.0,
                                                width: (cw as f32) * 0.25,
                                                height: (ch as f32) * 0.25,
                                                crop_left: 0.0,
                                                crop_right: 0.0,
                                                crop_top: 0.0,
                                                crop_bottom: 0.0,
                                            },
                                            filters: SourceFilters::new_source_default(),
                                        },
                                    );
                                    *selected_source_id = Some(id);
                                    dirty = true;
                                }
                                dialogs.show_add_source = false;
                                close_requested = true;
                            }
                        }
                    }
                    AddSourceTab::Color => {
                        ui.horizontal(|ui| {
                            ui.label("Solid Color:");
                            let mut col = Color32::from_rgba_unmultiplied(
                                dialogs.color_rgba[0],
                                dialogs.color_rgba[1],
                                dialogs.color_rgba[2],
                                dialogs.color_rgba[3],
                            );
                            if ui.color_edit_button_srgba(&mut col).changed() {
                                dialogs.color_rgba = [col.r(), col.g(), col.b(), col.a()];
                            }
                        });
                        ui.add_space(6.0);
                        if ui.button("Add Color Source").clicked() {
                            let id = Uuid::new_v4().to_string();
                            if let Some(scene) = config.active_scene_mut() {
                                scene.sources.insert(
                                    0,
                                    SourceConfig {
                                        id: id.clone(),
                                        name: "Color Backdrop".to_string(),
                                        visible: true,
                                        locked: false,
                                        kind: SourceKind::Color {
                                            rgba: dialogs.color_rgba,
                                        },
                                        transform: SourceTransform::full_canvas(cw, ch),
                                        filters: SourceFilters::new_source_default(),
                                    },
                                );
                                *selected_source_id = Some(id);
                                dirty = true;
                            }
                            dialogs.show_add_source = false;
                            close_requested = true;
                        }
                    }
                }
        });

    (dirty, close_requested)
}

/// Detachable native OS window panel for editing Source Properties (`(config_dirty, close_requested)`).
pub fn show_edit_source_panel(
    ctx: &egui::Context,
    config: &mut AppConfig,
    dialogs: &mut PanelDialogs,
) -> (bool, bool) {
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        dialogs.edit_source = None;
        return (false, true);
    }

    let Some(mut edit) = dialogs.edit_source.take() else {
        return (false, true);
    };

    let mut dirty = false;
    let mut close_now = false;
    let existing_kind = config
        .active_scene()
        .and_then(|s| s.sources.iter().find(|x| x.id == edit.source_id))
        .map(|x| x.kind.clone());

    let Some(cur_kind) = existing_kind else {
        return (false, true);
    };

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::bg_deep())
                .inner_margin(egui::Margin::same(12)),
        )
        .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Source Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut edit.name)
                                .desired_width(ui.available_width()),
                        );
                    });
                    ui.add_space(4.0);
                    ui.separator();

                    let mut apply_changes = false;

                    match &cur_kind {
                        SourceKind::Window {
                            title,
                            process_name,
                            ..
                        } => {
                            ui.label(
                                RichText::new(format!(
                                    "Current target: [{}] {}",
                                    process_name, title
                                ))
                                .size(11.5)
                                .color(theme::accent()),
                            );
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label("Filter:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut edit.window_search)
                                        .hint_text("Search running game or window...")
                                        .desired_width(250.0),
                                );
                                if ui.small_button("↻ Refresh").clicked() {
                                    dialogs.cached_windows = enumerate_windows();
                                    edit.selected_window_idx =
                                        dialogs.cached_windows.iter().position(|w| {
                                            w.process_name.eq_ignore_ascii_case(process_name)
                                                && (w.title == *title || title.is_empty())
                                        });
                                }
                            });

                            let needle = edit.window_search.trim().to_lowercase();
                            egui::ScrollArea::vertical()
                                .id_salt("edit-win-scroll")
                                .max_height(220.0)
                                .show(ui, |ui| {
                                    let mut shown = 0usize;
                                    for (i, w) in dialogs.cached_windows.iter().enumerate() {
                                        if !needle.is_empty()
                                            && !w.title.to_lowercase().contains(&needle)
                                            && !w.process_name.to_lowercase().contains(&needle)
                                        {
                                            continue;
                                        }
                                        shown += 1;
                                        let label = format!(
                                            "[{}] {} ({}x{})",
                                            w.process_name, w.title, w.width, w.height
                                        );
                                        let is_sel = edit.selected_window_idx == Some(i);
                                        let resp = ui.selectable_label(is_sel, label);
                                        if resp.clicked() {
                                            edit.selected_window_idx = Some(i);
                                            if edit.auto_rename_window {
                                                edit.name =
                                                    format!("{} ({})", w.process_name, w.title)
                                                        .chars()
                                                        .take(40)
                                                        .collect();
                                            }
                                        }
                                        if resp.double_clicked() {
                                            edit.selected_window_idx = Some(i);
                                            if edit.auto_rename_window {
                                                edit.name =
                                                    format!("{} ({})", w.process_name, w.title)
                                                        .chars()
                                                        .take(40)
                                                        .collect();
                                            }
                                            apply_changes = true;
                                        }
                                    }
                                    if shown == 0 {
                                        ui.label(
                                            RichText::new("No matching open windows found. Click Refresh after launching your game.")
                                                .size(11.0)
                                                .color(theme::text_muted()),
                                        );
                                    }
                                });

                            ui.add_space(4.0);
                            ui.checkbox(&mut edit.capture_cursor, "Capture Mouse Cursor");
                            ui.checkbox(
                                &mut edit.auto_rename_window,
                                "Auto-update source name when switching windows",
                            );
                        }
                        SourceKind::Display { friendly_name, .. } => {
                            ui.label(
                                RichText::new(format!("Current monitor: {}", friendly_name))
                                    .size(11.5)
                                    .color(theme::accent()),
                            );
                            ui.horizontal(|ui| {
                                ui.label("Select Monitor:");
                                if ui.small_button("↻ Refresh").clicked() {
                                    dialogs.cached_monitors = enumerate_monitors();
                                }
                            });
                            egui::ScrollArea::vertical()
                                .id_salt("edit-mon-scroll")
                                .max_height(160.0)
                                .show(ui, |ui| {
                                    for (i, mon) in dialogs.cached_monitors.iter().enumerate() {
                                        ui.selectable_value(
                                            &mut edit.selected_monitor_idx,
                                            i,
                                            &mon.friendly_name,
                                        );
                                    }
                                });
                            ui.checkbox(&mut edit.capture_cursor, "Capture Mouse Cursor");
                        }
                        SourceKind::Image { .. } => {
                            ui.horizontal(|ui| {
                                ui.label("File:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut edit.image_path)
                                        .desired_width(290.0),
                                );
                                if ui.button("Browse...").clicked() {
                                    if let Some(path) = rfd::FileDialog::new()
                                        .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"])
                                        .pick_file()
                                    {
                                        edit.image_path = path.to_string_lossy().to_string();
                                    }
                                }
                            });
                        }
                        SourceKind::Color { .. } => {
                            ui.horizontal(|ui| {
                                ui.label("Solid Color:");
                                let mut col = Color32::from_rgba_unmultiplied(
                                    edit.color_rgba[0],
                                    edit.color_rgba[1],
                                    edit.color_rgba[2],
                                    edit.color_rgba[3],
                                );
                                if ui.color_edit_button_srgba(&mut col).changed() {
                                    edit.color_rgba = [col.r(), col.g(), col.b(), col.a()];
                                }
                            });
                        }
                    }

                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("All GPU Filters (Sharpen / Color Correction) & Transform settings are preserved.")
                            .size(10.5)
                            .color(theme::text_muted()),
                    );
                    ui.separator();

                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Apply")
                                        .strong()
                                        .color(Color32::from_rgb(10, 18, 26)),
                                )
                                .fill(theme::accent()),
                            )
                            .clicked()
                        {
                            apply_changes = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close_now = true;
                        }
                    });

                    if apply_changes {
                        if let Some(scene) = config.active_scene_mut() {
                            if let Some(src) =
                                scene.sources.iter_mut().find(|x| x.id == edit.source_id)
                            {
                                let trimmed = edit.name.trim();
                                if !trimmed.is_empty() {
                                    src.name = trimmed.to_string();
                                }
                                match &mut src.kind {
                                    SourceKind::Window {
                                        title,
                                        process_name,
                                        capture_cursor,
                                    } => {
                                        *capture_cursor = edit.capture_cursor;
                                        if let Some(idx) = edit.selected_window_idx {
                                            if let Some(w) = dialogs.cached_windows.get(idx) {
                                                *title = w.title.clone();
                                                *process_name = w.process_name.clone();
                                            }
                                        }
                                    }
                                    SourceKind::Display {
                                        device_name,
                                        friendly_name,
                                        capture_cursor,
                                    } => {
                                        *capture_cursor = edit.capture_cursor;
                                        if let Some(mon) =
                                            dialogs.cached_monitors.get(edit.selected_monitor_idx)
                                        {
                                            *device_name = mon.device_name.clone();
                                            *friendly_name = mon.friendly_name.clone();
                                        }
                                    }
                                    SourceKind::Image { path } => {
                                        if !edit.image_path.trim().is_empty() {
                                            *path = edit.image_path.trim().to_string();
                                        }
                                    }
                                    SourceKind::Color { rgba } => {
                                        *rgba = edit.color_rgba;
                                    }
                                }
                                dirty = true;
                            }
                        }
                        close_now = true;
                    }
                });

    if !close_now {
        dialogs.edit_source = Some(edit);
    }

    (dirty, close_now)
}

/// Detachable native OS window panel for adding an Audio Source (`(config_dirty, close_requested)`).
pub fn show_add_audio_panel(
    ctx: &egui::Context,
    config: &mut AppConfig,
    dialogs: &mut PanelDialogs,
) -> (bool, bool) {
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        dialogs.show_add_audio = false;
        return (false, true);
    }

    let mut dirty = false;
    let mut close_requested = false;

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::bg_deep())
                .inner_margin(egui::Margin::same(12)),
        )
        .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(
                        &mut dialogs.add_audio_tab,
                        AddAudioTab::AppProcess,
                        "🎮 Per-App Audio",
                    );
                    ui.selectable_value(
                        &mut dialogs.add_audio_tab,
                        AddAudioTab::DesktopDevice,
                        "🔊 Playback Device",
                    );
                    ui.selectable_value(
                        &mut dialogs.add_audio_tab,
                        AddAudioTab::Microphone,
                        "🎤 Microphone",
                    );
                });
                ui.separator();

                match dialogs.add_audio_tab {
                    AddAudioTab::AppProcess => {
                        ui.horizontal(|ui| {
                            ui.label("Filter:");
                            ui.text_edit_singleline(&mut dialogs.process_search);
                            if ui.small_button("↻").clicked() {
                                dialogs.cached_processes = enumerate_running_processes();
                            }
                        });
                        let needle = dialogs.process_search.to_lowercase();
                        let filtered: Vec<&String> = dialogs
                            .cached_processes
                            .iter()
                            .filter(|p| needle.is_empty() || p.to_lowercase().contains(&needle))
                            .collect();

                        let mut chosen = None;
                        egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                            for proc_name in filtered {
                                if ui.selectable_label(false, proc_name).clicked() {
                                    chosen = Some(proc_name.clone());
                                }
                            }
                        });
                        if let Some(proc_name) = chosen {
                            config.audio_sources.push(AudioSourceConfig {
                                id: Uuid::new_v4().to_string(),
                                name: proc_name.trim_end_matches(".exe").to_string(),
                                kind: AudioSourceKind::ProcessLoopback {
                                    process_name: proc_name,
                                },
                                volume_db: 0.0,
                                muted: false,
                                noise_gate_enabled: false,
                                noise_gate_threshold_db: -45.0,
                                tracks: [true, false, false, true],
                            });
                            dirty = true;
                            dialogs.show_add_audio = false;
                            close_requested = true;
                        }
                    }
                    AddAudioTab::DesktopDevice => {
                        if ui.button("Default Playback Device").clicked() {
                            config.audio_sources.push(AudioSourceConfig {
                                id: Uuid::new_v4().to_string(),
                                name: "Desktop Audio".to_string(),
                                kind: AudioSourceKind::DesktopLoopback {
                                    device_id: None,
                                    device_name: "Default Output".to_string(),
                                },
                                volume_db: 0.0,
                                muted: false,
                                noise_gate_enabled: false,
                                noise_gate_threshold_db: -45.0,
                                tracks: [true, true, false, false],
                            });
                            dirty = true;
                            dialogs.show_add_audio = false;
                            close_requested = true;
                        }
                        ui.separator();
                        let mut picked = None;
                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                            for dev in &dialogs.cached_render_devs {
                                if ui.selectable_label(false, &dev.name).clicked() {
                                    picked = Some(dev.clone());
                                }
                            }
                        });
                        if let Some(dev) = picked {
                            config.audio_sources.push(AudioSourceConfig {
                                id: Uuid::new_v4().to_string(),
                                name: dev.name.chars().take(26).collect(),
                                kind: AudioSourceKind::DesktopLoopback {
                                    device_id: Some(dev.id),
                                    device_name: dev.name,
                                },
                                volume_db: 0.0,
                                muted: false,
                                noise_gate_enabled: false,
                                noise_gate_threshold_db: -45.0,
                                tracks: [true, true, false, false],
                            });
                            dirty = true;
                            dialogs.show_add_audio = false;
                            close_requested = true;
                        }
                    }
                    AddAudioTab::Microphone => {
                        if ui.button("Default Microphone").clicked() {
                            config.audio_sources.push(AudioSourceConfig {
                                id: Uuid::new_v4().to_string(),
                                name: "Microphone".to_string(),
                                kind: AudioSourceKind::Microphone {
                                    device_id: None,
                                    device_name: "Default Input".to_string(),
                                },
                                volume_db: 0.0,
                                muted: false,
                                noise_gate_enabled: false,
                                noise_gate_threshold_db: -45.0,
                                tracks: [true, false, true, false],
                            });
                            dirty = true;
                            dialogs.show_add_audio = false;
                            close_requested = true;
                        }
                        ui.separator();
                        let mut picked = None;
                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                            for dev in &dialogs.cached_capture_devs {
                                if ui.selectable_label(false, &dev.name).clicked() {
                                    picked = Some(dev.clone());
                                }
                            }
                        });
                        if let Some(dev) = picked {
                            config.audio_sources.push(AudioSourceConfig {
                                id: Uuid::new_v4().to_string(),
                                name: dev.name.chars().take(26).collect(),
                                kind: AudioSourceKind::Microphone {
                                    device_id: Some(dev.id),
                                    device_name: dev.name,
                                },
                                volume_db: 0.0,
                                muted: false,
                                noise_gate_enabled: false,
                                noise_gate_threshold_db: -45.0,
                                tracks: [true, false, true, false],
                            });
                            dirty = true;
                            dialogs.show_add_audio = false;
                            close_requested = true;
                        }
                    }
                }
        });

    (dirty, close_requested)
}

/// Crisp vector up/down chevron small button (zero font-glyph dependency — never renders as `☐`).
fn arrow_small_button(ui: &mut egui::Ui, up: bool, tooltip: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(22.0, 18.0), Sense::click());
    let visuals = ui.style().interact(&resp);
    let painter = ui.painter();

    painter.rect(
        rect,
        CornerRadius::same(4),
        visuals.bg_fill,
        visuals.bg_stroke,
        egui::StrokeKind::Inside,
    );

    let c = rect.center();
    let dx = 3.8_f32;
    let dy = 2.1_f32;
    let stroke = Stroke::new(1.5_f32, visuals.fg_stroke.color);
    let (left, tip, right) = if up {
        (
            Pos2::new(c.x - dx, c.y + dy),
            Pos2::new(c.x, c.y - dy),
            Pos2::new(c.x + dx, c.y + dy),
        )
    } else {
        (
            Pos2::new(c.x - dx, c.y - dy),
            Pos2::new(c.x, c.y + dy),
            Pos2::new(c.x + dx, c.y - dy),
        )
    };
    painter.line_segment([left, tip], stroke);
    painter.line_segment([tip, right], stroke);

    resp.on_hover_text(tooltip).clicked()
}
