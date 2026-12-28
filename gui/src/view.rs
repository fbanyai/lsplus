//! The main window.

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Id, Layout, Margin, Modifiers, RichText, Sense, Shape, Stroke, TextEdit, Ui,
};
use egui_extras::{Column, TableBuilder};
use lsplus::filter::{now_filetime, EntryType};
use lsplus::ntfs::sys::fixed_drives;
use lsplus::output::{human_size, ls_time, Item};

use crate::app::App;
use crate::engine::Kind;
use crate::format::{elapsed, group_thousands, human_count};
use crate::query::PatternMode;
use crate::results::SortKey;
use crate::session::{Phase, SearchState};
use crate::theme::{
    self, semibold_family, ACCENT, HOVER_FILL, RED, SELECTED_FILL, STRIPE_FILL, SURFACE, TEXT, TEXT_MUTED, WHITE,
};
use crate::widgets::{
    self, button, chip, cross_button, field_frame, highlight_job, menu_pill, paint_chevron, semibold, toggle_group, ButtonKind,
};

const ROW_HEIGHT: f32 = 28.0;
const HEADER_HEIGHT: f32 = 32.0;
const SCOPE_LABEL_MAX: usize = 26;
/// The size of the clear mark in the search field.
const CLEAR_SIZE: f32 = 22.0;
/// Extra space at the left of the Name column, so that its content is clear of the row end.
const NAME_INDENT: f32 = 6.0;
/// Corner radius of a row fill.
const ROW_RADIUS: u8 = 6;

/// The scope text for the scope button: long paths keep their end.
fn scope_label(scope: &str) -> String {
    let count = scope.chars().count();
    if count <= SCOPE_LABEL_MAX {
        return scope.to_string();
    }
    let tail: String = scope.chars().skip(count - (SCOPE_LABEL_MAX - 3)).collect();
    format!("...{tail}")
}

impl App {
    pub(crate) fn show_main(&mut self, ui: &mut Ui) {
        let title = Frame::new().fill(SURFACE).inner_margin(Margin::symmetric(16, 10));
        egui::Panel::top("title").frame(title).show_separator_line(false).show(ui, |ui| self.title_bar(ui));
        let status = Frame::new().fill(SURFACE).inner_margin(Margin::symmetric(16, 8));
        egui::Panel::bottom("status").frame(status).show(ui, |ui| self.status_bar(ui));
        // The bar is always there: a bar that appears on the first click of a double-click would
        // move under the pointer, and the second click would hit one of its buttons.
        let summary = Frame::new().fill(WHITE).inner_margin(Margin::symmetric(16, 8));
        egui::Panel::bottom("selection").frame(summary).show(ui, |ui| self.selection_bar(ui));
        let body = Frame::new().fill(SURFACE).inner_margin(Margin { left: 16, right: 16, top: 0, bottom: 8 });
        egui::CentralPanel::default().frame(body).show(ui, |ui| {
            self.search_row(ui);
            self.chip_row(ui);
            ui.add_space(4.0);
            self.results_area(ui);
        });
    }

    fn title_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            widgets::wordmark(ui, 26.0, 18.0);
            if !self.elevated {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let restart = button(ui, "Restart as administrator", ButtonKind::Primary);
                    if restart.on_hover_text("Run as administrator to search with the MFT engine").clicked() {
                        self.restart_as_admin();
                    }
                });
            }
        });
    }

    fn search_row(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let id = Id::unique("main_search");
            let focused = ui.memory(|m| m.has_focus(id));
            field_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    // The mouse way to start a search: walk mode searches only on a command.
                    let search = widgets::magnifier(ui, 20.0, TEXT_MUTED).on_hover_text("Search").clicked();
                    if focused {
                        self.search_keys(ui);
                    }
                    let edit = TextEdit::singleline(&mut self.query.text)
                        .id(id)
                        .hint_text("Search")
                        .font(FontId::new(18.0, semibold_family()))
                        .frame(Frame::NONE)
                        .align(Align2::LEFT_CENTER)
                        // The field takes all the width but the room for the clear mark.
                        .desired_width(ui.available_width() - CLEAR_SIZE - ui.spacing().item_spacing.x);
                    let response = ui.add(edit);
                    if self.focus_search {
                        response.request_focus();
                        self.focus_search = false;
                    }
                    if cross_button(ui, CLEAR_SIZE).on_hover_text("Clear").clicked() {
                        self.query.text.clear();
                    }
                    // Not while the engine is unknown: a walk must not start on its own then.
                    if search && (self.kind().is_some() || self.searches_while_typing()) {
                        self.start_search();
                    }
                });
            });
        });
    }

    /// Keys while the search field has the focus. They are consumed before the field sees them.
    fn search_keys(&mut self, ui: &mut Ui) {
        let (up, down, reveal, open) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, egui::Key::ArrowUp),
                i.consume_key(Modifiers::NONE, egui::Key::ArrowDown),
                i.consume_key(Modifiers::COMMAND, egui::Key::Enter),
                i.consume_key(Modifiers::NONE, egui::Key::Enter),
            )
        });
        if up {
            self.move_selection(-1);
        }
        if down {
            self.move_selection(1);
        }
        // The selection belongs to the old results while a search is due: Enter is ignored then.
        if reveal {
            self.activate(self.core.selected, true, false);
        }
        if open {
            self.activate(self.core.selected, false, false);
        }
    }

    fn scope_menu(&mut self, ui: &mut Ui) {
        let label = scope_label(&self.scope.to_string_lossy());
        menu_pill(ui, &label, true, |ui| {
            for drive in fixed_drives() {
                if ui.button(&drive).clicked() {
                    self.set_scope(drive);
                    ui.close();
                }
            }
            ui.separator();
            if ui.add_enabled(self.browse_enabled(), egui::Button::new("Browse folder...")).clicked() {
                self.browse_scope();
                ui.close();
            }
        })
        .on_hover_text("Search scope");
    }

    /// The scope, the filter chips, the mode switch and its hint.
    fn chip_row(&mut self, ui: &mut Ui) {
        let focus = self.chip_focus.take();
        ui.horizontal_wrapped(|ui| {
            self.scope_menu(ui);
            if let Some(kind) = self.query.entry_type {
                let label = match kind {
                    EntryType::File => "type: file",
                    EntryType::Dir => "type: directory",
                    EntryType::Link => "type: link",
                };
                if chip(ui, label, None, false) {
                    self.query.entry_type = None;
                }
            }
            text_chip(ui, "ext:", "pdf, xlsx", &mut self.query.ext, focus == Some("ext"));
            text_chip(ui, "size:", "+10M", &mut self.query.size, focus == Some("size"));
            text_chip(ui, "newer:", "7d", &mut self.query.newer, focus == Some("newer"));
            text_chip(ui, "older:", "2026-01-01", &mut self.query.older, focus == Some("older"));
            if self.query.hidden && chip(ui, "hidden", None, false) {
                self.query.hidden = false;
            }
            if self.query.full_path && chip(ui, "full path", None, false) {
                self.query.full_path = false;
            }
            self.add_filter_menu(ui);
            ui.add_space(8.0);
            toggle_group(ui, &mut self.query.mode, &PatternMode::ALL);
            if let Some(error) = &self.core.filter_error {
                ui.label(RichText::new(error.to_string()).color(RED));
            } else if self.kind() == Some(Kind::Walk) {
                let text = if self.core.stale { "Press Enter to search" } else { "Enter starts a search" };
                ui.label(RichText::new(text).color(TEXT_MUTED));
            }
        });
    }

    fn add_filter_menu(&mut self, ui: &mut Ui) {
        menu_pill(ui, "+ filter", false, |ui| {
            let q = &mut self.query;
            let mut choice = None;
            for (label, kind) in [("Type: file", EntryType::File), ("Type: directory", EntryType::Dir), ("Type: link", EntryType::Link)] {
                if ui.button(label).clicked() {
                    q.entry_type = Some(kind);
                    choice = Some(());
                }
            }
            for (label, slot, name) in [
                ("Extensions", &mut q.ext, "ext"),
                ("Size", &mut q.size, "size"),
                ("Newer than", &mut q.newer, "newer"),
                ("Older than", &mut q.older, "older"),
            ] {
                if ui.button(label).clicked() {
                    slot.get_or_insert_with(String::new);
                    self.chip_focus = Some(name);
                    choice = Some(());
                }
            }
            if ui.button("Include hidden").clicked() {
                q.hidden = true;
                choice = Some(());
            }
            if ui.button("Match full path").clicked() {
                q.full_path = true;
                choice = Some(());
            }
            if choice.is_some() {
                ui.close();
            }
        });
    }

    /// What to say in place of the results.
    pub(crate) fn empty_text(&self) -> &'static str {
        match (&self.core.phase, &self.core.state) {
            (Phase::Loading { .. }, _) => "Loading index...",
            (_, SearchState::Running { .. }) => "Searching...",
            (_, SearchState::Done { .. }) => "No matches",
            (_, SearchState::Idle) if self.core.filter_error.is_some() => "Fix the filter to search",
            (Phase::Ready(Kind::Walk), SearchState::Idle) if self.core.stale => "Press Enter to search",
            (_, SearchState::Idle) => "Type to search",
        }
    }

    fn results_area(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap();
        self.table(ui);
        if self.core.results.shown == 0 {
            // The header stays. The text sits in the body below it.
            let at = egui::pos2(area.center().x, area.top() + HEADER_HEIGHT + 70.0);
            let font = FontId::new(18.0, semibold_family());
            ui.painter().text(at, Align2::CENTER_CENTER, self.empty_text(), font, TEXT_MUTED);
        }
    }

    fn table(&mut self, ui: &mut Ui) {
        let shown = self.core.results.shown;
        let selected = self.core.selected;
        let sort = self.core.sort;
        let filter = self.core.filter.clone();
        let file_ops = self.file_op_enabled();
        let (ctrl, shift) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
        let all_selected = self.core.all_selected();
        let some_selected = !self.core.selection.is_empty();
        let mut toggle_all = false;
        let now = now_filetime();
        // A row fill covers all the columns, so it cannot be painted cell by cell.
        let table_x = ui.available_rect_before_wrap().x_range();
        let mut builder = TableBuilder::new(ui)
            .id_salt("results")
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::initial(360.0).at_least(140.0).clip(true).resizable(true))
            .column(Column::initial(320.0).at_least(100.0).clip(true).resizable(true))
            .column(Column::initial(90.0).at_least(60.0).clip(true).resizable(true))
            .column(Column::remainder().at_least(110.0).clip(true));
        if let Some(index) = self.core.scroll_to.take() {
            builder = builder.scroll_to_row(index, None);
        }

        let mut visible = Vec::new();
        let mut header_click = None;
        let mut clicked = None;
        let mut action: Option<(usize, RowAction)> = None;
        let mut from_menu = false;
        let mut menu_opened = None;
        let results = &self.core.results;
        let icons = &mut self.icons;
        let selection = &self.core.selection;
        let restricted = &self.restricted;
        builder
            .header(HEADER_HEIGHT, |mut header| {
                for key in [SortKey::Name, SortKey::Path, SortKey::Size, SortKey::Modified] {
                    let (_, response) = header.col(|ui| {
                        if key == SortKey::Name {
                            ui.add_space(NAME_INDENT);
                            let hint = if all_selected { "Clear the selection" } else { "Select all" };
                            toggle_all |= select_box(ui, all_selected, some_selected).on_hover_text(hint).clicked();
                        }
                        header_cell(ui, key, sort);
                    });
                    if response.clicked() {
                        header_click = Some(key);
                    }
                }
            })
            .body(|body| {
                body.rows(ROW_HEIGHT, shown, |mut row| {
                    let index = row.index();
                    visible.push(index);
                    let is_cursor = selected == Some(index);
                    let is_selected = results.get(index).is_some_and(|item| selection.contains(&item.path));
                    // The place for the row fill, below the content of the row.
                    let mut fill = None;
                    match results.get(index) {
                        Some(item) => {
                            let hit = filter.as_ref().and_then(|f| f.matcher.find(item.name()));
                            row.col(|ui| {
                                fill = Some((ui.painter().clone(), ui.painter().add(Shape::Noop)));
                                if is_cursor {
                                    // The keyboard cursor: a thin accent bar at the left edge of the row.
                                    let cell = ui.max_rect();
                                    let bar = egui::Rect::from_center_size(
                                        egui::pos2(cell.left() + 2.0, cell.center().y),
                                        egui::vec2(3.0, cell.height() - 14.0),
                                    );
                                    ui.painter().rect_filled(bar, 2.0, ACCENT);
                                }
                                ui.add_space(NAME_INDENT);
                                icons.show(ui, item.attrs, item.name());
                                let font = FontId::new(14.0, egui::FontFamily::Proportional);
                                ui.add(egui::Label::new(highlight_job(item.name(), hit, &font, TEXT)).truncate());
                            });
                            let (_, path_cell) = row.col(|ui| {
                                ui.add(egui::Label::new(secondary(item.dir())).truncate());
                            });
                            if path_cell.on_hover_cursor(egui::CursorIcon::PointingHand).double_clicked() {
                                action = Some((index, RowAction::OpenFolder));
                            }
                            row.col(|ui| {
                                ui.label(secondary(&size_text(item)));
                            });
                            row.col(|ui| {
                                ui.label(secondary(&time_text(item, now)));
                            });
                        }
                        None => {
                            for _ in 0..4 {
                                row.col(|_| {});
                            }
                        }
                    }
                    let response = row.response();
                    if let Some((mut painter, slot)) = fill {
                        if let Some(color) = row_fill(is_selected, response.hovered(), index) {
                            // Half a point at the top and the bottom leaves a gap between two rows.
                            let x = table_x.intersection(response.rect.x_range());
                            let rect = egui::Rect::from_x_y_ranges(x, response.rect.y_range()).shrink2(egui::vec2(0.0, 0.5));
                            let clip = egui::Rect::from_x_y_ranges(x, painter.clip_rect().y_range());
                            painter.set_clip_rect(clip);
                            painter.set(slot, egui::epaint::RectShape::filled(rect, ROW_RADIUS, color));
                        }
                    }
                    if response.clicked() {
                        clicked = Some(index);
                    }
                    // A double-click on the path column opens the folder, not the entry.
                    if response.double_clicked() && action.is_none() {
                        action = Some((index, RowAction::Open));
                    }
                    if response.secondary_clicked() {
                        // `None` for a row that is not loaded: the path of an older menu must not stay.
                        menu_opened = Some(results.get(index).map(|item| item.path.clone()));
                    }
                    response.context_menu(|ui| {
                        // A row of the selection acts on the whole selection: the plan skips the
                        // restricted entries. A row alone is blocked when it is restricted.
                        let single = results.get(index).filter(|item| !selection.contains(&item.path));
                        let block = single.and_then(|item| restricted.source_block(&item.path));
                        for (label, choice, enabled) in [
                            ("Open", RowAction::Open, true),
                            ("Open folder", RowAction::OpenFolder, true),
                            ("Reveal in Explorer", RowAction::Reveal, true),
                            ("Copy path", RowAction::Copy, true),
                            ("Search in this folder", RowAction::SearchHere, true),
                            ("Move to...", RowAction::Move, file_ops),
                            ("Delete", RowAction::Delete, file_ops),
                        ] {
                            let blocked = block.as_ref().filter(|_| matches!(choice, RowAction::Move | RowAction::Delete));
                            let response = ui.add_enabled(enabled && blocked.is_none(), egui::Button::new(label));
                            let response = match blocked {
                                Some(path) => response.on_disabled_hover_text(format!("Restricted: {path}")),
                                None => response,
                            };
                            if response.clicked() {
                                action = Some((index, choice));
                                from_menu = true;
                                ui.close();
                            }
                        }
                    });
                });
            });

        if let Some(path) = menu_opened {
            self.menu_path = path;
        }
        // The rows can change while the menu is open. The menu then sits on a different entry.
        if from_menu && action.is_some_and(|(index, _)| !self.menu_row_is(index)) {
            self.error("The results changed: open the menu again");
            action = None;
        }

        self.request_rows(visible.into_iter());
        if let Some(key) = header_click {
            self.click_sort(key);
        }
        if let Some(index) = clicked {
            self.click_row(index, ctrl, shift);
        }
        if toggle_all {
            self.core.toggle_all();
        }
        match action {
            Some((index, RowAction::Open)) => self.open_row(index, false),
            Some((index, RowAction::Reveal)) => self.open_row(index, true),
            Some((index, RowAction::Copy)) => self.copy_path(index),
            Some((index, RowAction::OpenFolder)) => self.open_folder(index),
            Some((index, RowAction::SearchHere)) => self.search_in_folder(index),
            Some((index, RowAction::Move)) => self.move_row(index),
            Some((index, RowAction::Delete)) => self.delete_row(index),
            None => {}
        }
    }

    /// The summary of the selected rows, with the batch buttons.
    fn selection_bar(&mut self, ui: &mut Ui) {
        let selection = &self.core.selection;
        let some = !selection.is_empty();
        // The text reads each member: build it only when the selection changes.
        let revision = selection.revision();
        if self.selection_text.as_ref().map(|(r, _)| *r) != Some(revision) {
            let text = if some {
                selection.summary().text(selection.restricted_count(&self.restricted))
            } else {
                "No selection".to_string()
            };
            self.selection_text = Some((revision, text));
        }
        let text = self.selection_text.as_ref().map(|(_, text)| text.clone()).unwrap_or_default();
        let file_ops = self.file_op_enabled() && some;
        ui.horizontal(|ui| {
            ui.label(semibold(text, 14.0, if some { TEXT } else { TEXT_MUTED }));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled_ui(some, |ui| button(ui, "Clear", ButtonKind::Secondary)).inner.clicked() {
                    self.core.selection.clear();
                }
                ui.add_enabled_ui(file_ops, |ui| {
                    if button(ui, "Delete", ButtonKind::Danger).clicked() {
                        self.delete_selected();
                    }
                    if button(ui, "Move to...", ButtonKind::Secondary).clicked() {
                        self.move_selected();
                    }
                });
            });
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let mut parts = Vec::new();
        match &self.core.phase {
            Phase::Loading { since } => parts.push(format!("Loading index... {}", elapsed(since.elapsed()))),
            Phase::Ready(kind) => parts.push(kind.name().to_string()),
        }
        if self.kind() == Some(Kind::Mft) && !self.core.journal_active {
            parts.push("the USN journal is not active: the index does not update".to_string());
        }
        if self.core.entries > 0 {
            parts.push(format!("{} entries", human_count(self.core.entries)));
        }
        let total = self.core.results.total;
        if matches!(self.core.state, SearchState::Idle) {
            parts.push("no search yet".to_string());
        } else {
            let mut text = format!("{} {}", group_thousands(total), if total == 1 { "match" } else { "matches" });
            if total > self.core.results.shown as u64 && self.core.results.shown > 0 {
                text.push_str(&format!(" (first {} shown)", group_thousands(self.core.results.shown as u64)));
            }
            parts.push(text);
        }
        match &self.core.state {
            SearchState::Running { since } => parts.push(format!("searching {}", elapsed(since.elapsed()))),
            SearchState::Done { elapsed: time } => parts.push(elapsed(*time)),
            SearchState::Idle => {}
        }
        ui.horizontal(|ui| {
            info_mark(ui);
            for (n, part) in parts.iter().enumerate() {
                if n > 0 {
                    bar(ui);
                }
                ui.label(RichText::new(part).size(14.0).color(TEXT));
            }
            if let Some(message) = &self.core.message {
                bar(ui);
                let color = if message.error { RED } else { TEXT };
                ui.label(semibold(&message.text, 13.0, color));
            }
            for notice in &self.core.notices {
                bar(ui);
                ui.label(RichText::new(notice).size(13.0).color(TEXT_MUTED));
            }
        });
    }
}

#[derive(Clone, Copy)]
enum RowAction {
    Open,
    Reveal,
    Copy,
    OpenFolder,
    SearchHere,
    Move,
    Delete,
}

fn text_chip(ui: &mut Ui, label: &str, hint: &str, slot: &mut Option<String>, focus: bool) {
    if let Some(value) = slot.as_mut() {
        if chip(ui, label, Some((value, hint)), focus) {
            *slot = None;
        }
    }
}

fn secondary(text: &str) -> RichText {
    RichText::new(text).color(TEXT)
}

/// The fill of a row: the selection wins over the pointer, and the pointer over the stripe of
/// every second row.
fn row_fill(selected: bool, hovered: bool, index: usize) -> Option<Color32> {
    if selected {
        Some(SELECTED_FILL)
    } else if hovered {
        Some(HOVER_FILL)
    } else {
        (index % 2 == 1).then_some(STRIPE_FILL)
    }
}

/// A circle with an "i": the mark at the start of the status bar.
fn info_mark(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::hover());
    let stroke = Stroke::new(1.2, TEXT_MUTED);
    let c = rect.center();
    ui.painter().circle_stroke(c, 7.0, stroke);
    ui.painter().circle_filled(c + egui::vec2(0.0, -2.6), 0.9, TEXT_MUTED);
    ui.painter().line_segment([c + egui::vec2(0.0, -0.4), c + egui::vec2(0.0, 3.4)], stroke);
}

/// A thin vertical bar between the parts of the status bar.
fn bar(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(1.0, 14.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, theme::LINE);
}

fn size_text(item: &Item) -> String {
    item.file_size().map(human_size).unwrap_or_default()
}

fn time_text(item: &Item, now: i64) -> String {
    item.meta.map(|m| ls_time(m.mtime, now)).unwrap_or_default()
}

/// The box in the table header: a check mark when all rows are selected, a dash for some rows.
fn select_box(ui: &mut Ui, all: bool, some: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::click());
    let painter = ui.painter();
    if all || some {
        painter.rect_filled(rect, 3.0, ACCENT);
        let stroke = Stroke::new(1.6, WHITE);
        let c = rect.center();
        if all {
            painter.line_segment([c + egui::vec2(-4.0, 0.0), c + egui::vec2(-1.2, 3.0)], stroke);
            painter.line_segment([c + egui::vec2(-1.2, 3.0), c + egui::vec2(4.2, -3.2)], stroke);
        } else {
            painter.line_segment([c + egui::vec2(-4.0, 0.0), c + egui::vec2(4.0, 0.0)], stroke);
        }
    } else {
        let color = if response.hovered() { ACCENT } else { TEXT_MUTED };
        painter.rect_stroke(rect.shrink(0.5), 3.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn header_cell(ui: &mut Ui, key: SortKey, sort: Option<crate::results::Sort>) {
    ui.label(semibold(key.label(), 13.0, TEXT));
    if let Some(s) = sort.filter(|s| s.key == key) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), Sense::hover());
        paint_chevron(ui.painter(), rect.center(), s.ascending, TEXT_MUTED);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_scopes_are_kept() {
        assert_eq!(scope_label(r"D:\"), r"D:\");
        assert_eq!(scope_label(r"D:\Projetos\Tools"), r"D:\Projetos\Tools");
    }

    #[test]
    fn long_scopes_keep_their_end_and_stay_within_the_limit() {
        let label = scope_label(r"D:\Projetos\Tools\lsplus\gui\assets\fonts\more\folders");
        assert!(label.starts_with("...") && label.ends_with(r"fonts\more\folders"));
        assert_eq!(label.chars().count(), SCOPE_LABEL_MAX);
    }

    #[test]
    fn long_scopes_with_non_ascii_names_do_not_cut_a_char() {
        let label = scope_label(r"D:\Documentos\Relatorios de gestao\Analise de dados\Relatorio final anual");
        assert_eq!(label.chars().count(), SCOPE_LABEL_MAX);
        let wide = scope_label(&format!(r"D:\{}", "\u{65e5}\u{672c}\u{8a9e}".repeat(20)));
        assert_eq!(wide.chars().count(), SCOPE_LABEL_MAX);
    }
}
