//! The application state, the event loop work (`logic`) and the actions.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, ViewportCommand};
use lsplus::ntfs::sys::{fixed_drives, is_elevated, restart_elevated, shell_open, shell_reveal};

use crate::args::StartArgs;
use crate::config::{self, Config};
use crate::engine::{Engine, Event, Kind, Request};
use crate::launcher::Launcher;
use crate::query::QueryState;
use crate::results::SortKey;
use crate::session::{Message, Phase, SearchState, Session};
use crate::theme;
use crate::tray::{Command, Tray};

/// A search starts this long after the last change of the query (MFT mode).
const DEBOUNCE: Duration = Duration::from_millis(120);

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
    tray: Tray,
    quitting: bool,
    picker: Option<Receiver<Option<PathBuf>>>,
    pub(crate) focus_search: bool,
    pub(crate) chip_focus: Option<&'static str>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, args: StartArgs) -> Self {
        theme::install(&cc.egui_ctx);
        let loaded = config::open();
        let mut config = loaded.config;
        let mut notices: Vec<String> = loaded.message.into_iter().collect();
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
            tray,
            quitting: false,
            picker: None,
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
        self.poll_tray(ctx);
        self.handle_close(ctx);

        self.sync_query();
        if self.kind() == Some(Kind::Mft) {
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
                Command::ShowMain => {
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    self.focus_search = true;
                }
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
        self.scope = PathBuf::from(scope);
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
        match restart_elevated() {
            Ok(()) => {
                self.quitting = true;
                self.ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Err(e) => self.error(format!("Cannot restart as administrator: {e}")),
        }
    }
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
