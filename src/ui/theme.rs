use crate::config::ThemeKind;
use egui::{Color32, CornerRadius, Margin, Stroke, Style, Visuals};
use std::sync::atomic::{AtomicU8, Ordering};

pub const ACCENT_RED: Color32 = Color32::from_rgb(239, 68, 68);
pub const ACCENT_RED_DARK: Color32 = Color32::from_rgb(153, 27, 27);
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11);
pub const ACCENT_GREEN: Color32 = Color32::from_rgb(34, 197, 94);

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg_deep: Color32,
    pub bg_panel: Color32,
    pub bg_card: Color32,
    pub bg_hover: Color32,
    pub extreme_bg: Color32,
    pub border_subtle: Color32,
    pub widget_fill: Color32,
    pub widget_stroke: Color32,
    pub text_primary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_secondary: Color32,
    pub selection_bg: Color32,
    pub selection_text: Color32,
}

impl ThemePalette {
    pub const fn for_kind(kind: ThemeKind) -> Self {
        match kind {
            ThemeKind::Obsidian => Self {
                bg_deep: Color32::from_rgb(13, 15, 20),
                bg_panel: Color32::from_rgb(20, 24, 33),
                bg_card: Color32::from_rgb(27, 32, 44),
                bg_hover: Color32::from_rgb(36, 43, 58),
                extreme_bg: Color32::from_rgb(10, 12, 16),
                border_subtle: Color32::from_rgb(44, 52, 68),
                widget_fill: Color32::from_rgb(34, 41, 56),
                widget_stroke: Color32::from_rgb(66, 78, 102),
                text_primary: Color32::from_rgb(235, 240, 248),
                text_muted: Color32::from_rgb(142, 154, 175),
                accent: Color32::from_rgb(56, 189, 248),
                accent_secondary: Color32::from_rgb(168, 85, 247),
                selection_bg: Color32::from_rgb(37, 99, 235),
                selection_text: Color32::WHITE,
            },
            ThemeKind::PitchBlack => Self {
                bg_deep: Color32::from_rgb(0, 0, 0),
                bg_panel: Color32::from_rgb(8, 8, 10),
                bg_card: Color32::from_rgb(15, 15, 19),
                bg_hover: Color32::from_rgb(26, 26, 32),
                extreme_bg: Color32::from_rgb(0, 0, 0),
                border_subtle: Color32::from_rgb(36, 36, 44),
                widget_fill: Color32::from_rgb(20, 20, 26),
                widget_stroke: Color32::from_rgb(54, 54, 66),
                text_primary: Color32::from_rgb(244, 244, 248),
                text_muted: Color32::from_rgb(148, 148, 162),
                accent: Color32::from_rgb(96, 205, 255),
                accent_secondary: Color32::from_rgb(167, 139, 250),
                selection_bg: Color32::from_rgb(29, 78, 216),
                selection_text: Color32::WHITE,
            },
            ThemeKind::Sakura => Self {
                bg_deep: Color32::from_rgb(21, 14, 22),
                bg_panel: Color32::from_rgb(31, 21, 33),
                bg_card: Color32::from_rgb(43, 29, 46),
                bg_hover: Color32::from_rgb(58, 39, 62),
                extreme_bg: Color32::from_rgb(15, 10, 16),
                border_subtle: Color32::from_rgb(76, 51, 80),
                widget_fill: Color32::from_rgb(50, 34, 54),
                widget_stroke: Color32::from_rgb(104, 68, 108),
                text_primary: Color32::from_rgb(253, 242, 248),
                text_muted: Color32::from_rgb(198, 162, 188),
                accent: Color32::from_rgb(244, 114, 182),
                accent_secondary: Color32::from_rgb(251, 182, 206),
                selection_bg: Color32::from_rgb(190, 24, 93),
                selection_text: Color32::WHITE,
            },
            ThemeKind::Nord => Self {
                bg_deep: Color32::from_rgb(36, 41, 51),
                bg_panel: Color32::from_rgb(46, 52, 64),
                bg_card: Color32::from_rgb(59, 66, 82),
                bg_hover: Color32::from_rgb(67, 76, 94),
                extreme_bg: Color32::from_rgb(30, 34, 42),
                border_subtle: Color32::from_rgb(76, 86, 106),
                widget_fill: Color32::from_rgb(67, 76, 94),
                widget_stroke: Color32::from_rgb(94, 107, 130),
                text_primary: Color32::from_rgb(236, 239, 244),
                text_muted: Color32::from_rgb(168, 180, 198),
                accent: Color32::from_rgb(136, 192, 208),
                accent_secondary: Color32::from_rgb(180, 142, 173),
                selection_bg: Color32::from_rgb(94, 129, 172),
                selection_text: Color32::WHITE,
            },
            ThemeKind::TokyoNight => Self {
                bg_deep: Color32::from_rgb(22, 22, 30),
                bg_panel: Color32::from_rgb(26, 27, 38),
                bg_card: Color32::from_rgb(36, 40, 59),
                bg_hover: Color32::from_rgb(47, 53, 77),
                extreme_bg: Color32::from_rgb(17, 18, 25),
                border_subtle: Color32::from_rgb(59, 66, 97),
                widget_fill: Color32::from_rgb(41, 46, 66),
                widget_stroke: Color32::from_rgb(86, 95, 137),
                text_primary: Color32::from_rgb(192, 202, 245),
                text_muted: Color32::from_rgb(136, 145, 184),
                accent: Color32::from_rgb(122, 162, 247),
                accent_secondary: Color32::from_rgb(187, 154, 247),
                selection_bg: Color32::from_rgb(61, 89, 161),
                selection_text: Color32::WHITE,
            },
            ThemeKind::Crimson => Self {
                bg_deep: Color32::from_rgb(13, 10, 12),
                bg_panel: Color32::from_rgb(21, 15, 18),
                bg_card: Color32::from_rgb(31, 22, 26),
                bg_hover: Color32::from_rgb(46, 31, 38),
                extreme_bg: Color32::from_rgb(9, 7, 8),
                border_subtle: Color32::from_rgb(64, 42, 50),
                widget_fill: Color32::from_rgb(38, 26, 31),
                widget_stroke: Color32::from_rgb(92, 56, 68),
                text_primary: Color32::from_rgb(248, 236, 240),
                text_muted: Color32::from_rgb(178, 146, 156),
                accent: Color32::from_rgb(244, 63, 94),
                accent_secondary: Color32::from_rgb(251, 146, 60),
                selection_bg: Color32::from_rgb(190, 18, 60),
                selection_text: Color32::WHITE,
            },
            ThemeKind::Emerald => Self {
                bg_deep: Color32::from_rgb(10, 17, 14),
                bg_panel: Color32::from_rgb(16, 27, 22),
                bg_card: Color32::from_rgb(23, 39, 32),
                bg_hover: Color32::from_rgb(32, 54, 44),
                extreme_bg: Color32::from_rgb(7, 12, 10),
                border_subtle: Color32::from_rgb(43, 70, 58),
                widget_fill: Color32::from_rgb(28, 46, 38),
                widget_stroke: Color32::from_rgb(60, 96, 80),
                text_primary: Color32::from_rgb(234, 247, 240),
                text_muted: Color32::from_rgb(142, 176, 160),
                accent: Color32::from_rgb(52, 211, 153),
                accent_secondary: Color32::from_rgb(45, 212, 191),
                selection_bg: Color32::from_rgb(4, 120, 87),
                selection_text: Color32::WHITE,
            },
        }
    }
}

static ACTIVE_THEME: AtomicU8 = AtomicU8::new(0);

#[inline]
fn theme_to_u8(kind: ThemeKind) -> u8 {
    match kind {
        ThemeKind::Obsidian => 0,
        ThemeKind::PitchBlack => 1,
        ThemeKind::Sakura => 2,
        ThemeKind::Nord => 3,
        ThemeKind::TokyoNight => 4,
        ThemeKind::Crimson => 5,
        ThemeKind::Emerald => 6,
    }
}

#[inline]
fn u8_to_theme(v: u8) -> ThemeKind {
    match v {
        1 => ThemeKind::PitchBlack,
        2 => ThemeKind::Sakura,
        3 => ThemeKind::Nord,
        4 => ThemeKind::TokyoNight,
        5 => ThemeKind::Crimson,
        6 => ThemeKind::Emerald,
        _ => ThemeKind::Obsidian,
    }
}

#[inline]
pub fn current_theme() -> ThemeKind {
    u8_to_theme(ACTIVE_THEME.load(Ordering::Relaxed))
}

#[inline]
pub fn palette() -> ThemePalette {
    ThemePalette::for_kind(current_theme())
}

#[inline]
pub fn bg_deep() -> Color32 {
    palette().bg_deep
}
#[inline]
pub fn bg_panel() -> Color32 {
    palette().bg_panel
}
#[inline]
pub fn bg_card() -> Color32 {
    palette().bg_card
}
#[inline]
pub fn border_subtle() -> Color32 {
    palette().border_subtle
}
#[inline]
pub fn text_primary() -> Color32 {
    palette().text_primary
}
#[inline]
pub fn text_muted() -> Color32 {
    palette().text_muted
}
#[inline]
pub fn accent() -> Color32 {
    palette().accent
}
#[inline]
pub fn accent_secondary() -> Color32 {
    palette().accent_secondary
}
#[inline]
pub fn selection_bg() -> Color32 {
    palette().selection_bg
}
#[inline]
pub fn accent_tint(alpha: u8) -> Color32 {
    let a = palette().accent;
    Color32::from_rgba_unmultiplied(a.r(), a.g(), a.b(), alpha)
}

pub fn apply_studio_theme(ctx: &egui::Context, kind: ThemeKind) {
    ACTIVE_THEME.store(theme_to_u8(kind), Ordering::Relaxed);
    let p = ThemePalette::for_kind(kind);

    let mut visuals = Visuals::dark();
    visuals.dark_mode = true;
    visuals.panel_fill = p.bg_deep;
    visuals.window_fill = p.bg_panel;
    visuals.extreme_bg_color = p.extreme_bg;
    visuals.faint_bg_color = p.bg_card;
    visuals.code_bg_color = p.bg_card;

    visuals.window_stroke = Stroke::new(1.0_f32, p.border_subtle);
    visuals.window_corner_radius = CornerRadius::same(9);

    visuals.widgets.noninteractive.bg_fill = p.widget_fill;
    visuals.widgets.noninteractive.weak_bg_fill = p.bg_card;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border_subtle);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

    visuals.widgets.inactive.bg_fill = p.widget_fill;
    visuals.widgets.inactive.weak_bg_fill = p.bg_card;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.widget_stroke);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.2_f32, p.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = p.bg_hover;
    visuals.widgets.hovered.weak_bg_fill = p.bg_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

    visuals.widgets.active.bg_fill = p.bg_hover;
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);

    visuals.selection.bg_fill = p.selection_bg;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.selection_text);
    visuals.slider_trailing_fill = true;

    let mut style = Style::default();
    style.visuals = visuals;
    // Prevent native desktop UI labels from turning into text-selection I-beams or getting highlighted on drag
    // (TextEdit input boxes remain fully selectable and editable).
    style.interaction.selectable_labels = false;
    style.interaction.tooltip_delay = 0.25;
    style.spacing.item_spacing = egui::vec2(7.0, 6.0);
    style.spacing.button_padding = egui::vec2(9.0, 5.0);
    style.spacing.window_margin = Margin::same(12);
    ctx.set_style(style);
}

pub fn dock_frame() -> egui::Frame {
    let p = palette();
    egui::Frame::new()
        .fill(p.bg_panel)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(10))
}

pub fn card_frame() -> egui::Frame {
    let p = palette();
    egui::Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
}

/// Returns high-contrast ink (near-black on bright/pastel fills, crisp white on dark fills).
#[inline]
pub fn contrast_text(bg: Color32) -> Color32 {
    let luma = 0.2126 * (bg.r() as f32) + 0.7152 * (bg.g() as f32) + 0.0722 * (bg.b() as f32);
    if luma >= 135.0 {
        Color32::from_rgb(14, 15, 20)
    } else {
        Color32::WHITE
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}
