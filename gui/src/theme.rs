//! The Signal Brutalist look: colors, fonts and egui visuals.

use eframe::egui::{
    self, epaint::Shadow, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke,
    TextStyle,
};

pub const YELLOW: Color32 = Color32::from_rgb(0xFF, 0xD4, 0x00);
pub const BLACK: Color32 = Color32::from_rgb(0x0A, 0x0A, 0x0A);
pub const WHITE: Color32 = Color32::WHITE;
pub const PAPER: Color32 = Color32::from_rgb(0xF2, 0xF2, 0xEE);
pub const BLUE: Color32 = Color32::from_rgb(0x2B, 0x4B, 0xFF);
pub const RED: Color32 = Color32::from_rgb(0xE5, 0x23, 0x1B);
pub const GREEN: Color32 = Color32::from_rgb(0x1E, 0x9E, 0x4A);
const HEADER_GRAY: Color32 = Color32::from_rgb(0xE6, 0xE6, 0xE0);
const HOVER_ROW: Color32 = Color32::from_rgb(0xFF, 0xF0, 0x9A);

/// Width of the heavy borders.
pub const BORDER: f32 = 3.0;

/// A hard black shadow with no blur.
pub const fn shadow(offset: i8) -> Shadow {
    Shadow { offset: [offset, offset], blur: 0, spread: 0, color: BLACK }
}

pub fn border() -> Stroke {
    Stroke::new(BORDER, BLACK)
}

/// Archivo Black: the wordmark, the large counter and the headings.
pub fn black_family() -> FontFamily {
    FontFamily::Name("black".into())
}

/// Archivo SemiBold: secondary text.
pub fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Installs fonts, text styles and visuals.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    // Both styles: egui picks the dark or the light one from the system theme. The theme is fixed
    // to light as well, so that no default (round, grey) style can show.
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.all_styles_mut(|style| {
        style.text_styles.insert(TextStyle::Body, FontId::new(15.0, FontFamily::Proportional));
        style.text_styles.insert(TextStyle::Button, FontId::new(15.0, FontFamily::Proportional));
        style.text_styles.insert(TextStyle::Heading, FontId::new(22.0, black_family()));
        style.text_styles.insert(TextStyle::Small, FontId::new(12.0, semibold_family()));
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 30.0;
        style.visuals = visuals();
        style.spacing.scroll = egui::style::ScrollStyle::solid();
    });
}

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let faces: [(&str, &'static [u8]); 3] = [
        ("archivo_bold", include_bytes!("../assets/fonts/Archivo-Bold.ttf")),
        ("archivo_black", include_bytes!("../assets/fonts/ArchivoBlack-Regular.ttf")),
        ("archivo_semibold", include_bytes!("../assets/fonts/Archivo-SemiBold.ttf")),
    ];
    for (name, bytes) in faces {
        fonts.font_data.insert(name.to_string(), std::sync::Arc::new(FontData::from_static(bytes)));
    }
    let with_fallback = |face: &str| {
        let mut list = vec![face.to_string()];
        list.extend(fallback.iter().cloned());
        list
    };
    fonts.families.insert(FontFamily::Proportional, with_fallback("archivo_bold"));
    fonts.families.insert(black_family(), with_fallback("archivo_black"));
    fonts.families.insert(semibold_family(), with_fallback("archivo_semibold"));
    fonts
}

fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::light();
    v.panel_fill = PAPER;
    v.window_fill = WHITE;
    v.extreme_bg_color = WHITE;
    v.faint_bg_color = HEADER_GRAY;
    v.window_corner_radius = CornerRadius::ZERO;
    v.menu_corner_radius = CornerRadius::ZERO;
    v.window_shadow = shadow(5);
    v.popup_shadow = shadow(4);
    v.window_stroke = border();
    v.selection.bg_fill = BLUE;
    v.selection.stroke = Stroke::new(1.0, WHITE);

    let w = &mut v.widgets;
    for state in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        state.corner_radius = CornerRadius::ZERO;
        state.expansion = 0.0;
    }
    w.noninteractive.bg_fill = PAPER;
    w.noninteractive.bg_stroke = Stroke::new(1.5, BLACK);
    w.noninteractive.fg_stroke = Stroke::new(1.0, BLACK);
    w.inactive.bg_fill = WHITE;
    w.inactive.weak_bg_fill = WHITE;
    w.inactive.bg_stroke = border();
    w.inactive.fg_stroke = Stroke::new(1.0, BLACK);
    w.hovered.bg_fill = YELLOW;
    w.hovered.weak_bg_fill = YELLOW;
    w.hovered.bg_stroke = border();
    w.hovered.fg_stroke = Stroke::new(1.5, BLACK);
    w.active.bg_fill = BLACK;
    w.active.weak_bg_fill = BLACK;
    w.active.bg_stroke = border();
    w.active.fg_stroke = Stroke::new(1.5, WHITE);
    w.open.bg_fill = YELLOW;
    w.open.weak_bg_fill = YELLOW;
    w.open.bg_stroke = border();
    w.open.fg_stroke = Stroke::new(1.0, BLACK);

    v.table.striped = false;
    v.table.header_fill = HEADER_GRAY;
    v.table.selected_row_fill = Some(BLUE);
    v.table.hovered_row_fill = Some(HOVER_ROW);
    v.table.outer_stroke = border();
    v.table.header_stroke = border();
    v.table.row_stroke = Stroke::new(1.5, BLACK);
    v.table.column_stroke = Stroke::new(1.5, BLACK);
    v.table.cell_margin = Margin::symmetric(8, 3);
    v
}
