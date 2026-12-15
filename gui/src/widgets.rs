//! Brutalist widgets: heavy borders, square corners, hard shadows.

use std::ops::Range;

use eframe::egui::{
    self, text::LayoutJob, Color32, CursorIcon, FontId, Frame, Margin, Painter, Rect, Response, RichText, Sense, Stroke, StrokeKind,
    TextFormat, Ui,
};
use lsplus::filter::{entry_type, extension, EntryType};

use crate::theme::{self, black_family, BLACK, BLUE, GREEN, RED, WHITE, YELLOW};

/// A framed block with a heavy border and a hard shadow.
pub fn block<R>(ui: &mut Ui, fill: Color32, shadow_px: i8, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(fill)
        .stroke(theme::border())
        .shadow(theme::shadow(shadow_px))
        .inner_margin(Margin::symmetric(14, 8))
        .show(ui, add)
        .inner
}

/// The frame of a text field.
pub fn field_frame() -> Frame {
    Frame::new().fill(WHITE).stroke(theme::border()).inner_margin(Margin::symmetric(10, 4))
}

/// Black text in the heavy face.
pub fn heavy(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).font(FontId::new(size, black_family())).color(color)
}

/// The `lsplus` wordmark in a black block.
pub fn wordmark(ui: &mut Ui, size: f32) {
    Frame::new().fill(BLACK).inner_margin(Margin::symmetric(12, 2)).show(ui, |ui| {
        ui.label(heavy("lsplus", size, YELLOW));
    });
}

/// A button with a fill color and a text color.
pub fn solid_button(ui: &mut Ui, text: &str, fill: Color32, fg: Color32) -> Response {
    let label = RichText::new(text).color(fg);
    ui.add(egui::Button::new(label).fill(fill).stroke(theme::border()).min_size(egui::vec2(0.0, 32.0)))
}

/// A button that opens a menu: a white block with a heavy border. `arrow` adds a down mark.
pub fn menu_block<R>(ui: &mut Ui, label: &str, height: f32, arrow: bool, content: impl FnOnce(&mut Ui) -> R) -> Response {
    let text = if arrow { format!("{label}    ") } else { label.to_string() };
    let text = RichText::new(text).font(FontId::new(15.0, black_family()));
    let button = egui::Button::new(text).fill(WHITE).stroke(theme::border()).min_size(egui::vec2(0.0, height));
    let (response, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, content);
    if arrow {
        let c = egui::pos2(response.rect.right() - 16.0, response.rect.center().y);
        let points = vec![c + egui::vec2(-5.0, -3.0), c + egui::vec2(5.0, -3.0), c + egui::vec2(0.0, 4.0)];
        ui.painter().add(egui::Shape::convex_polygon(points, BLACK, Stroke::NONE));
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
pub fn magnifier(ui: &mut Ui, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    paint_magnifier(ui.painter(), rect, color);
}

/// The small mark that removes a chip. Returns `true` on a click.
fn remove_mark(ui: &mut Ui) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), Sense::click());
    let stroke = Stroke::new(2.5, if response.hovered() { RED } else { BLACK });
    let r = rect.shrink(4.0);
    ui.painter().line_segment([r.left_top(), r.right_bottom()], stroke);
    ui.painter().line_segment([r.right_top(), r.left_bottom()], stroke);
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// A yellow filter chip with a remove mark. A text chip has an edit field for its value.
/// Returns `true` when the mark is clicked.
pub fn chip(ui: &mut Ui, label: &str, value: Option<(&mut String, &str)>, focus: bool) -> bool {
    let mut removed = false;
    Frame::new().fill(YELLOW).stroke(Stroke::new(2.5, BLACK)).inner_margin(Margin::symmetric(8, 2)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new(label).size(14.0));
            if let Some((text, hint)) = value {
                let edit = egui::TextEdit::singleline(text)
                    .id_salt(("chip", label))
                    .hint_text(hint)
                    .desired_width(84.0)
                    .frame(Frame::new().fill(WHITE).stroke(Stroke::new(2.0, BLACK)).inner_margin(Margin::symmetric(4, 1)));
                let response = ui.add(edit);
                if focus {
                    response.request_focus();
                }
            }
            removed = remove_mark(ui);
        });
    });
    removed
}

/// A group of exclusive options. The selected one is blue.
pub fn toggle_group<T: Copy + PartialEq>(ui: &mut Ui, current: &mut T, options: &[(T, &str)]) {
    let font = FontId::new(15.0, black_family());
    let mut outer: Option<egui::Rect> = None;
    ui.spacing_mut().item_spacing.x = 0.0;
    ui.horizontal(|ui| {
        for (n, (value, label)) in options.iter().enumerate() {
            let selected = *current == *value;
            let color = if selected { WHITE } else { BLACK };
            let galley = ui.painter().layout_no_wrap((*label).to_string(), font.clone(), color);
            let (rect, response) = ui.allocate_exact_size(egui::vec2(galley.size().x + 36.0, 32.0), Sense::click());
            let fill = if selected { BLUE } else if response.hovered() { YELLOW } else { WHITE };
            ui.painter().rect_filled(rect, 0.0, fill);
            if n > 0 {
                ui.painter().line_segment([rect.left_top(), rect.left_bottom()], theme::border());
            }
            ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
            if response.on_hover_cursor(CursorIcon::PointingHand).clicked() && !selected {
                *current = *value;
            }
            outer = Some(outer.map_or(rect, |o| o.union(rect)));
        }
    });
    if let Some(rect) = outer {
        ui.painter().rect_stroke(rect, 0.0, theme::border(), StrokeKind::Inside);
    }
}

/// How the type badge of an entry looks.
#[derive(Debug, PartialEq, Eq)]
pub struct BadgeStyle {
    pub label: String,
    pub fill: Color32,
    pub fg: Color32,
}

/// The badge for an entry: a type mark for links and folders, else the file extension.
pub fn badge_style(attrs: u32, name: &str) -> BadgeStyle {
    let (label, fill, fg) = match entry_type(attrs) {
        EntryType::Link => ("LNK".to_string(), WHITE, BLACK),
        EntryType::Dir => ("DIR".to_string(), BLACK, WHITE),
        EntryType::File => {
            let ext = extension(name).map(str::to_lowercase);
            let label = ext.as_deref().map_or_else(|| "---".to_string(), |e| e.chars().take(3).collect::<String>().to_uppercase());
            let (fill, fg) = match ext.as_deref() {
                Some("pdf") => (RED, WHITE),
                Some("xls" | "xlsx" | "xlsm" | "csv") => (GREEN, WHITE),
                _ => (WHITE, BLACK),
            };
            (label, fill, fg)
        }
    };
    BadgeStyle { label, fill, fg }
}

/// A small type badge.
pub fn badge(ui: &mut Ui, attrs: u32, name: &str) {
    let style = badge_style(attrs, name);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(32.0, 18.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, style.fill);
    ui.painter().rect_stroke(rect, 0.0, Stroke::new(1.5, BLACK), StrokeKind::Inside);
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, style.label, FontId::new(10.0, black_family()), style.fg);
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

/// The text with the match on a yellow background.
pub fn highlight_job(text: &str, hit: Option<Range<usize>>, font: &FontId, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    for segment in segments(text, hit) {
        let format = if segment.hit {
            TextFormat { font_id: font.clone(), color: BLACK, background: YELLOW, ..TextFormat::default() }
        } else {
            TextFormat { font_id: font.clone(), color, ..TextFormat::default() }
        };
        job.append(segment.text, 0.0, format);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsplus::index::attr;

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
    fn the_job_text_is_the_name_and_only_the_match_has_a_background() {
        let font = FontId::proportional(14.0);
        let job = highlight_job("annual_report.pdf", Some(7..13), &font, BLACK);
        assert_eq!(job.text, "annual_report.pdf");
        let marked: Vec<&str> =
            job.sections.iter().filter(|s| s.format.background == YELLOW).map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0]).collect();
        assert_eq!(marked, ["report"]);
    }

    #[test]
    fn badges_follow_the_type_then_the_extension() {
        let pdf = badge_style(attr::ARCHIVE, "Report_2026.PDF");
        assert_eq!((pdf.label.as_str(), pdf.fill), ("PDF", RED));
        let sheet = badge_style(attr::ARCHIVE, "q4.xlsx");
        assert_eq!((sheet.label.as_str(), sheet.fill), ("XLS", GREEN));
        assert_eq!(badge_style(attr::ARCHIVE, "Makefile").label, "---");
        assert_eq!(badge_style(attr::ARCHIVE, ".gitignore").label, "---", "a leading dot is no extension");
        assert_eq!(badge_style(attr::DIRECTORY, "src.pdf").label, "DIR", "a folder is a folder");
        assert_eq!(badge_style(attr::DIRECTORY | attr::REPARSE_POINT, "link").label, "LNK");
        assert_eq!(badge_style(attr::ARCHIVE, "a.ñandú").label, "ÑAN");
    }
}
