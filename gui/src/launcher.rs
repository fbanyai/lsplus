//! The quick launcher: a small window with the search field and the first results.

use eframe::egui::{
    self, text::{CCursor, CCursorRange}, Align, Frame, Id, Layout, Margin, Modifiers, RichText, Sense, Stroke, StrokeKind,
    TextEdit, Ui, UiBuilder, ViewportBuilder, ViewportCommand, ViewportId,
};

use crate::app::App;
use crate::theme::{self, black_family, semibold_family, BLACK, BLUE, PAPER, WHITE, YELLOW};
use crate::widgets::{self, badge, field_frame, heavy, highlight_job};

/// Results in the launcher.
const ROWS: usize = 8;
const ROW_HEIGHT: f32 = 34.0;
const WINDOW_SIZE: egui::Vec2 = egui::vec2(640.0, 420.0);

#[derive(Default)]
pub struct Launcher {
    pub open: bool,
    /// The search field takes the focus when the window opens.
    focus_pending: bool,
    /// The text is selected when the window opens, so typing replaces it.
    select_all: bool,
}

impl Launcher {
    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.focus_pending = true;
            self.select_all = true;
        }
    }
}

impl App {
    /// Shows the launcher window. The window exists while this is called in each pass.
    pub(crate) fn show_launcher(&mut self, ctx: &egui::Context) {
        let mut builder = ViewportBuilder::default()
            .with_title("lsplus launcher")
            .with_decorations(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(false)
            .with_inner_size(WINDOW_SIZE);
        if let Some(monitor) = ctx.input(|i| i.viewport().monitor_size) {
            builder = builder.with_position(((monitor - WINDOW_SIZE) / 2.0).to_pos2()).with_active(true);
        }
        ctx.show_viewport_immediate(ViewportId::from_hash_of("lsplus_launcher"), builder, |ui, _class| {
            self.launcher_ui(ui);
        });
    }

    fn launcher_ui(&mut self, ui: &mut Ui) {
        let visible = self.core.results.shown.min(ROWS);
        let (escape, up, down, reveal, open) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, egui::Key::Escape),
                i.consume_key(Modifiers::NONE, egui::Key::ArrowUp),
                i.consume_key(Modifiers::NONE, egui::Key::ArrowDown),
                i.consume_key(Modifiers::COMMAND, egui::Key::Enter),
                i.consume_key(Modifiers::NONE, egui::Key::Enter),
            )
        });
        if escape || ui.ctx().input(|i| i.viewport().close_requested()) {
            self.launcher.open = false;
        }
        if up {
            self.core.launcher_sel = self.core.launcher_sel.saturating_sub(1);
        }
        if down {
            self.core.launcher_sel = (self.core.launcher_sel + 1).min(visible.saturating_sub(1));
        }
        let sel = (self.core.launcher_sel < visible).then_some(self.core.launcher_sel);
        let frame = Frame::new().fill(PAPER).stroke(theme::border()).inner_margin(Margin::same(10));
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            self.launcher_header(ui);
            self.launcher_field(ui);
            self.launcher_rows(ui, visible);
            self.launcher_footer(ui);
        });
        // After the field, so that text typed in the same pass as Enter is in the query.
        // While the results are outdated, the open waits for the new results.
        if (reveal && self.activate(sel, true, true)) || (open && self.activate(sel, false, true)) {
            self.launcher.open = false;
        }
        self.request_rows(0..visible);
    }

    fn launcher_header(&mut self, ui: &mut Ui) {
        Frame::new().fill(YELLOW).stroke(Stroke::new(2.5, BLACK)).inner_margin(Margin::symmetric(8, 3)).show(ui, |ui| {
            ui.horizontal(|ui| {
                widgets::wordmark(ui, 18.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (rect, response) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), Sense::click());
                    ui.painter().rect_filled(rect, 0.0, if response.hovered() { theme::RED } else { WHITE });
                    ui.painter().rect_stroke(rect, 0.0, Stroke::new(2.5, BLACK), StrokeKind::Inside);
                    let cross = rect.shrink(8.0);
                    let stroke = Stroke::new(2.5, BLACK);
                    ui.painter().line_segment([cross.left_top(), cross.right_bottom()], stroke);
                    ui.painter().line_segment([cross.right_top(), cross.left_bottom()], stroke);
                    if response.on_hover_text("Hide").clicked() {
                        self.launcher.open = false;
                    }
                });
            });
        });
    }

    fn launcher_field(&mut self, ui: &mut Ui) {
        let id = Id::unique("launcher_search");
        field_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                widgets::magnifier(ui, 22.0, BLACK);
                let edit = TextEdit::singleline(&mut self.query.text)
                    .id(id)
                    .hint_text("Search")
                    .font(egui::FontId::new(20.0, black_family()))
                    .frame(Frame::NONE)
                    .desired_width(ui.available_width());
                let response = ui.add(edit);
                if self.launcher.focus_pending {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Focus);
                    response.request_focus();
                    self.launcher.focus_pending = !response.has_focus();
                }
                if self.launcher.select_all && response.has_focus() {
                    let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                    let end = CCursor::new(self.query.text.chars().count());
                    state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), end)));
                    state.store(ui.ctx(), id);
                    self.launcher.select_all = false;
                }
            });
        });
    }

    fn launcher_rows(&mut self, ui: &mut Ui, visible: usize) {
        let height = ROWS as f32 * ROW_HEIGHT;
        if visible == 0 {
            Frame::new().fill(WHITE).stroke(Stroke::new(2.5, BLACK)).show(ui, |ui| {
                ui.set_min_size(egui::vec2(ui.available_width(), height - 5.0));
                ui.centered_and_justified(|ui| ui.label(heavy(self.empty_text(), 20.0, BLACK)));
            });
            return;
        }
        let filter = self.core.filter.clone();
        let mut clicked = None;
        let mut opened = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        for index in 0..ROWS {
            let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
            let selected = self.core.launcher_sel == index && index < visible;
            ui.painter().rect_filled(rect, 0.0, if selected { BLUE } else { WHITE });
            ui.painter().rect_stroke(rect, 0.0, Stroke::new(1.5, BLACK), StrokeKind::Inside);
            let Some(item) = self.core.results.get(index).filter(|_| index < visible) else {
                continue;
            };
            let fg = if selected { WHITE } else { BLACK };
            let hit = filter.as_ref().and_then(|f| f.matcher.find(item.name()));
            let mut child = ui.new_child(
                UiBuilder::new().max_rect(rect.shrink2(egui::vec2(8.0, 2.0))).layout(Layout::left_to_right(Align::Center)),
            );
            badge(&mut child, item.attrs, item.name());
            child.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let font = egui::FontId::new(15.0, egui::FontFamily::Proportional);
                ui.add(egui::Label::new(highlight_job(item.name(), hit, &font, fg)).truncate());
                let dir = RichText::new(item.dir()).font(egui::FontId::new(12.0, semibold_family())).color(fg);
                ui.add(egui::Label::new(dir).truncate());
            });
            if response.clicked() {
                clicked = Some(index);
            }
            if response.double_clicked() {
                opened = Some(index);
            }
        }
        if let Some(index) = clicked {
            self.core.launcher_sel = index;
        }
        if let Some(index) = opened {
            self.open_row(index, false);
            self.launcher.open = false;
        }
    }

    fn launcher_footer(&mut self, ui: &mut Ui) {
        Frame::new().fill(YELLOW).stroke(Stroke::new(2.5, BLACK)).inner_margin(Margin::symmetric(10, 3)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Enter open | Ctrl+Enter reveal").size(14.0));
        });
    }
}
