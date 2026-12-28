//! The Fluent Mica look: a light, cool surface, one blue accent, soft separators and Segoe UI.
//! All colors here are solid. The window is not transparent and uses no blur.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{
    self, epaint::text::FontTweak, epaint::Shadow, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin,
    Stroke, TextStyle,
};

/// The accent blue: the mode switch, the match text, the search border and the main button.
pub const ACCENT: Color32 = Color32::from_rgb(0x0F, 0x6C, 0xBD);
/// The accent when the pointer is over a filled accent shape.
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x11, 0x5E, 0xA3);
/// The window surface: a very light cool white.
pub const SURFACE: Color32 = Color32::from_rgb(0xF6, 0xF9, 0xFD);
pub const WHITE: Color32 = Color32::WHITE;
/// The text color.
pub const TEXT: Color32 = Color32::from_rgb(0x1B, 0x1B, 0x1B);
/// Secondary text: folders in the launcher, hints, the status bar.
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x5F, 0x66, 0x70);
/// Soft thin lines and the border of the chips and the secondary buttons.
pub const LINE: Color32 = Color32::from_rgb(0xDD, 0xE3, 0xEB);
/// The fill of a chip.
pub const CHIP_FILL: Color32 = Color32::from_rgb(0xEE, 0xF4, 0xFC);
/// The fill of a selected row.
pub const SELECTED_FILL: Color32 = Color32::from_rgb(0xCF, 0xE3, 0xF8);
/// The fill of a row under the pointer.
pub const HOVER_FILL: Color32 = Color32::from_rgb(0xE6, 0xEF, 0xFA);
/// The fill of every second row: very faint.
pub const STRIPE_FILL: Color32 = Color32::from_rgb(0xF2, 0xF6, 0xFC);
/// The red of a pdf tile, an error text and the Delete button.
pub const RED: Color32 = Color32::from_rgb(0xD1, 0x34, 0x38);
/// The green of a spreadsheet tile.
pub const GREEN: Color32 = Color32::from_rgb(0x10, 0x7C, 0x41);
/// The tile of a folder and its text.
pub const FOLDER_FILL: Color32 = Color32::from_rgb(0xF6, 0xD3, 0x7A);
pub const FOLDER_TEXT: Color32 = Color32::from_rgb(0x5C, 0x43, 0x00);
/// The tile of a link and its text (lavender).
pub const LINK_FILL: Color32 = Color32::from_rgb(0xDD, 0xD6, 0xFA);
pub const LINK_TEXT: Color32 = Color32::from_rgb(0x4B, 0x3A, 0xA8);
/// The tile of any other file and its text.
pub const FILE_FILL: Color32 = Color32::from_rgb(0xDC, 0xE9, 0xF8);
pub const FILE_TEXT: Color32 = Color32::from_rgb(0x0B, 0x4F, 0x8C);

/// Corner radius of a pill. egui limits it to half of the shortest side.
pub const PILL_RADIUS: u8 = 255;
/// Corner radius of the search field.
pub const FIELD_RADIUS: u8 = 8;
/// Corner radius of a button, a tile and a menu.
pub const BUTTON_RADIUS: u8 = 5;
/// Width of the search field border.
pub const FIELD_BORDER: f32 = 2.0;
/// The vertical shift of the Segoe UI glyphs, as a part of the font size. Negative is up.
const SEGOE_Y_OFFSET: f32 = -0.1;

/// A soft thin line.
pub fn line() -> Stroke {
    Stroke::new(1.0, LINE)
}

/// A soft shadow for menus.
const fn soft_shadow() -> Shadow {
    Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(36) }
}

/// Segoe UI semibold: the title, the column headers, the matched text.
pub fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Installs fonts, text styles and visuals.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts(system_fonts_dir().as_deref()));
    // Both styles: egui picks the dark or the light one from the system theme. The theme is fixed
    // to light as well, so that no default (round, grey) style can show.
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.all_styles_mut(|style| {
        style.text_styles.insert(TextStyle::Body, FontId::new(14.0, FontFamily::Proportional));
        style.text_styles.insert(TextStyle::Button, FontId::new(14.0, FontFamily::Proportional));
        style.text_styles.insert(TextStyle::Heading, FontId::new(20.0, semibold_family()));
        style.text_styles.insert(TextStyle::Small, FontId::new(12.0, FontFamily::Proportional));
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 5.0);
        style.spacing.interact_size.y = 32.0;
        // A label is not a text selection: a click or a double-click on a row text goes to the row.
        style.interaction.selectable_labels = false;
        style.visuals = visuals();
        style.spacing.scroll = egui::style::ScrollStyle::solid();
    });
}

/// The font folder of Windows, from the SystemRoot variable.
fn system_fonts_dir() -> Option<PathBuf> {
    std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("Fonts"))
}

/// A TrueType or OpenType file starts with one of these tags. Other data would break the font loader.
fn is_font(bytes: &[u8]) -> bool {
    matches!(bytes.get(..4), Some([0, 1, 0, 0] | b"true" | b"OTTO" | b"ttcf"))
}

/// Adds a font file from `dir` to the definitions. Returns `false` when it is missing or not a font.
fn add_face(fonts: &mut FontDefinitions, dir: Option<&Path>, file: &str, name: &str) -> bool {
    let Some(bytes) = dir.and_then(|d| std::fs::read(d.join(file)).ok()).filter(|b| is_font(b)) else {
        return false;
    };
    // Segoe UI sits low in its line. The shift puts the text on the centre line of icons and marks.
    let tweak = FontTweak { y_offset_factor: SEGOE_Y_OFFSET, ..FontTweak::default() };
    fonts.font_data.insert(name.to_string(), Arc::new(FontData::from_owned(bytes).tweak(tweak)));
    true
}

/// Segoe UI from `dir`. A face that does not load leaves the default egui fonts in its place, and
/// every family stays defined.
fn fonts(dir: Option<&Path>) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let regular = add_face(&mut fonts, dir, "segoeui.ttf", "segoe_regular");
    let semibold = add_face(&mut fonts, dir, "seguisb.ttf", "segoe_semibold");
    let chain = |face: Option<&str>| -> Vec<String> { face.map(String::from).into_iter().chain(fallback.iter().cloned()).collect() };
    fonts.families.insert(FontFamily::Proportional, chain(regular.then_some("segoe_regular")));
    let semibold_face = if semibold {
        Some("segoe_semibold")
    } else {
        regular.then_some("segoe_regular")
    };
    fonts.families.insert(semibold_family(), chain(semibold_face));
    fonts
}

fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::light();
    v.panel_fill = SURFACE;
    v.window_fill = WHITE;
    v.extreme_bg_color = WHITE;
    v.faint_bg_color = STRIPE_FILL;
    // The table paints its fills cell by cell, with square ends. The view paints the rows itself.
    v.table.striped = false;
    v.table.selected_row_fill = Some(Color32::TRANSPARENT);
    v.table.hovered_row_fill = Some(Color32::TRANSPARENT);
    v.hyperlink_color = ACCENT;
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(BUTTON_RADIUS + 1);
    v.window_shadow = soft_shadow();
    v.popup_shadow = soft_shadow();
    v.window_stroke = line();
    v.selection.bg_fill = SELECTED_FILL;
    v.selection.stroke = Stroke::new(1.0, ACCENT);

    let w = &mut v.widgets;
    for state in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        state.corner_radius = CornerRadius::same(BUTTON_RADIUS);
        state.expansion = 0.0;
    }
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.bg_stroke = line();
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.bg_fill = WHITE;
    w.inactive.weak_bg_fill = WHITE;
    w.inactive.bg_stroke = line();
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.hovered.bg_fill = HOVER_FILL;
    w.hovered.weak_bg_fill = HOVER_FILL;
    w.hovered.bg_stroke = line();
    w.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    w.active.bg_fill = SELECTED_FILL;
    w.active.weak_bg_fill = SELECTED_FILL;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.fg_stroke = Stroke::new(1.0, TEXT);
    w.open.bg_fill = HOVER_FILL;
    w.open.weak_bg_fill = HOVER_FILL;
    w.open.bg_stroke = line();
    w.open.fg_stroke = Stroke::new(1.0, TEXT);

    v.table.header_fill = Color32::TRANSPARENT;
    v.table.outer_stroke = Stroke::NONE;
    v.table.header_stroke = line();
    v.table.row_stroke = Stroke::NONE;
    v.table.column_stroke = Stroke::NONE;
    // No line between the columns until the pointer is on a column edge.
    v.table.resize_stroke = Some(Stroke::new(1.0, Color32::TRANSPARENT));
    v.table.cell_margin = Margin::symmetric(8, 2);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_font_folder_keeps_every_family_defined() {
        for dir in [None, Some(Path::new(r"Z:\no\such\folder"))] {
            let defs = fonts(dir);
            let default = FontDefinitions::default();
            assert_eq!(defs.families[&FontFamily::Proportional], default.families[&FontFamily::Proportional]);
            assert_eq!(defs.families[&semibold_family()], default.families[&FontFamily::Proportional]);
        }
    }

    #[test]
    fn a_file_that_is_no_font_is_not_loaded() {
        let dir = std::env::temp_dir().join("lsplus_theme_test_fonts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("segoeui.ttf"), b"not a font").unwrap();
        let defs = fonts(Some(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!defs.font_data.contains_key("segoe_regular"));
        assert!(defs.families.contains_key(&semibold_family()));
    }

    #[test]
    fn the_font_tags_are_checked() {
        assert!(is_font(&[0, 1, 0, 0, 9]));
        assert!(is_font(b"ttcf...."));
        assert!(!is_font(b"abc"));
        assert!(!is_font(b"<html>"));
    }
}
