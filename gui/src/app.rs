//! The application state, the event loop work (`logic`) and the actions.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, ViewportCommand};
use lsplus::filter::{entry_type, EntryType};
use lsplus::ntfs::sys::{fixed_drives, is_elevated, restart_elevated, shell_move, shell_open, shell_recycle, shell_reveal};
use lsplus::output::Item;

use crate::args::StartArgs;
use crate::config::{self, Config};
use crate::engine::{Engine, Event, Kind, Request};
use crate::icons::Icons;
use crate::instance::{Guard, Message as InstanceMessage};
use crate::launcher::Launcher;
use crate::query::QueryState;
use crate::restricted::{default_notices, env_var, Restricted};
use crate::results::SortKey;
use crate::selection::Plan;
use crate::session::{Message, Phase, SearchState, Session};
use crate::theme;
use crate::tray::{Command, Tray};

/// A search starts this long after the last change of the query (MFT mode).
const DEBOUNCE: Duration = Duration::from_millis(120);

/// How a move or a delete ended.
enum FileOpEnd {
    /// The user cancelled a dialog: nothing ran.
    Cancelled,
    /// The job was refused before it ran: nothing changed.
    Refused(String),
    /// The job ran. It can have changed the disk, also when it failed or was cancelled.
    Ran { text: String, error: bool },
}

pub struct App {
    pub(crate) ctx: egui::Context,
    config: Config,
    config_path: Option<PathBuf>,
    pub(crate) scope: PathBuf,
    pub(crate) query: QueryState,
    seen_query: QueryState,
    engine: Engine,
    /// What the UI knows about the search: results, selection, state.
    pub(crate) core: Session,
    /// Events from the threads of the walk-mode sorts.
    local_events: Receiver<Event>,
    local_sender: Sender<Event>,
    pub(crate) elevated: bool,
    pub(crate) launcher: Launcher,
    pub(crate) icons: Icons,
    /// The text of the selection bar, with the selection revision that it is for.
    pub(crate) selection_text: Option<(u64, String)>,
    tray: Tray,
    quitting: bool,
    /// The lock of the one running GUI. `None` when the lock cannot be used.
    instance: Option<Guard>,
    /// Messages from later instances.
    instance_events: Option<Receiver<InstanceMessage>>,
    picker: Option<Receiver<Option<PathBuf>>>,
    /// The running move or delete.
    file_op: Option<Receiver<FileOpEnd>>,
    /// The paths that Move and Delete refuse.
    pub(crate) restricted: Arc<Restricted>,
    /// The path of the row that the open context menu belongs to.
    pub(crate) menu_path: Option<String>,
    pub(crate) focus_search: bool,
    pub(crate) chip_focus: Option<&'static str>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        args: StartArgs,
        mut instance: Option<Guard>,
        instance_notice: Option<String>,
    ) -> Self {
        theme::install(&cc.egui_ctx);
        let loaded = config::open();
        let mut config = loaded.config;
        let mut notices: Vec<String> = loaded.message.into_iter().chain(instance_notice).collect();
        notices.extend(default_notices(env_var));
        let instance_ctx = cc.egui_ctx.clone();
        let instance_events = instance.as_mut().map(|guard| guard.listen(move || instance_ctx.request_repaint()));
        let first_start = config.scope.is_none();
        let saved = config.scope.clone().unwrap_or_else(|| {
            fixed_drives().into_iter().next().unwrap_or_else(|| {
                notices.push("No fixed drive found: searching the current folder".into());
                std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
            })
        });
        config.scope = Some(saved.clone());
        // A PATH argument is the scope for this run only: `config.scope` keeps the saved one.
        let scope = PathBuf::from(args.path.map_or(saved, |p| p.to_string_lossy().into_owned()));
        let has_pattern = args.pattern.is_some();
        let query = QueryState { mode: config.mode, text: args.pattern.unwrap_or_default(), ..QueryState::default() };
        let tray = Tray::start(&cc.egui_ctx, &config.hotkey);
        notices.extend(tray.problems.iter().cloned());

        let engine = Engine::start(cc.egui_ctx.clone());
        engine.send(Request::SetScope { scope_id: 1, path: scope.clone() });
        let mut core = Session::new(1);
        core.stale = has_pattern;
        core.last_change = has_pattern.then(Instant::now);
        core.autostart = has_pattern;
        core.notices = notices;
        core.message = args.error.map(|text| Message { text, error: true });
        let (local_sender, local_events) = mpsc::channel();
        let restricted = Arc::new(Restricted::new(&config.restricted_trees, &config.restricted_entries));
        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            engine,
            config,
            config_path: loaded.path,
            scope,
            seen_query: query.clone(),
            query,
            core,
            local_events,
            local_sender,
            elevated: is_elevated(),
            launcher: Launcher::default(),
            icons: Icons::default(),
            selection_text: None,
            tray,
            quitting: false,
            instance,
            instance_events,
            picker: None,
            file_op: None,
            restricted,
            menu_path: None,
            focus_search: true,
            chip_focus: None,
        };
        if first_start {
            app.save_config();
        }
        app
    }

    pub(crate) fn kind(&self) -> Option<Kind> {
        self.core.kind()
    }

    /// `true` when a change of the query starts a search. An elevated process loads the index of
    /// the volume, and a search during the load shows the matches so far.
    pub(crate) fn searches_while_typing(&self) -> bool {
        match self.kind() {
            Some(kind) => kind == Kind::Mft,
            None => self.elevated,
        }
    }

    pub(crate) fn error(&mut self, text: impl Into<String>) {
        self.core.error(text);
    }

    fn save_config(&mut self) {
        let Some(path) = &self.config_path else {
            return;
        };
        if let Err(e) = self.config.save(path) {
            self.error(format!("{e:#}"));
        }
    }

    /// Sends the requests of the session to the worker and starts its sort jobs.
    fn flush(&mut self) {
        for request in self.core.outbox.drain(..) {
            self.engine.send(request);
        }
        for job in self.core.sort_jobs.drain(..) {
            let (sender, ctx) = (self.local_sender.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                let _ = sender.send(job.run());
                ctx.request_repaint();
            });
        }
    }

    // ---- event loop work -------------------------------------------------------------------

    /// Runs on every pass, also while the main window is hidden.
    pub(crate) fn pump(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.engine.events.try_recv() {
            self.core.on_event(event, &self.query);
        }
        while let Ok(event) = self.local_events.try_recv() {
            self.core.on_event(event, &self.query);
        }
        self.poll_picker();
        self.poll_file_op();
        self.poll_tray(ctx);
        self.poll_instance(ctx);
        self.handle_close(ctx);

        self.sync_query();
        if self.searches_while_typing() {
            if let Some(changed) = self.core.last_change {
                let wait = DEBOUNCE.saturating_sub(changed.elapsed());
                if wait.is_zero() {
                    self.start_search();
                } else {
                    ctx.request_repaint_after(wait);
                }
            }
        }
        if !self.launcher.open {
            self.core.pending_open = None;
        }
        if let Some((index, reveal)) = self.core.take_ready_open() {
            self.open_row(index, reveal);
            self.launcher.open = false;
        }
        if matches!(self.core.phase, Phase::Loading { .. }) || matches!(self.core.state, SearchState::Running { .. }) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.flush();
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        let close = ctx.input(|i| i.viewport().close_requested());
        if close && !self.quitting && self.tray.has_icon() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
    }

    fn poll_tray(&mut self, ctx: &egui::Context) {
        let commands: Vec<Command> = self.tray.commands().collect();
        for command in commands {
            match command {
                Command::ShowMain => self.raise_window(ctx),
                Command::ToggleLauncher => {
                    self.launcher.toggle();
                    if self.launcher.open {
                        self.core.launcher_sel = 0;
                        // A hidden root window runs no `ui` pass. This asks for one, so that the
                        // launcher window can open.
                        ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
                    }
                }
                Command::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
    }

    fn raise_window(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.focus_search = true;
    }

    /// A later start hands over its arguments. The folder is the scope for this run only. The
    /// sender is not trusted: it can set only the scope and the query text.
    fn poll_instance(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.instance_events else {
            return;
        };
        let messages: Vec<InstanceMessage> = rx.try_iter().collect();
        for message in messages {
            self.raise_window(ctx);
            let scope = message.path.filter(|p| is_drive_path(p)).filter(|p| p.is_dir()).filter(|p| *p != self.scope);
            let has_pattern = message.pattern.is_some();
            if let Some(pattern) = message.pattern {
                self.query.text = pattern;
            }
            if let Some(scope) = scope {
                // Walk mode starts the search after the new scope is ready.
                self.core.autostart = has_pattern;
                self.switch_scope(scope);
            } else if has_pattern {
                match self.core.phase {
                    Phase::Loading { .. } => self.core.autostart = true,
                    // Walk mode waits for Enter otherwise. MFT mode searches after the debounce.
                    Phase::Ready(Kind::Walk) => {
                        self.sync_query();
                        self.start_search();
                    }
                    Phase::Ready(Kind::Mft) => {}
                }
            }
        }
    }

    fn poll_picker(&mut self) {
        let Some(rx) = &self.picker else {
            return;
        };
        match rx.try_recv() {
            Ok(picked) => {
                self.picker = None;
                if let Some(path) = picked {
                    self.set_scope(path.to_string_lossy().into_owned());
                }
            }
            Err(TryRecvError::Disconnected) => self.picker = None,
            Err(TryRecvError::Empty) => {}
        }
    }

    // ---- search ----------------------------------------------------------------------------

    /// Notes a change of the query and saves a new pattern mode.
    fn sync_query(&mut self) {
        if self.core.sync_query(&self.query, &mut self.seen_query) && self.config.mode != self.query.mode {
            self.config.mode = self.query.mode;
            self.save_config();
        }
    }

    /// Starts the search for the current query, and cancels the running one.
    pub(crate) fn start_search(&mut self) {
        self.core.start_search(&self.query);
    }

    /// Enter or Ctrl+Enter on `row`. The launcher defers the open while its results are outdated.
    /// The main window ignores it then, because its selection belongs to the old results.
    /// Returns `true` when a row was opened.
    pub(crate) fn activate(&mut self, row: Option<usize>, reveal: bool, defer: bool) -> bool {
        // A change typed in the same pass is seen first, so that the open waits for its search.
        self.sync_query();
        let Some(index) = self.core.activate(&self.query, row, reveal, defer) else {
            return false;
        };
        self.open_row(index, reveal);
        true
    }

    pub(crate) fn click_sort(&mut self, key: SortKey) {
        self.core.click_sort(key);
    }

    /// A click on a row: the cursor goes there, and the row joins or leaves the selection.
    pub(crate) fn click_row(&mut self, index: usize, ctrl: bool, shift: bool) {
        self.core.click_row(index, ctrl, shift);
        self.focus_search = true;
    }

    pub(crate) fn request_rows(&mut self, wanted: impl Iterator<Item = usize>) {
        self.core.request_rows(wanted);
    }

    pub(crate) fn move_selection(&mut self, delta: isize) {
        self.core.move_selection(delta);
    }

    // ---- row actions -----------------------------------------------------------------------

    pub(crate) fn open_row(&mut self, index: usize, reveal: bool) {
        let Some(item) = self.core.results.get(index) else {
            self.error("The row is not loaded yet");
            return;
        };
        let path = PathBuf::from(&item.path);
        let result = if reveal { shell_reveal(&path) } else { shell_open(&path) };
        if let Err(e) = result {
            self.error(e.to_string());
        }
    }

    /// Opens the folder that holds the row.
    pub(crate) fn open_folder(&mut self, index: usize) {
        let Some(item) = self.core.results.get(index) else {
            self.error("The row is not loaded yet");
            return;
        };
        if let Err(e) = shell_open(Path::new(item.dir())) {
            self.error(e.to_string());
        }
    }

    /// Makes the folder of the row the scope and searches again there.
    pub(crate) fn search_in_folder(&mut self, index: usize) {
        match self.core.results.get(index).map(|item| row_folder(item).to_string()) {
            Some(folder) => self.set_scope(folder),
            None => self.error("The row is not loaded yet"),
        }
    }

    /// Not while the index loads: the rows of the load do not follow a change on the disk.
    pub(crate) fn file_op_enabled(&self) -> bool {
        self.file_op.is_none() && self.kind().is_some()
    }

    /// `true` when the row at `index` is still the entry that the context menu opened on.
    pub(crate) fn menu_row_is(&self, index: usize) -> bool {
        same_entry(self.core.results.get(index), self.menu_path.as_deref())
    }

    /// The entries for a row action: the whole selection when the row is in it, else the row alone.
    fn action_entries(&mut self, index: usize) -> Option<Vec<(String, u32)>> {
        let Some(item) = self.core.results.get(index) else {
            self.error("The row is not loaded yet");
            return None;
        };
        if self.core.selection.contains(&item.path) {
            Some(self.core.selection.entries())
        } else {
            Some(vec![(item.path.clone(), item.attrs)])
        }
    }

    pub(crate) fn move_row(&mut self, index: usize) {
        if let Some(entries) = self.action_entries(index) {
            self.move_entries(&entries);
        }
    }

    pub(crate) fn delete_row(&mut self, index: usize) {
        if let Some(entries) = self.action_entries(index) {
            self.delete_entries(&entries);
        }
    }

    pub(crate) fn move_selected(&mut self) {
        let entries = self.core.selection.entries();
        self.move_entries(&entries);
    }

    pub(crate) fn delete_selected(&mut self) {
        let entries = self.core.selection.entries();
        self.delete_entries(&entries);
    }

    /// The plan for `entries`. `None` when a job runs, or when the plan has no target.
    fn plan_for(&mut self, entries: &[(String, u32)]) -> Option<Plan> {
        if self.file_op.is_some() {
            return None;
        }
        let plan = Plan::build(entries, &self.restricted);
        if plan.targets.is_empty() {
            let skipped = plan.skipped_text().map(|t| format!(" Skipped: {t}.")).unwrap_or_default();
            self.error(format!("Nothing to move or delete.{skipped}"));
            return None;
        }
        Some(plan)
    }

    /// Asks for a destination folder, then moves the entries there.
    fn move_entries(&mut self, entries: &[(String, u32)]) {
        let Some(plan) = self.plan_for(entries) else {
            return;
        };
        let restricted = self.restricted.clone();
        let title = match plan.targets.as_slice() {
            [one] => format!("Move {} to this folder", one.display()),
            many => format!("Move {} entries to this folder", many.len()),
        };
        self.run_file_op(move || {
            let Some(dest) = rfd::FileDialog::new().set_title(title).pick_folder() else {
                return FileOpEnd::Cancelled;
            };
            let dest = match plan.resolve_destination(&dest, &restricted) {
                Ok(dest) => dest,
                Err(problem) => return FileOpEnd::Refused(problem),
            };
            ran(&plan, "Moved", shell_move(&plan.targets, &dest))
        });
    }

    /// Asks for a confirmation, then sends the entries to the Recycle Bin.
    fn delete_entries(&mut self, entries: &[(String, u32)]) {
        let Some(plan) = self.plan_for(entries) else {
            return;
        };
        self.run_file_op(move || {
            let answer = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("Delete")
                .set_description(plan.delete_prompt())
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer != rfd::MessageDialogResult::Yes {
                return FileOpEnd::Cancelled;
            }
            ran(&plan, "Deleted", shell_recycle(&plan.targets))
        });
    }

    /// Runs `op` on its own thread, because its dialogs and a long move block. One job runs at a time.
    fn run_file_op(&mut self, op: impl FnOnce() -> FileOpEnd + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(op());
            ctx.request_repaint();
        });
        self.file_op = Some(rx);
    }

    /// After a move or a delete, the search runs again, so that the rows show the disk.
    fn poll_file_op(&mut self) {
        let Some(rx) = &self.file_op else {
            return;
        };
        match rx.try_recv() {
            Ok(end) => {
                self.file_op = None;
                match end {
                    FileOpEnd::Cancelled => {}
                    FileOpEnd::Refused(text) => self.error(text),
                    FileOpEnd::Ran { text, error } => {
                        self.core.selection.clear();
                        // This request goes out before the search of `start_search`.
                        self.engine.send(Request::DiskChanged);
                        self.start_search();
                        // A new search clears the message, so this one comes after it.
                        self.core.message = Some(Message { text, error });
                    }
                }
            }
            Err(TryRecvError::Disconnected) => self.file_op = None,
            Err(TryRecvError::Empty) => {}
        }
    }

    pub(crate) fn copy_path(&mut self, index: usize) {
        match self.core.results.get(index) {
            Some(item) => self.ctx.copy_text(item.path.clone()),
            None => self.error("The row is not loaded yet"),
        }
    }

    // ---- scope and elevation ---------------------------------------------------------------

    pub(crate) fn set_scope(&mut self, scope: String) {
        if Path::new(&scope) == self.scope {
            return;
        }
        self.config.scope = Some(scope.clone());
        self.save_config();
        self.switch_scope(PathBuf::from(scope));
    }

    /// Searches in `scope` without saving it.
    fn switch_scope(&mut self, scope: PathBuf) {
        self.scope = scope;
        // One worker handles the requests in order, and the last scope request wins.
        let scope_id = self.core.scope_id + 1;
        self.core.reset_for_scope(scope_id, &self.query);
        self.engine.send(Request::SetScope { scope_id, path: self.scope.clone() });
    }

    pub(crate) fn browse_enabled(&self) -> bool {
        self.picker.is_none()
    }

    pub(crate) fn browse_scope(&mut self) {
        if self.picker.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new().set_title("Choose the folder to search").pick_folder();
            let _ = tx.send(picked);
            ctx.request_repaint();
        });
        self.picker = Some(rx);
    }

    /// Starts this program again with the administrator right and ends this process.
    pub(crate) fn restart_as_admin(&mut self) {
        // The new copy must find the lock free, else it hands over and exits.
        if let Some(guard) = &mut self.instance {
            guard.release();
        }
        match restart_elevated() {
            Ok(()) => {
                self.quitting = true;
                self.ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Err(e) => {
                self.error(format!("Cannot restart as administrator: {e}"));
                if let Some(Err(e)) = self.instance.as_mut().map(Guard::retake) {
                    self.error(format!("Cannot hold the single-instance lock again: {e}"));
                }
            }
        }
    }
}

/// The end of a job that ran: the text for the status bar.
fn ran(plan: &Plan, verb: &str, result: Result<bool, impl std::fmt::Display>) -> FileOpEnd {
    match result {
        Ok(true) => FileOpEnd::Ran { text: plan.done_text(verb), error: false },
        Ok(false) => FileOpEnd::Ran { text: "Cancelled: some entries may already be done".to_string(), error: false },
        Err(e) => FileOpEnd::Ran { text: plan.failed_text(&e.to_string()), error: true },
    }
}

/// `true` for a path that starts with a drive letter, a colon and a backslash. A UNC, `\\?\`,
/// device or relative path is no drive path: it must not reach the file system.
fn is_drive_path(path: &Path) -> bool {
    matches!(path.to_string_lossy().as_bytes(), [d, b':', b'\\', ..] if d.is_ascii_alphabetic())
}

/// The folder to search from a row: the row itself for a directory, else the folder that holds it.
fn row_folder(item: &Item) -> &str {
    if entry_type(item.attrs) == EntryType::Dir {
        &item.path
    } else {
        item.dir()
    }
}

/// `true` when `item` is the entry with the path `opened`.
fn same_entry(item: Option<&Item>, opened: Option<&str>) -> bool {
    matches!((item, opened), (Some(item), Some(path)) if item.path == path)
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show_main(ui);
        if self.launcher.open {
            self.show_launcher(&ui.ctx().clone());
        }
        self.flush();
        if self.query != self.seen_query {
            // `logic` sees the change in the next pass.
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use lsplus::index::attr;

    use super::*;

    #[test]
    fn the_folder_of_a_row_is_the_directory_itself_or_the_parent_of_a_file() {
        let dir = Item::new(r"C:\Users\Admin".into(), attr::DIRECTORY, None);
        assert_eq!(row_folder(&dir), r"C:\Users\Admin");
        let file = Item::new(r"C:\Users\Admin\notes.txt".into(), 0, None);
        assert_eq!(row_folder(&file), r"C:\Users\Admin");
        let root_file = Item::new(r"C:\pagefile.sys".into(), 0, None);
        assert_eq!(row_folder(&root_file), r"C:\", "a drive root keeps its backslash");
        // A link to a directory is not followed: the search starts in the folder that holds it.
        let link = Item::new(r"C:\Users\All Users".into(), attr::DIRECTORY | attr::REPARSE_POINT, None);
        assert_eq!(row_folder(&link), r"C:\Users");
    }

    #[test]
    fn a_hand_over_path_must_be_a_drive_path() {
        for ok in [r"C:\x", r"d:\Projetos\a b", r"C:\"] {
            assert!(is_drive_path(Path::new(ok)), "{ok}");
        }
        for bad in [r"\\host\share", r"\\?\C:\x", r"\\?\UNC\host\share", "C:x", r"x\y", r"\\.\pipe\x", "", "C:", "1:\\x"] {
            assert!(!is_drive_path(Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn a_menu_action_needs_the_entry_that_the_menu_opened_on() {
        let a = Item::new(r"C:\a.txt".into(), 0, None);
        let b = Item::new(r"C:\b.txt".into(), 0, None);
        assert!(same_entry(Some(&a), Some(r"C:\a.txt")));
        assert!(!same_entry(Some(&b), Some(r"C:\a.txt")), "the rows moved");
        assert!(!same_entry(None, Some(r"C:\a.txt")), "the row is not loaded");
        assert!(!same_entry(Some(&a), None), "no menu was opened");
    }
}
