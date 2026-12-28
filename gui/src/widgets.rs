//! Fluent widgets: rounded pills, soft borders, accent buttons and the fallback type tiles.

use std::ops::Range;

use eframe::egui::{
    self, text::LayoutJob, Align, Color32, ColorImage, CursorIcon, FontId, Frame, Margin, Painter, Pos2, Rect, Response,
    RichText, Sense, Shape, Stroke, TextFormat, TextureHandle, TextureOptions, Ui,
};
use lsplus::filter::{entry_type, extension, EntryType};

use crate::theme::{
    self, semibold_family, ACCENT, ACCENT_HOVER, BUTTON_RADIUS, CHIP_FILL, FIELD_BORDER, FIELD_RADIUS, FILE_FILL, FILE_TEXT,
    FOLDER_FILL, FOLDER_TEXT, GREEN, LINK_FILL, LINK_TEXT, PILL_RADIUS, RED, TEXT, TEXT_MUTED, WHITE,
};

/// The frame of a text field: white, rounded, with an accent border.
pub fn field_frame() -> Frame {
    Frame::new()
        .fill(WHITE)
        .stroke(Stroke::new(FIELD_BORDER, ACCENT))
        .corner_radius(FIELD_RADIUS)
        .inner_margin(Margin::symmetric(12, 8))
}

/// Text in the semibold face.
pub fn semibold(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).font(FontId::new(size, semibold_family())).color(color)
}

/// The lsplus logo as RGBA pixels, larger than the mark so that it stays sharp on a scaled
/// display. `docs/logo/logo.png` is the source of the file.
const MARK_PIXELS: &[u8] = include_bytes!("../assets/icon-64.rgba");
const MARK_PIXEL_SIZE: usize = 64;

/// The texture of the logo. The context keeps it after the first call.
fn mark_texture(ctx: &egui::Context) -> TextureHandle {
    let id = egui::Id::unique("lsplus_mark");
    if let Some(texture) = ctx.data(|data| data.get_temp::<TextureHandle>(id)) {
        return texture;
    }
    let image = ColorImage::from_rgba_unmultiplied([MARK_PIXEL_SIZE, MARK_PIXEL_SIZE], MARK_PIXELS);
    let texture = ctx.load_texture("lsplus mark", image, TextureOptions::LINEAR);
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

/// The app mark (the lsplus logo) and the `lsplus` name.
pub fn wordmark(ui: &mut Ui, mark_size: f32, text_size: f32) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(mark_size, mark_size), Sense::hover());
        let texture = mark_texture(ui.ctx());
        let all = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        ui.painter().image(texture.id(), rect, all, Color32::WHITE);
        ui.label(semibold("lsplus", text_size, TEXT));
    });
}

/// How a button looks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// An accent fill with white text.
    Primary,
    /// A white fill with a soft border.
    Secondary,
    /// A white fill with red text and a red border.
    Danger,
}

/// A rounded button of the given kind.
pub fn button(ui: &mut Ui, text: &str, kind: ButtonKind) -> Response {
    ui.scope(|ui| {
        let label = match kind {
            ButtonKind::Primary => {
                let w = &mut ui.visuals_mut().widgets;
                for (state, fill) in [(&mut w.inactive, ACCENT), (&mut w.hovered, ACCENT_HOVER), (&mut w.active, ACCENT_HOVER)] {
                    state.weak_bg_fill = fill;
                    state.bg_stroke = Stroke::NONE;
                }
                RichText::new(text).color(WHITE)
            }
            ButtonKind::Secondary => RichText::new(text).color(TEXT),
            ButtonKind::Danger => {
                let w = &mut ui.visuals_mut().widgets;
                for state in [&mut w.inactive, &mut w.hovered, &mut w.active] {
                    state.bg_stroke = Stroke::new(1.0, RED);
                }
                RichText::new(text).color(RED)
            }
        };
        ui.add(egui::Button::new(label).min_size(egui::vec2(0.0, 30.0)))
    })
    .inner
}

/// A small chevron around `c` that points up or down.
pub fn paint_chevron(painter: &Painter, c: Pos2, up: bool, color: Color32) {
    let tip = if up { -2.0 } else { 2.0 };
    let stroke = Stroke::new(1.3, color);
    painter.line_segment([c + egui::vec2(-4.0, -tip), c + egui::vec2(0.0, tip)], stroke);
    painter.line_segment([c + egui::vec2(0.0, tip), c + egui::vec2(4.0, -tip)], stroke);
}

/// A pill that opens a menu. `arrow` adds a chevron.
pub fn menu_pill<R>(ui: &mut Ui, label: &str, arrow: bool, content: impl FnOnce(&mut Ui) -> R) -> Response {
    let text = if arrow { format!("{label}    ") } else { label.to_string() };
    let button = egui::Button::new(semibold(text, 14.0, TEXT))
        .fill(CHIP_FILL)
        .stroke(theme::line())
        .corner_radius(PILL_RADIUS)
        .min_size(egui::vec2(0.0, 32.0));
    let (response, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, content);
    if arrow {
        let c = egui::pos2(response.rect.right() - 16.0, response.rect.center().y);
        paint_chevron(ui.painter(), c, false, TEXT);
    }
    response
}

/// Paints the magnifier icon in `rect`.
pub fn paint_magnifier(painter: &Painter, rect: Rect, color: Color32) {
    let size = rect.width().min(rect.height());
    let stroke = Stroke::new(size * 0.12, color);
    let radius = size * 0.3;
    let center = rect.left_top() + egui::vec2(size * 0.42, size * 0.42);
    painter.circle_stroke(center, radius, stroke);
    let dir = egui::vec2(1.0, 1.0).normalized();
    painter.line_segment([center + dir * radius, rect.left_top() + egui::vec2(size * 0.94, size * 0.94)], stroke);
}

/// The magnifier icon as a widget.
pub fn magnifier(ui: &mut Ui, size: f32, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), Sense::click());
    paint_magnifier(ui.painter(), rect, if response.hovered() { ACCENT } else { color });
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// A small round "x" button. The caller reads the click from the response.
pub fn cross_button(ui: &mut Ui, size: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), Sense::click());
    if response.hovered() {
        ui.painter().circle_filled(rect.center(), size / 2.0, theme::HOVER_FILL);
    }
    let stroke = Stroke::new(1.5, if response.hovered() { RED } else { TEXT_MUTED });
    let r = rect.shrink(size * 0.3);
    ui.painter().line_segment([r.left_top(), r.right_bottom()], stroke);
    ui.painter().line_segment([r.right_top(), r.left_bottom()], stroke);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// A filter chip with a remove mark. A text chip has an edit field for its value.
/// Returns `true` when the mark is clicked.
pub fn chip(ui: &mut Ui, label: &str, value: Option<(&mut String, &str)>, focus: bool) -> bool {
    let mut removed = false;
    Frame::new().fill(CHIP_FILL).stroke(theme::line()).corner_radius(PILL_RADIUS).inner_margin(Margin::symmetric(12, 3)).show(ui, |ui| {
        // The chip is as high as the other pills of its row.
        ui.spacing_mut().interact_size.y = 24.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(semibold(label, 14.0, TEXT));
            if let Some((text, hint)) = value {
                let edit = egui::TextEdit::singleline(text)
                    .id_salt(("chip", label))
                    .hint_text(hint)
                    .desired_width(84.0)
                    .frame(Frame::new().fill(WHITE).stroke(theme::line()).corner_radius(PILL_RADIUS).inner_margin(Margin::symmetric(8, 1)));
                let response = ui.add(edit);
                if focus {
                    response.request_focus();
                }
            }
            removed = cross_button(ui, 18.0).clicked();
        });
    });
    removed
}

/// A pill group of exclusive options. The selected one is a filled accent pill.
pub fn toggle_group<T: Copy + PartialEq>(ui: &mut Ui, current: &mut T, options: &[(T, &str)]) {
    let font = FontId::new(14.0, semibold_family());
    let background = ui.painter().add(Shape::Noop);
    let mut outer: Option<Rect> = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.horizontal(|ui| {
            for (value, label) in options {
                let selected = *current == *value;
                let color = if selected { WHITE } else { TEXT };
                let galley = ui.painter().layout_no_wrap((*label).to_string(), font.clone(), color);
                let (rect, response) = ui.allocate_exact_size(egui::vec2(galley.size().x + 28.0, 32.0), Sense::click());
                if selected {
                    ui.painter().rect_filled(rect.shrink(3.0), PILL_RADIUS, ACCENT);
                } else if response.hovered() {
                    ui.painter().rect_filled(rect.shrink(3.0), PILL_RADIUS, theme::HOVER_FILL);
                }
                // Rounded down, as the labels of the pills beside the group are.
                ui.painter().galley((rect.center() - galley.size() / 2.0).floor(), galley, color);
                if response.on_hover_cursor(CursorIcon::PointingHand).clicked() && !selected {
                    *current = *value;
                }
                outer = Some(outer.map_or(rect, |o| o.union(rect)));
            }
        });
    });
    if let Some(rect) = outer {
        let pill = egui::epaint::RectShape::new(rect, PILL_RADIUS, WHITE, theme::line(), egui::StrokeKind::Inside);
        ui.painter().set(background, pill);
    }
}

/// How the type tile of an entry looks.
#[derive(Debug, PartialEq, Eq)]
pub struct BadgeStyle {
    pub label: String,
    pub fill: Color32,
    pub fg: Color32,
}

/// The tile for an entry: a type mark for links and folders, else the file extension.
pub fn badge_style(attrs: u32, name: &str) -> BadgeStyle {
    let (label, fill, fg) = match entry_type(attrs) {
        EntryType::Link => ("LNK".to_string(), LINK_FILL, LINK_TEXT),
        EntryType::Dir => ("DIR".to_string(), FOLDER_FILL, FOLDER_TEXT),
        EntryType::File => {
            let ext = extension(name).map(str::to_lowercase);
            let label = ext.as_deref().map_or_else(|| "---".to_string(), |e| e.chars().take(3).collect::<String>().to_uppercase());
            let (fill, fg) = match ext.as_deref() {
                Some("pdf") => (RED, WHITE),
                Some("xls" | "xlsx" | "xlsm" | "csv") => (GREEN, WHITE),
                _ => (FILE_FILL, FILE_TEXT),
            };
            (label, fill, fg)
        }
    };
    BadgeStyle { label, fill, fg }
}

/// A small rounded type tile.
pub fn badge(ui: &mut Ui, attrs: u32, name: &str) {
    let style = badge_style(attrs, name);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(30.0, 22.0), Sense::hover());
    ui.painter().rect_filled(rect, BUTTON_RADIUS, style.fill);
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, style.label, FontId::new(10.0, semibold_family()), style.fg);
}

/// A piece of text, with a flag for the matched part.
#[derive(Debug, PartialEq, Eq)]
pub struct Segment<'a> {
    pub text: &'a str,
    pub hit: bool,
}

/// Splits `text` around the matched byte range. A range that is empty, past the end or not on
/// char boundaries gives the whole text with no match.
pub fn segments(text: &str, hit: Option<Range<usize>>) -> Vec<Segment<'_>> {
    let valid = hit.filter(|r| r.start < r.end && text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
    let Some(r) = valid else {
        return if text.is_empty() { Vec::new() } else { vec![Segment { text, hit: false }] };
    };
    [(&text[..r.start], false), (&text[r.clone()], true), (&text[r.end..], false)]
        .into_iter()
        .filter(|(t, _)| !t.is_empty())
        .map(|(text, hit)| Segment { text, hit })
        .collect()
}

/// The text with the match in semibold accent blue.
pub fn highlight_job(text: &str, hit: Option<Range<usize>>, font: &FontId, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    for segment in segments(text, hit) {
        let format = if segment.hit {
            TextFormat { font_id: FontId::new(font.size, semibold_family()), color: ACCENT, ..TextFormat::default() }
        } else {
            TextFormat { font_id: font.clone(), color, ..TextFormat::default() }
        };
        // As for a plain label, so that the text sits on the same line as the other cells.
        let format = TextFormat { valign: Align::Center, ..format };
        job.append(segment.text, 0.0, format);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsplus::index::attr;

    #[test]
    fn the_mark_file_has_the_size_of_the_texture_and_cut_corners() {
        assert_eq!(MARK_PIXELS.len(), MARK_PIXEL_SIZE * MARK_PIXEL_SIZE * 4);
        assert_eq!(MARK_PIXELS[3], 0, "the first corner is transparent");
        let center = (MARK_PIXEL_SIZE / 2 * MARK_PIXEL_SIZE + 2) * 4;
        assert_eq!(MARK_PIXELS[center + 3], 255, "the left edge of the tile is opaque");
    }

    fn parts(text: &str, hit: Option<Range<usize>>) -> Vec<(&str, bool)> {
        segments(text, hit).into_iter().map(|s| (s.text, s.hit)).collect()
    }

    #[test]
    fn a_match_in_the_middle_gives_three_segments() {
        assert_eq!(parts("annual_report.pdf", Some(7..13)), [("annual_", false), ("report", true), (".pdf", false)]);
    }

    #[test]
    fn a_match_at_the_edges_has_no_empty_segment() {
        assert_eq!(parts("report.pdf", Some(0..6)), [("report", true), (".pdf", false)]);
        assert_eq!(parts("my_report", Some(3..9)), [("my_", false), ("report", true)]);
        assert_eq!(parts("report", Some(0..6)), [("report", true)]);
    }

    #[test]
    fn no_range_gives_the_whole_text() {
        assert_eq!(parts("file.txt", None), [("file.txt", false)]);
        assert!(parts("", None).is_empty());
    }

    #[test]
    fn a_non_ascii_name_splits_on_char_boundaries() {
        // "Übersicht_ñandú.pdf": "Ü" is 2 bytes, so "bersicht" starts at byte 2.
        let name = "Übersicht_ñandú.pdf";
        let start = name.find("ñandú").unwrap();
        let end = start + "ñandú".len();
        assert_eq!(parts(name, Some(start..end)), [("Übersicht_", false), ("ñandú", true), (".pdf", false)]);
        assert_eq!(parts("日本語レポート.txt", Some(9..21)), [("日本語", false), ("レポート", true), (".txt", false)]);
    }

    #[test]
    fn a_range_inside_a_char_or_past_the_end_is_ignored() {
        assert_eq!(parts("Übung", Some(1..3)), [("Übung", false)], "byte 1 is inside the first char");
        assert_eq!(parts("abc", Some(1..9)), [("abc", false)]);
        assert_eq!(parts("abc", Some(2..2)), [("abc", false)], "an empty range is no match");
        let reversed = Range { start: 2, end: 1 };
        assert_eq!(parts("abc", Some(reversed)), [("abc", false)]);
    }

    #[test]
    fn the_job_text_is_the_name_and_only_the_match_is_accent_and_semibold() {
        let font = FontId::proportional(14.0);
        let job = highlight_job("annual_report.pdf", Some(7..13), &font, TEXT);
        assert_eq!(job.text, "annual_report.pdf");
        let marked: Vec<&str> = job
            .sections
            .iter()
            .filter(|s| s.format.color == ACCENT && s.format.font_id.family == semibold_family())
            .map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(marked, ["report"]);
        assert!(job.sections.iter().all(|s| s.format.background == Color32::TRANSPARENT), "no highlight background");
    }

    #[test]
    fn badges_follow_the_type_then_the_extension() {
        let pdf = badge_style(attr::ARCHIVE, "Report_2026.PDF");
        assert_eq!((pdf.label.as_str(), pdf.fill), ("PDF", RED));
        let sheet = badge_style(attr::ARCHIVE, "q4.xlsx");
        assert_eq!((sheet.label.as_str(), sheet.fill), ("XLS", GREEN));
        assert_eq!(badge_style(attr::ARCHIVE, "notes.txt").fill, FILE_FILL);
        assert_eq!(badge_style(attr::ARCHIVE, "Makefile").label, "---");
        assert_eq!(badge_style(attr::ARCHIVE, ".gitignore").label, "---", "a leading dot is no extension");
        let dir = badge_style(attr::DIRECTORY, "src.pdf");
        assert_eq!((dir.label.as_str(), dir.fill), ("DIR", FOLDER_FILL), "a folder is a folder");
        let link = badge_style(attr::DIRECTORY | attr::REPARSE_POINT, "link");
        assert_eq!((link.label.as_str(), link.fill), ("LNK", LINK_FILL));
        assert_eq!(badge_style(attr::ARCHIVE, "a.ñandú").label, "ÑAN");
    }
}
