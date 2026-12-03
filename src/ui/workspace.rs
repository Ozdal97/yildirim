//! Ana pencere: tüm panelleri, sekmeleri ve eylemleri bir araya getirir.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, Theme, ThemeMode, TitleBar,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, PathPromptOptions,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    px, rgb,
};
use tokio::sync::mpsc;

use crate::actions::*;
use crate::app_state::AppState;
use crate::db::Driver;
use crate::lsp::{LspEvent, LspManager, language_for_path};
use crate::ui::connection_form::{ConnectionForm, ConnectionFormEvent};
use crate::ui::db_panel::{DbPanel, DbPanelEvent};
use crate::ui::file_editor::{FileEditor, FileEditorEvent};
use crate::ui::location_list::{LocationEntry, LocationEvent, LocationList, SearchPanel, Severity};
use crate::ui::project_panel::{ProjectEvent, ProjectPanel, file_icon};
use crate::ui::quick_open::{QuickOpen as QuickOpenView, QuickOpenEvent};
use crate::ui::sql_console::{ConsoleEvent, SqlConsole};
use crate::ui::table_view::{RedisKeyView, TableView, TableViewEvent};
use crate::ui::terminal::{TerminalEvent, TerminalView};

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeftPanel {
    Project,
    Database,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BottomTab {
    Problems,
    Search,
    Usages,
    Terminal,
}

#[derive(Clone)]
enum TabContent {
    File(Entity<FileEditor>),
    Console(Entity<SqlConsole>),
    Table(Entity<TableView>),
    RedisKey(Entity<RedisKeyView>),
}

struct Tab {
    id: u64,
    content: TabContent,
    _subscription: Subscription,
}

pub struct Workspace {
    focus_handle: FocusHandle,
    project_root: Option<PathBuf>,
    git_branch: Option<String>,
    left: Option<LeftPanel>,
    project_panel: Entity<ProjectPanel>,
    db_panel: Entity<DbPanel>,
    tabs: Vec<Tab>,
    active: Option<usize>,
    next_tab_id: u64,
    console_counter: usize,
    bottom_open: bool,
    bottom_tab: BottomTab,
    search_panel: Entity<SearchPanel>,
    usages: Entity<LocationList>,
    terminals: Vec<(Entity<TerminalView>, Subscription)>,
    active_terminal: usize,
    terminal_counter: usize,
    problems: Entity<LocationList>,
    diagnostics: HashMap<PathBuf, Vec<lsp_types::Diagnostic>>,
    lsp: LspManager,
    lsp_progress: HashMap<&'static str, String>,
    file_cache: Option<Arc<Vec<PathBuf>>>,
    status: SharedString,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let project_panel = cx.new(|cx| ProjectPanel::new(window, cx));
        let db_panel = cx.new(|cx| DbPanel::new(window, cx));
        let search_panel = cx.new(|cx| SearchPanel::new(window, cx));
        let usages =
            cx.new(|_| LocationList::new("Bir sembol üzerinde ⌥F7 ile kullanımlarını bulun"));
        let problems = cx.new(|_| LocationList::new("Sorun yok"));

        let (tx, mut rx) = mpsc::unbounded_channel::<LspEvent>();
        let lsp = LspManager::new(tx);

        // Dil sunucusu olaylarını arayüz iş parçacığında işle.
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                if this
                    .update(cx, |this, cx| this.on_lsp_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let mut subs = vec![
            cx.subscribe_in(&project_panel, window, |this, _, event: &ProjectEvent, window, cx| match event {
                ProjectEvent::OpenFile(path) => this.open_file(path.clone(), None, window, cx),
                ProjectEvent::OpenFolder => this.prompt_open_folder(window, cx),
                ProjectEvent::Renamed { from, to } => {
                    this.file_cache = None;
                    if let Some(ix) = this.find_file_tab(from, cx) {
                        this.close_tab_at(ix, cx);
                        this.open_file(to.clone(), None, window, cx);
                    }
                }
                ProjectEvent::Deleted(path) => {
                    this.file_cache = None;
                    let to_close: Vec<usize> = this
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| matches!(&t.content, TabContent::File(f) if f.read(cx).path.starts_with(path)))
                        .map(|(i, _)| i)
                        .rev()
                        .collect();
                    for ix in to_close {
                        this.close_tab_at(ix, cx);
                    }
                }
            }),
            cx.subscribe_in(&db_panel, window, |this, _, event: &DbPanelEvent, window, cx| match event {
                DbPanelEvent::NewConnection => this.open_connection_dialog(None, window, cx),
                DbPanelEvent::OpenProject(path) => {
                    this.set_project(Some(path.clone()), window, cx);
                    this.left = Some(LeftPanel::Project);
                }
                DbPanelEvent::EditConnection(id) => this.open_connection_dialog(Some(id.clone()), window, cx),
                DbPanelEvent::OpenConsole { conn_id, database, schema, sql } => {
                    this.new_console(Some(conn_id.clone()), database.clone(), schema.clone(), sql.clone(), window, cx)
                }
                DbPanelEvent::OpenTable { conn_id, database, schema, table, kind } => {
                    this.open_table(conn_id.clone(), database.clone(), schema.clone(), table.clone(), *kind, window, cx)
                }
                DbPanelEvent::OpenRedisKey { conn_id, database, key } => {
                    this.open_redis_key(conn_id.clone(), database.clone(), key.clone(), window, cx)
                }
            }),
            cx.subscribe_in(&search_panel, window, |this, _, event: &LocationEvent, window, cx| {
                let LocationEvent::Open { path, line, column } = event;
                this.open_file(path.clone(), Some((*line, *column)), window, cx);
            }),
            cx.subscribe_in(&usages, window, |this, _, event: &LocationEvent, window, cx| {
                let LocationEvent::Open { path, line, column } = event;
                this.open_file(path.clone(), Some((*line, *column)), window, cx);
            }),
            cx.subscribe_in(&problems, window, |this, _, event: &LocationEvent, window, cx| {
                let LocationEvent::Open { path, line, column } = event;
                this.open_file(path.clone(), Some((*line, *column)), window, cx);
            }),
        ];

        // Pencere öne gelince diskte değişen dosyaları yenile.
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                for tab in &this.tabs {
                    if let TabContent::File(f) = &tab.content {
                        f.update(cx, |f, cx| f.reload_if_changed(window, cx));
                    }
                }
                this.project_panel.update(cx, |p, cx| p.refresh(cx));
                this.git_branch = this
                    .project_root
                    .as_deref()
                    .and_then(crate::project::git_branch);
                this.file_cache = None;
            }
        }));

        let has_connections = !AppState::get(cx).config.connections.is_empty();
        let mut ws = Self {
            focus_handle,
            project_root: None,
            git_branch: None,
            left: Some(if has_connections {
                LeftPanel::Database
            } else {
                LeftPanel::Project
            }),
            project_panel,
            db_panel,
            tabs: Vec::new(),
            active: None,
            next_tab_id: 1,
            console_counter: 0,
            bottom_open: false,
            bottom_tab: BottomTab::Problems,
            terminals: Vec::new(),
            active_terminal: 0,
            terminal_counter: 0,
            search_panel,
            usages,
            problems,
            diagnostics: HashMap::new(),
            lsp,
            lsp_progress: HashMap::new(),
            file_cache: None,
            status: "Hazır".into(),
            _subscriptions: subs,
        };

        // Komut satırından verilen klasörü ya da son projeyi aç.
        let arg_path = std::env::args()
            .nth(1)
            .map(PathBuf::from)
            .filter(|p| p.is_dir());
        let last = AppState::get(cx)
            .config
            .recent_projects
            .first()
            .cloned()
            .filter(|p| p.is_dir());
        if let Some(path) = arg_path.or(last) {
            ws.set_project(Some(path), window, cx);
        }
        ws.focus_handle.focus(window, cx);
        if let Ok(script) = std::env::var("YILDIRIM_AUTOMATION") {
            ws.start_automation(script, window, cx);
        }
        ws
    }

    // ---------------------------------------------------------------- proje

    fn prompt_open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Proje klasörünü seçin".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.set_project(Some(path), window, cx)
            })
            .ok();
        })
        .detach();
    }

    fn set_project(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_root == root {
            return;
        }
        // Bu klasöre ait bir proje tanımı varsa veritabanlarını gezginde öne al.
        if let Some(path) = &root {
            let project = AppState::get(cx)
                .config
                .projects
                .iter()
                .find(|p| p.path.as_ref().is_some_and(|pp| pp == path))
                .map(|p| p.name.clone());
            if let Some(name) = project {
                self.db_panel.update(cx, |p, cx| p.focus_project(&name, cx));
            }
        }
        self.lsp.shutdown_all();
        self.lsp_progress.clear();
        self.diagnostics.clear();
        self.refresh_problems(cx);
        // Projeye ait dosya sekmelerini kapat.
        let file_tabs: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| matches!(t.content, TabContent::File(_)))
            .map(|(i, _)| i)
            .rev()
            .collect();
        for ix in file_tabs {
            self.close_tab_at(ix, cx);
        }
        self.project_root = root.clone();
        self.file_cache = None;
        self.git_branch = root.as_deref().and_then(crate::project::git_branch);
        self.project_panel
            .update(cx, |p, cx| p.set_root(root.clone(), cx));
        self.search_panel
            .update(cx, |p, _| p.set_root(root.clone()));
        match &root {
            Some(path) => {
                AppState::update_config(cx, |c| c.push_recent_project(path));
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                window.set_window_title(&format!("{name} — Yıldırım"));
                self.left = Some(LeftPanel::Project);
            }
            None => window.set_window_title("Yıldırım"),
        }
        cx.notify();
    }

    // ---------------------------------------------------------------- sekmeler

    fn find_file_tab(&self, path: &Path, cx: &App) -> Option<usize> {
        self.tabs
            .iter()
            .position(|t| matches!(&t.content, TabContent::File(f) if f.read(cx).path == path))
    }

    fn push_tab(
        &mut self,
        content: TabContent,
        subscription: Subscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let insert_at = self.active.map(|a| a + 1).unwrap_or(self.tabs.len());
        self.tabs.insert(
            insert_at,
            Tab {
                id,
                content,
                _subscription: subscription,
            },
        );
        self.activate_tab(insert_at, window, cx);
    }

    fn activate_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.active = Some(ix);
        match self.tabs[ix].content.clone() {
            TabContent::File(f) => f.update(cx, |f, cx| f.focus(window, cx)),
            TabContent::Console(c) => c.update(cx, |c, cx| c.focus(window, cx)),
            _ => self.focus_handle.focus(window, cx),
        }
        cx.notify();
    }

    fn close_tab_at(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(ix);
        if let TabContent::Console(console) = &tab.content {
            let (conn, id) = {
                let c = console.read(cx);
                (c.conn_id.clone(), c.id.clone())
            };
            if let Some(conn) = conn {
                let db = AppState::db(cx);
                cx.background_spawn(crate::runtime::spawn(async move {
                    db.close_matching(&conn, Some(&format!("console:{id}")))
                        .await
                }))
                .detach();
            }
        }
        self.active = if self.tabs.is_empty() {
            None
        } else {
            match self.active {
                Some(a) if a > ix => Some(a - 1),
                Some(a) if a == ix => Some(ix.min(self.tabs.len() - 1)),
                other => other,
            }
        };
        cx.notify();
    }

    fn request_close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        if let TabContent::File(f) = &tab.content {
            if f.read(cx).is_dirty() {
                let name = f.read(cx).title();
                let editor = f.clone();
                let view = cx.entity();
                let tab_id = tab.id;
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let (editor, view, view2) = (editor.clone(), view.clone(), view.clone());
                    alert
                        .title(format!("“{name}” kaydedilsin mi?"))
                        .description("Kaydetmezseniz değişiklikler kaybolur.")
                        .show_cancel(true)
                        .cancel_text("Vazgeç")
                        .ok_text("Kaydet")
                        .cancel_text("Kaydetme")
                        .on_ok(move |_, _, cx| {
                            let saved = editor.update(cx, |f, cx| f.save(cx));
                            if saved.is_ok() {
                                view.update(cx, |ws, cx| {
                                    if let Some(ix) = ws.tabs.iter().position(|t| t.id == tab_id) {
                                        ws.close_tab_at(ix, cx);
                                    }
                                });
                            }
                            true
                        })
                        .on_cancel(move |_, _, cx| {
                            view2.update(cx, |ws, cx| {
                                if let Some(ix) = ws.tabs.iter().position(|t| t.id == tab_id) {
                                    ws.close_tab_at(ix, cx);
                                }
                            });
                            true
                        })
                });
                return;
            }
        }
        self.close_tab_at(ix, cx);
        if let Some(a) = self.active {
            self.activate_tab(a, window, cx);
        }
    }

    pub fn open_file(
        &mut self,
        path: PathBuf,
        position: Option<(u32, u32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.find_file_tab(&path, cx) {
            self.activate_tab(ix, window, cx);
            if let (Some((line, col)), TabContent::File(f)) =
                (position, self.tabs[ix].content.clone())
            {
                f.update(cx, |f, cx| f.go_to(line, col, window, cx));
            }
            return;
        }
        let text = match crate::project::read_text_file(&path) {
            Ok(t) => t,
            Err(err) => {
                window.push_notification(
                    Notification::error(format!("{}: {err:#}", path.display())),
                    cx,
                );
                return;
            }
        };
        let display: SharedString =
            crate::project::relative_display(self.project_root.as_deref(), &path).into();
        let editor = cx.new(|cx| {
            let mut e = FileEditor::new(path.clone(), text, window, cx);
            e.display_path = display;
            e
        });
        let sub = cx.subscribe_in(
            &editor,
            window,
            |this, _, event: &FileEditorEvent, window, cx| match event {
                FileEditorEvent::DirtyChanged => cx.notify(),
                FileEditorEvent::OpenLocation { path, line, column } => {
                    this.open_file(path.clone(), Some((*line, *column)), window, cx)
                }
                FileEditorEvent::Status(s) => {
                    this.status = s.clone();
                    cx.notify();
                }
            },
        );
        self.attach_lsp(&editor, &path, window, cx);
        if let Some(diags) = self.diagnostics.get(&path).cloned() {
            editor.update(cx, |f, cx| f.set_diagnostics(diags, cx));
        }
        self.push_tab(TabContent::File(editor.clone()), sub, window, cx);
        if let Some((line, col)) = position {
            editor.update(cx, |f, cx| f.go_to(line, col, window, cx));
        }
    }

    fn attach_lsp(
        &mut self,
        editor: &Entity<FileEditor>,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = language_for_path(path);
        let root = self
            .project_root
            .clone()
            .filter(|r| path.starts_with(r))
            .or_else(|| path.parent().map(Path::to_path_buf));
        let Some(root) = root else { return };
        match self.lsp.client_for(language, &root) {
            None => {}
            Some(Err(spec)) => {
                let note: SharedString = format!("{} kurulu değil", spec.name).into();
                editor.update(cx, |f, cx| f.set_lsp_note(Some(note), cx));
                self.status = format!(
                    "{} bulunamadı — kurmak için: {}",
                    spec.name, spec.install_hint
                )
                .into();
            }
            Some(Ok(fut)) => {
                editor.update(cx, |f, cx| f.set_lsp_note(Some("başlatılıyor…".into()), cx));
                let editor = editor.downgrade();
                cx.spawn_in(window, async move |this, cx| {
                    let result = fut.await;
                    match result {
                        Ok(client) => {
                            editor.update(cx, |f, cx| f.attach_lsp(client, cx)).ok();
                        }
                        Err(err) => {
                            editor
                                .update(cx, |f, cx| f.set_lsp_note(Some("LSP hatası".into()), cx))
                                .ok();
                            this.update_in(cx, |this, window, cx| {
                                let first: SharedString =
                                    err.lines().next().unwrap_or("hata").to_string().into();
                                this.status =
                                    format!("Dil sunucusu başlatılamadı — {first}").into();
                                window.push_notification(Notification::error(err.clone()), cx);
                                cx.notify();
                            })
                            .ok();
                        }
                    }
                })
                .detach();
            }
        }
    }

    fn on_lsp_event(&mut self, event: LspEvent, cx: &mut Context<Self>) {
        match event {
            LspEvent::Diagnostics { path, diagnostics } => {
                if let Some(ix) = self.find_file_tab(&path, cx) {
                    if let TabContent::File(f) = self.tabs[ix].content.clone() {
                        let d = diagnostics.clone();
                        f.update(cx, |f, cx| f.set_diagnostics(d, cx));
                    }
                }
                if diagnostics.is_empty() {
                    self.diagnostics.remove(&path);
                } else {
                    self.diagnostics.insert(path, diagnostics);
                }
                self.refresh_problems(cx);
            }
            LspEvent::Progress {
                server,
                title,
                done,
            } => {
                if done {
                    self.lsp_progress.remove(server);
                } else if let Some(t) = title {
                    self.lsp_progress.insert(server, t);
                }
            }
            LspEvent::Message {
                server,
                error,
                text,
            } => {
                self.status = format!("{server}: {text}").into();
                if error {
                    eprintln!("[{server}] {text}");
                }
            }
            LspEvent::Exited { server, root } => {
                self.lsp.forget(server, &root);
                self.lsp_progress.remove(server);
                self.status = format!("{server} kapandı").into();
            }
        }
        cx.notify();
    }

    fn refresh_problems(&mut self, cx: &mut Context<Self>) {
        let mut entries: Vec<LocationEntry> = Vec::new();
        for (path, diags) in &self.diagnostics {
            for d in diags {
                let severity = match d.severity {
                    Some(lsp_types::DiagnosticSeverity::ERROR) => Severity::Error,
                    Some(lsp_types::DiagnosticSeverity::WARNING) => Severity::Warning,
                    _ => Severity::Info,
                };
                entries.push(LocationEntry {
                    path: path.clone(),
                    line: d.range.start.line,
                    column: d.range.start.character,
                    text: d.message.lines().next().unwrap_or("").to_string(),
                    severity: Some(severity),
                });
            }
        }
        entries.sort_by(|a, b| {
            let rank = |s: Option<Severity>| match s {
                Some(Severity::Error) => 0,
                Some(Severity::Warning) => 1,
                _ => 2,
            };
            rank(a.severity)
                .cmp(&rank(b.severity))
                .then(a.path.cmp(&b.path))
                .then(a.line.cmp(&b.line))
        });
        let root = self.project_root.clone();
        self.problems
            .update(cx, |p, cx| p.set_entries(entries, root, cx));
    }

    fn problem_counts(&self) -> (usize, usize) {
        let mut e = 0;
        let mut w = 0;
        for d in self.diagnostics.values().flatten() {
            match d.severity {
                Some(lsp_types::DiagnosticSeverity::ERROR) => e += 1,
                Some(lsp_types::DiagnosticSeverity::WARNING) => w += 1,
                _ => {}
            }
        }
        (e, w)
    }

    // ---------------------------------------------------------------- veritabanı

    fn open_connection_dialog(
        &mut self,
        conn_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = conn_id.and_then(|id| AppState::connection(cx, &id));
        let title = if existing.is_some() {
            "Bağlantıyı Düzenle"
        } else {
            "Yeni Bağlantı"
        };
        let form = cx.new(|cx| ConnectionForm::new(existing, window, cx));
        let sub = cx.subscribe_in(
            &form,
            window,
            |this, _, event: &ConnectionFormEvent, window, cx| {
                let ConnectionFormEvent::Saved(cfg) = event;
                this.db_panel.update(cx, |p, cx| {
                    p.disconnect(&cfg.id, cx);
                    p.reload_connections(cx);
                });
                this.left = Some(LeftPanel::Database);
                window.push_notification(
                    Notification::success(format!("“{}” kaydedildi", cfg.display_name())),
                    cx,
                );
                cx.notify();
            },
        );
        self._subscriptions.push(sub);
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title(title).w(px(600.)).child(form.clone())
        });
    }

    pub fn new_console(
        &mut self,
        conn_id: Option<String>,
        database: Option<String>,
        schema: Option<String>,
        sql: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conn_id = conn_id.or_else(|| self.active_connection(cx)).or_else(|| {
            AppState::get(cx)
                .config
                .connections
                .first()
                .map(|c| c.id.clone())
        });
        let database = database.or_else(|| {
            conn_id
                .as_deref()
                .and_then(|id| AppState::connection(cx, id))
                .and_then(|c| match c.driver {
                    Driver::Sqlite => None,
                    _ => (!c.database.is_empty()).then_some(c.database),
                })
        });
        self.console_counter += 1;
        let number = self.console_counter;
        let console =
            cx.new(|cx| SqlConsole::new(number, conn_id, database, schema, sql, window, cx));
        let sub =
            cx.subscribe_in(
                &console,
                window,
                |this, _, event: &ConsoleEvent, _, cx| match event {
                    ConsoleEvent::TitleChanged => cx.notify(),
                    ConsoleEvent::Status(s) => {
                        this.status = s.clone();
                        cx.notify();
                    }
                },
            );
        self.push_tab(TabContent::Console(console), sub, window, cx);
    }

    fn active_connection(&self, cx: &App) -> Option<String> {
        match &self.tabs.get(self.active?)?.content {
            TabContent::Console(c) => c.read(cx).conn_id.clone(),
            TabContent::Table(t) => Some(t.read(cx).conn_id.clone()),
            TabContent::RedisKey(k) => Some(k.read(cx).conn_id.clone()),
            TabContent::File(_) => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_table(
        &mut self,
        conn_id: String,
        database: Option<String>,
        schema: String,
        table: String,
        kind: crate::db::ObjectKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.tabs.iter().position(|t| match &t.content {
            TabContent::Table(v) => {
                let v = v.read(cx);
                v.conn_id == conn_id
                    && v.database == database
                    && v.schema == schema
                    && v.table == table
            }
            _ => false,
        }) {
            self.activate_tab(ix, window, cx);
            return;
        }
        let view = cx.new(|cx| TableView::new(conn_id, database, schema, table, kind, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, event: &TableViewEvent, _, cx| {
            let TableViewEvent::Status(s) = event;
            this.status = s.clone();
            cx.notify();
        });
        self.push_tab(TabContent::Table(view), sub, window, cx);
    }

    fn open_redis_key(
        &mut self,
        conn_id: String,
        database: String,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.tabs.iter().position(|t| match &t.content {
            TabContent::RedisKey(v) => {
                let v = v.read(cx);
                v.conn_id == conn_id && v.database == database && v.key == key
            }
            _ => false,
        }) {
            self.activate_tab(ix, window, cx);
            return;
        }
        let view = cx.new(|cx| RedisKeyView::new(conn_id, database, key, window, cx));
        let sub = cx.observe(&view, |_, _, cx| cx.notify());
        self.push_tab(TabContent::RedisKey(view), sub, window, cx);
    }

    // ---------------------------------------------------------------- terminal

    pub fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_counter += 1;
        let number = self.terminal_counter;
        match crate::ui::terminal::spawn_pty(self.project_root.clone(), number) {
            Ok(parts) => {
                let term = cx.new(|cx| TerminalView::from_parts(parts, cx));
                let sub = cx.subscribe(&term, |_, _, event: &TerminalEvent, cx| match event {
                    TerminalEvent::TitleChanged | TerminalEvent::Exited => cx.notify(),
                });
                self.terminals.push((term.clone(), sub));
                self.active_terminal = self.terminals.len() - 1;
                self.bottom_open = true;
                self.bottom_tab = BottomTab::Terminal;
                {
                    let h = term.read(cx).focus_handle(cx);
                    h.focus(window, cx);
                }
            }
            Err(err) => {
                window.push_notification(
                    Notification::error(format!("Terminal açılamadı: {err:#}")),
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom_open && self.bottom_tab == BottomTab::Terminal {
            let focused = self
                .terminals
                .get(self.active_terminal)
                .is_some_and(|(t, _)| t.read(cx).focus_handle(cx).is_focused(window));
            if focused {
                self.bottom_open = false;
                self.focus_handle.focus(window, cx);
                cx.notify();
                return;
            }
        }
        if self.terminals.is_empty() {
            self.new_terminal(window, cx);
            return;
        }
        self.bottom_open = true;
        self.bottom_tab = BottomTab::Terminal;
        if let Some((t, _)) = self.terminals.get(self.active_terminal) {
            {
                let h = t.read(cx).focus_handle(cx);
                h.focus(window, cx);
            }
        }
        cx.notify();
    }

    // ---------------------------------------------------------------- eylemler

    fn active_content(&self) -> Option<TabContent> {
        self.active
            .and_then(|a| self.tabs.get(a))
            .map(|t| t.content.clone())
    }

    fn on_save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabContent::File(f)) = self.active_content() {
            match f.update(cx, |f, cx| f.save(cx)) {
                Ok(()) => {
                    self.status = format!("Kaydedildi: {}", f.read(cx).title()).into();
                    self.project_panel.update(cx, |p, cx| p.refresh(cx));
                }
                Err(err) => window
                    .push_notification(Notification::error(format!("Kaydedilemedi: {err:#}")), cx),
            }
            cx.notify();
        }
    }

    fn on_save_all(&mut self, _: &SaveAll, window: &mut Window, cx: &mut Context<Self>) {
        let mut count = 0;
        for tab in &self.tabs {
            if let TabContent::File(f) = &tab.content {
                if f.read(cx).is_dirty() {
                    if let Err(err) = f.update(cx, |f, cx| f.save(cx)) {
                        window.push_notification(
                            Notification::error(format!("Kaydedilemedi: {err:#}")),
                            cx,
                        );
                    } else {
                        count += 1;
                    }
                }
            }
        }
        self.status = format!("{count} dosya kaydedildi").into();
        cx.notify();
    }

    fn on_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.active {
            self.request_close_tab(ix, window, cx);
        }
    }

    fn on_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(a) = self.active {
            let n = self.tabs.len();
            self.activate_tab((a + 1) % n, window, cx);
        }
    }

    fn on_prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(a) = self.active {
            let n = self.tabs.len();
            self.activate_tab((a + n - 1) % n, window, cx);
        }
    }

    fn on_quick_open(&mut self, _: &QuickOpen, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project_root.clone() else {
            window.push_notification(
                Notification::warning("Önce bir proje klasörü açın (⌘O)"),
                cx,
            );
            return;
        };
        let quick = cx.new(|cx| QuickOpenView::new(root, self.file_cache.clone(), window, cx));
        let sub = cx.subscribe_in(
            &quick,
            window,
            |this, quick, event: &QuickOpenEvent, window, cx| {
                let QuickOpenEvent::Open(path) = event;
                this.file_cache = Some(quick.read(cx).files());
                this.open_file(path.clone(), None, window, cx);
            },
        );
        self._subscriptions.push(sub);
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title("Dosyaya Git").w(px(640.)).child(quick.clone())
        });
    }

    fn on_find_in_files(&mut self, _: &FindInFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.bottom_open = true;
        self.bottom_tab = BottomTab::Search;
        if let Some(TabContent::File(f)) = self.active_content() {
            let word = f.read(cx).word_at_cursor(cx);
            if !word.is_empty() {
                self.search_panel
                    .update(cx, |s, cx| s.set_query(word, window, cx));
            }
        }
        self.search_panel.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn on_find_usages(&mut self, _: &FindUsages, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(TabContent::File(f)) = self.active_content() else {
            return;
        };
        let Some(fut) = f.update(cx, |f, cx| f.references(cx)) else {
            self.status = "Kullanımları bulmak için dil sunucusu gerekli".into();
            cx.notify();
            return;
        };
        self.status = "Kullanımlar aranıyor…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(fut).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(locations) => {
                        let entries: Vec<LocationEntry> = locations
                            .into_iter()
                            .filter_map(|loc| {
                                let path = crate::lsp::uri_to_path(&loc.uri)?;
                                let text = std::fs::read_to_string(&path)
                                    .ok()
                                    .and_then(|t| {
                                        t.lines()
                                            .nth(loc.range.start.line as usize)
                                            .map(str::to_string)
                                    })
                                    .unwrap_or_default();
                                Some(LocationEntry {
                                    path,
                                    line: loc.range.start.line,
                                    column: loc.range.start.character,
                                    text,
                                    severity: None,
                                })
                            })
                            .collect();
                        this.status = format!("{} kullanım bulundu", entries.len()).into();
                        let root = this.project_root.clone();
                        this.usages
                            .update(cx, |u, cx| u.set_entries(entries, root, cx));
                        this.bottom_open = true;
                        this.bottom_tab = BottomTab::Usages;
                    }
                    Err(err) => this.status = format!("Kullanımlar bulunamadı: {err:#}").into(),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn on_reformat(&mut self, _: &Reformat, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_content() {
            Some(TabContent::File(f)) => f.update(cx, |f, cx| f.format(window, cx)),
            Some(TabContent::Console(c)) => c.update(cx, |c, cx| c.format(window, cx)),
            _ => {}
        }
    }

    fn on_go_to_line(&mut self, _: &GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabContent::File(f)) = self.active_content() {
            f.update(cx, |f, cx| f.go_to_line_dialog(window, cx));
        }
    }

    fn on_run_all(&mut self, _: &RunAll, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabContent::Console(c)) = self.active_content() {
            c.update(cx, |c, cx| c.run_all(window, cx));
        }
    }

    fn on_cancel_query(&mut self, _: &CancelQuery, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabContent::Console(c)) = self.active_content() {
            c.update(cx, |c, cx| c.cancel(cx));
        }
    }

    fn on_refresh(&mut self, _: &RefreshAll, _: &mut Window, cx: &mut Context<Self>) {
        match self.active_content() {
            Some(TabContent::Table(t)) => t.update(cx, |t, cx| t.reload(cx)),
            Some(TabContent::RedisKey(k)) => k.update(cx, |k, cx| k.reload(cx)),
            _ => {
                self.db_panel.update(cx, |p, cx| p.refresh_all(cx));
                self.project_panel.update(cx, |p, cx| p.refresh(cx));
            }
        }
    }

    fn on_toggle_theme(&mut self, _: &ToggleTheme, window: &mut Window, cx: &mut Context<Self>) {
        let dark = !cx.theme().is_dark();
        Theme::change(
            if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            Some(window),
            cx,
        );
        crate::apply_brand_colors(cx);
        AppState::update_config(cx, |c| c.dark_theme = dark);
        cx.notify();
    }

    fn on_about(&mut self, _: &About, window: &mut Window, cx: &mut Context<Self>) {
        window.open_dialog(cx, |dialog, _, cx| {
            let theme = cx.theme().clone();
            dialog.title("Yıldırım Hakkında").w(px(440.)).child(
                v_flex()
                    .gap_2()
                    .items_center()
                    .py_2()
                    .child(Icon::new(Lucide::Zap).size_12().text_color(rgb(0xf5c518)))
                    .child(div().text_xl().font_weight(gpui_kit::FontWeight::BOLD).child("Yıldırım"))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(format!("Sürüm {}", env!("CARGO_PKG_VERSION"))))
                    .child(
                        div()
                            .text_sm()
                            .text_center()
                            .child("Veritabanı istemcisi ve çok dilli kod editörü. Saf Rust, GPUI ile çizilir."),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child("MIT veya Apache-2.0 lisansı ile açık kaynak")),
            )
        });
    }

    // ---------------------------------------------------------------- çizim

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let project = self
            .project_root
            .as_ref()
            .and_then(|r| r.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        let view = cx.entity();
        let projects = AppState::get(cx).config.projects.clone();
        let recent = AppState::get(cx).config.recent_projects.clone();
        TitleBar::new().child(
            h_flex()
                .w_full()
                .h_full()
                .pr_2()
                .gap_2()
                .child(
                    h_flex()
                        .gap_1()
                        .child(Icon::new(Lucide::Zap).size_4().text_color(rgb(0xf5c518)))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui_kit::FontWeight::BOLD)
                                .child("Yıldırım"),
                        ),
                )
                .child(
                    Button::new("project-menu")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(Lucide::FolderOpen))
                        .label(project.unwrap_or_else(|| "Proje aç".into()))
                        .dropdown_menu(move |menu, _, _| {
                            let v = view.clone();
                            let mut menu = menu.item(
                                PopupMenuItem::new("Klasör Aç…")
                                    .icon(Icon::new(Lucide::FolderOpen))
                                    .on_click(move |_, window, cx| {
                                        v.update(cx, |ws, cx| ws.prompt_open_folder(window, cx));
                                    }),
                            );
                            let projects: Vec<(String, PathBuf)> = projects
                                .iter()
                                .filter_map(|p| Some((p.name.clone(), p.path.clone()?)))
                                .collect();
                            if !projects.is_empty() {
                                menu = menu.separator().label("Projeler");
                            }
                            for (name, path) in projects {
                                let v = view.clone();
                                let p = path.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(name.clone())
                                        .icon(Icon::new(Lucide::FolderKanban))
                                        .on_click(move |_, window, cx| {
                                            let p = p.clone();
                                            v.update(cx, |ws, cx| {
                                                ws.set_project(Some(p), window, cx)
                                            });
                                        }),
                                );
                            }
                            if !recent.is_empty() {
                                menu = menu.separator().label("Son projeler");
                            }
                            for path in &recent {
                                let v = view.clone();
                                let p = path.clone();
                                let label = path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                menu = menu.item(
                                    PopupMenuItem::new(format!("{label}  —  {}", path.display()))
                                        .on_click(move |_, window, cx| {
                                            let p = p.clone();
                                            v.update(cx, |ws, cx| {
                                                ws.set_project(Some(p), window, cx)
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                )
                .children(self.git_branch.clone().map(|b| {
                    h_flex()
                        .gap_1()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(Lucide::GitBranch).size_3p5())
                        .child(b)
                }))
                .child(div().flex_1())
                .child(
                    Button::new("search-everywhere")
                        .xsmall()
                        .outline()
                        .icon(Icon::new(Lucide::Search))
                        .label("Dosyaya git  ⌘P")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_quick_open(&QuickOpen, window, cx)
                        })),
                )
                .child(
                    Button::new("new-console")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(Lucide::SquareTerminal))
                        .tooltip("Yeni SQL konsolu")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.new_console(None, None, None, None, window, cx)
                        })),
                )
                .child(
                    Button::new("theme")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(if theme.is_dark() {
                            Lucide::Sun
                        } else {
                            Lucide::Moon
                        }))
                        .tooltip("Açık / koyu tema")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_toggle_theme(&ToggleTheme, window, cx)
                        })),
                ),
        )
    }

    fn render_activity_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let item = |id: &'static str,
                    icon: Lucide,
                    tip: &'static str,
                    panel: LeftPanel,
                    active: bool,
                    cx: &mut Context<Self>| {
            Button::new(id)
                .ghost()
                .small()
                .icon(Icon::new(icon).size_5())
                .tooltip(tip)
                .selected(active)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.left = if this.left == Some(panel) {
                        None
                    } else {
                        Some(panel)
                    };
                    cx.notify();
                }))
        };
        let (errors, warnings) = self.problem_counts();
        v_flex()
            .w(px(40.))
            .h_full()
            .py_1()
            .gap_1()
            .items_center()
            .border_r_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(item(
                "act-project",
                Lucide::FolderTree,
                "Proje (⌘1)",
                LeftPanel::Project,
                self.left == Some(LeftPanel::Project),
                cx,
            ))
            .child(item(
                "act-db",
                Lucide::Database,
                "Veritabanı (⌘2)",
                LeftPanel::Database,
                self.left == Some(LeftPanel::Database),
                cx,
            ))
            .child(div().flex_1())
            .child(
                Button::new("act-problems")
                    .ghost()
                    .small()
                    .icon(
                        Icon::new(Lucide::TriangleAlert)
                            .size_5()
                            .text_color(if errors > 0 {
                                theme.danger
                            } else if warnings > 0 {
                                theme.warning
                            } else {
                                theme.muted_foreground
                            }),
                    )
                    .tooltip("Sorunlar")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.bottom_open =
                            !(this.bottom_open && this.bottom_tab == BottomTab::Problems);
                        this.bottom_tab = BottomTab::Problems;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("act-search")
                    .ghost()
                    .small()
                    .icon(Icon::new(Lucide::Search).size_5())
                    .tooltip("Dosyalarda ara (⌘⇧F)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.on_find_in_files(&FindInFiles, window, cx)
                    })),
            )
    }

    fn tab_label(&self, tab: &Tab, cx: &App) -> (Lucide, gpui_kit::Hsla, SharedString, bool) {
        match &tab.content {
            TabContent::File(f) => {
                let f = f.read(cx);
                let (icon, color) = file_icon(&f.path);
                (icon, color, f.title(), f.is_dirty())
            }
            TabContent::Console(c) => {
                let c = c.read(cx);
                let color = match c.connection(cx).map(|c| c.driver) {
                    Some(Driver::Redis) => rgb(0xe5534b).into(),
                    Some(Driver::MySql) => rgb(0xf29111).into(),
                    Some(Driver::Sqlite) => rgb(0x3fb6a8).into(),
                    Some(Driver::MsSql) => rgb(0xb06fd8).into(),
                    Some(Driver::RabbitMq) => rgb(0xff7a1a).into(),
                    _ => rgb(0x5b8def).into(),
                };
                (Lucide::SquareTerminal, color, c.title(cx), false)
            }
            TabContent::Table(t) => (
                Lucide::Table,
                rgb(0x5b8def).into(),
                t.read(cx).title(),
                false,
            ),
            TabContent::RedisKey(k) => {
                let k = k.read(cx);
                let is_queue = AppState::connection(cx, &k.conn_id)
                    .is_some_and(|c| c.driver == Driver::RabbitMq);
                if is_queue {
                    (Lucide::Inbox, rgb(0xff7a1a).into(), k.title(), false)
                } else {
                    (Lucide::Key, rgb(0xe5534b).into(), k.title(), false)
                }
            }
        }
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        h_flex()
            .id("tab-strip")
            .h(px(34.))
            .w_full()
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(theme.border)
            .overflow_x_scroll()
            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                let (icon, color, title, dirty) = self.tab_label(tab, cx);
                let active = self.active == Some(ix);
                let tab_id = tab.id;
                let view = cx.entity();
                h_flex()
                    .id(ElementId::Name(format!("tab-{}", tab.id).into()))
                    .group("tab")
                    .h_full()
                    .px_3()
                    .gap_1p5()
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_sm()
                    .border_r_1()
                    .border_color(theme.border)
                    .bg(if active {
                        theme.background
                    } else {
                        theme.tab_bar
                    })
                    .text_color(if active {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .border_t_2()
                    .when_active_top(active, theme.primary)
                    .hover(|s| s.bg(theme.background))
                    .child(Icon::new(icon).size_3p5().text_color(color))
                    .child(title)
                    .child(
                        div()
                            .id(ElementId::Name(format!("tab-close-{}", tab.id).into()))
                            .size(px(16.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .hover(|s| s.bg(theme.list_hover))
                            .child(if dirty {
                                div()
                                    .size(px(7.))
                                    .rounded_full()
                                    .bg(theme.foreground.opacity(0.7))
                                    .into_any_element()
                            } else {
                                Icon::new(Lucide::X).size_3().into_any_element()
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(ix) = this.tabs.iter().position(|t| t.id == tab_id) {
                                    this.request_close_tab(ix, window, cx);
                                }
                            })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(ix) = this.tabs.iter().position(|t| t.id == tab_id) {
                            this.activate_tab(ix, window, cx);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            if let Some(ix) = this.tabs.iter().position(|t| t.id == tab_id) {
                                this.request_close_tab(ix, window, cx);
                            }
                        }),
                    )
                    .context_menu(move |menu, _, _| {
                        let (v1, v2, v3) = (view.clone(), view.clone(), view.clone());
                        menu.item(PopupMenuItem::new("Kapat").on_click(move |_, window, cx| {
                            v1.update(cx, |ws, cx| {
                                if let Some(ix) = ws.tabs.iter().position(|t| t.id == tab_id) {
                                    ws.request_close_tab(ix, window, cx);
                                }
                            });
                        }))
                        .item(PopupMenuItem::new("Diğerlerini Kapat").on_click(
                            move |_, window, cx| {
                                v2.update(cx, |ws, cx| ws.close_others(Some(tab_id), window, cx));
                            },
                        ))
                        .item(
                            PopupMenuItem::new("Tümünü Kapat").on_click(move |_, window, cx| {
                                v3.update(cx, |ws, cx| ws.close_others(None, window, cx));
                            }),
                        )
                    })
            }))
    }

    fn close_others(&mut self, keep: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self
            .tabs
            .iter()
            .map(|t| t.id)
            .filter(|id| Some(*id) != keep)
            .collect();
        for id in ids {
            if let Some(ix) = self.tabs.iter().position(|t| t.id == id) {
                let dirty =
                    matches!(&self.tabs[ix].content, TabContent::File(f) if f.read(cx).is_dirty());
                if !dirty {
                    self.close_tab_at(ix, cx);
                }
            }
        }
        if let Some(a) = self.active {
            self.activate_tab(a, window, cx);
        }
        cx.notify();
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let recent = AppState::get(cx).config.recent_projects.clone();
        let shortcut = |keys: &'static str, label: &'static str| {
            h_flex()
                .gap_3()
                .text_sm()
                .child(
                    div()
                        .w(px(130.))
                        .text_right()
                        .text_color(theme.muted_foreground)
                        .font_family(theme.mono_font_family.clone())
                        .child(keys),
                )
                .child(div().child(label))
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_6()
            .child(
                v_flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(Lucide::Zap).size_16().text_color(rgb(0xf5c518)))
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .child("Yıldırım"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Veritabanı + Kod, tek uygulamada"),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("w-open")
                            .primary()
                            .icon(Icon::new(Lucide::FolderOpen))
                            .label("Klasör Aç")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.prompt_open_folder(window, cx)
                            })),
                    )
                    .child(
                        Button::new("w-conn")
                            .outline()
                            .icon(Icon::new(Lucide::Database))
                            .label("Yeni Bağlantı")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_connection_dialog(None, window, cx)
                            })),
                    )
                    .child(
                        Button::new("w-console")
                            .outline()
                            .icon(Icon::new(Lucide::SquareTerminal))
                            .label("SQL Konsolu")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_console(None, None, None, None, window, cx)
                            })),
                    ),
            )
            .children((!recent.is_empty()).then(|| {
                v_flex()
                    .gap_1()
                    .w(px(460.))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("SON PROJELER"),
                    )
                    .children(recent.iter().take(6).enumerate().map(|(i, path)| {
                        let p = path.clone();
                        h_flex()
                            .id(ElementId::Name(format!("recent-{i}").into()))
                            .px_2()
                            .py_1()
                            .gap_2()
                            .rounded(theme.radius)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.list_hover))
                            .child(Icon::new(Lucide::Folder).size_4().text_color(rgb(0x87a9d6)))
                            .child(
                                div().text_sm().child(
                                    path.file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_default(),
                                ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(path.display().to_string()),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_project(Some(p.clone()), window, cx)
                            }))
                    }))
            }))
            .child(
                v_flex()
                    .gap_1()
                    .child(shortcut("⌘P", "Dosyaya git"))
                    .child(shortcut("⌘⇧F", "Dosyalarda ara"))
                    .child(shortcut("⌘↵", "Sorguyu çalıştır"))
                    .child(shortcut("⌘⌥L", "Kodu biçimlendir"))
                    .child(shortcut("⌘-tık / F12", "Tanıma git"))
                    .child(shortcut("⌥F7", "Kullanımları bul"))
                    .child(shortcut("⌘1 / ⌘2", "Proje / Veritabanı paneli")),
            )
            .into_any_element()
    }

    fn render_center(&self, cx: &mut Context<Self>) -> AnyElement {
        let content: AnyElement = match self.active_content() {
            None => self.render_welcome(cx),
            Some(TabContent::File(f)) => f.into_any_element(),
            Some(TabContent::Console(c)) => c.into_any_element(),
            Some(TabContent::Table(t)) => t.into_any_element(),
            Some(TabContent::RedisKey(k)) => k.into_any_element(),
        };
        v_flex()
            .size_full()
            .children((!self.tabs.is_empty()).then(|| self.render_tabs(cx)))
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn render_bottom(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (errors, warnings) = self.problem_counts();
        let tab = |id: &'static str,
                   label: String,
                   which: BottomTab,
                   current: BottomTab,
                   cx: &mut Context<Self>| {
            Button::new(id)
                .xsmall()
                .ghost()
                .label(label)
                .selected(which == current)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.bottom_tab = which;
                    cx.notify();
                }))
        };
        let body: AnyElement = match self.bottom_tab {
            BottomTab::Problems => self.problems.clone().into_any_element(),
            BottomTab::Search => self.search_panel.clone().into_any_element(),
            BottomTab::Usages => self.usages.clone().into_any_element(),
            BottomTab::Terminal => match self.terminals.get(self.active_terminal) {
                Some((t, _)) => t.clone().into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Terminal kapandı — yeni bir terminal açmak için + düğmesine basın")
                    .into_any_element(),
            },
        };
        let terminal_chips = (self.bottom_tab == BottomTab::Terminal).then(|| {
            h_flex()
                .gap_0p5()
                .children(self.terminals.iter().enumerate().map(|(ix, (t, _))| {
                    let t = t.read(cx);
                    let label = if t.exited {
                        format!("{} (bitti)", t.title)
                    } else {
                        t.title.to_string()
                    };
                    Button::new(SharedString::from(format!("term-{ix}")))
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(Lucide::SquareTerminal))
                        .label(label)
                        .selected(ix == self.active_terminal)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.active_terminal = ix;
                            if let Some((t, _)) = this.terminals.get(ix) {
                                {
                                    let h = t.read(cx).focus_handle(cx);
                                    h.focus(window, cx);
                                }
                            }
                            cx.notify();
                        }))
                }))
                .child(
                    Button::new("term-new")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(Lucide::Plus))
                        .tooltip("Yeni terminal (Ctrl+⇧+`)")
                        .on_click(cx.listener(|this, _, window, cx| this.new_terminal(window, cx))),
                )
                .child(
                    Button::new("term-kill")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(Lucide::Trash))
                        .tooltip("Bu terminali kapat")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.active_terminal < this.terminals.len() {
                                let _ = this.terminals.remove(this.active_terminal);
                                this.active_terminal = this.active_terminal.saturating_sub(1);
                                cx.notify();
                            }
                        })),
                )
        });
        v_flex()
            .size_full()
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .h(px(30.))
                    .px_1()
                    .gap_1()
                    .bg(theme.tab_bar)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(tab(
                        "bt-problems",
                        format!("Sorunlar  {errors} ✖  {warnings} ⚠"),
                        BottomTab::Problems,
                        self.bottom_tab,
                        cx,
                    ))
                    .child(tab(
                        "bt-search",
                        "Arama".into(),
                        BottomTab::Search,
                        self.bottom_tab,
                        cx,
                    ))
                    .child(tab(
                        "bt-usages",
                        "Kullanımlar".into(),
                        BottomTab::Usages,
                        self.bottom_tab,
                        cx,
                    ))
                    .child(tab(
                        "bt-terminal",
                        "Terminal".into(),
                        BottomTab::Terminal,
                        self.bottom_tab,
                        cx,
                    ))
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border).mx_1())
                    .children(terminal_chips)
                    .child(div().flex_1())
                    .child(
                        Button::new("bt-close")
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(Lucide::X))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.bottom_open = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let servers = self.lsp.status();
        let progress = self
            .lsp_progress
            .iter()
            .next()
            .map(|(s, t)| format!("{s}: {t}"));
        let connections = AppState::get(cx).config.connections.len();
        h_flex()
            .h(px(24.))
            .px_2()
            .gap_3()
            .border_t_1()
            .border_color(theme.status_bar_border)
            .bg(theme.status_bar)
            .text_xs()
            .text_color(theme.muted_foreground)
            .children(self.git_branch.clone().map(|b| {
                h_flex()
                    .gap_1()
                    .child(Icon::new(Lucide::GitBranch).size_3())
                    .child(b)
            }))
            .children(servers.into_iter().map(|(name, status)| {
                let (color, text) = match status {
                    crate::lsp::ServerStatus::Ready => (theme.success, name.to_string()),
                    crate::lsp::ServerStatus::Starting => {
                        (theme.warning, format!("{name} başlıyor…"))
                    }
                    crate::lsp::ServerStatus::Failed(_) => (theme.danger, format!("{name} hata")),
                    crate::lsp::ServerStatus::Missing { .. } => {
                        (theme.muted_foreground, format!("{name} yok"))
                    }
                };
                h_flex()
                    .gap_1()
                    .child(div().size(px(6.)).rounded_full().bg(color))
                    .child(text)
            }))
            .children(progress.map(|p| div().max_w(px(320.)).truncate().child(p)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .child(self.status.clone()),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(Icon::new(Lucide::Database).size_3())
                    .child(format!("{connections} bağlantı")),
            )
    }
}

trait ActiveTop {
    fn when_active_top(self, active: bool, color: gpui_kit::Hsla) -> Self;
}

impl ActiveTop for gpui_kit::Stateful<gpui_kit::Div> {
    fn when_active_top(self, active: bool, color: gpui_kit::Hsla) -> Self {
        if active {
            self.border_color(color)
        } else {
            self.border_color(gpui_kit::transparent_black())
        }
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let left: Option<AnyElement> = self.left.map(|p| match p {
            LeftPanel::Project => self.project_panel.clone().into_any_element(),
            LeftPanel::Database => self.db_panel.clone().into_any_element(),
        });
        let center = self.render_center(cx);
        let center_with_bottom: AnyElement = if self.bottom_open {
            v_resizable("center-bottom")
                .child(resizable_panel().child(center))
                .child(
                    resizable_panel()
                        .size(px(220.))
                        .child(self.render_bottom(cx)),
                )
                .into_any_element()
        } else {
            center
        };
        let body: AnyElement = match left {
            Some(left) => h_resizable("main-split")
                .child(resizable_panel().size(px(290.)).child(left))
                .child(resizable_panel().child(center_with_bottom))
                .into_any_element(),
            None => center_with_bottom,
        };

        v_flex()
            .id("workspace")
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(|_, _: &Quit, _, cx| cx.quit()))
            .on_action(cx.listener(Self::on_about))
            .on_action(
                cx.listener(|this, _: &OpenFolder, window, cx| this.prompt_open_folder(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &CloseFolder, window, cx| this.set_project(None, window, cx)),
            )
            .on_action(cx.listener(Self::on_save))
            .on_action(cx.listener(Self::on_save_all))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_prev_tab))
            .on_action(cx.listener(Self::on_quick_open))
            .on_action(cx.listener(Self::on_find_in_files))
            .on_action(cx.listener(Self::on_find_usages))
            .on_action(cx.listener(Self::on_reformat))
            .on_action(cx.listener(Self::on_go_to_line))
            .on_action(cx.listener(Self::on_run_all))
            .on_action(cx.listener(Self::on_cancel_query))
            .on_action(cx.listener(Self::on_refresh))
            .on_action(cx.listener(Self::on_toggle_theme))
            .on_action(cx.listener(|this, _: &ToggleProjectPanel, _, cx| {
                this.left = if this.left == Some(LeftPanel::Project) {
                    None
                } else {
                    Some(LeftPanel::Project)
                };
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleDatabasePanel, _, cx| {
                this.left = if this.left == Some(LeftPanel::Database) {
                    None
                } else {
                    Some(LeftPanel::Database)
                };
                cx.notify();
            }))
            .on_action(
                cx.listener(|this, _: &ToggleTerminal, window, cx| {
                    this.toggle_terminal(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &NewTerminal, window, cx| this.new_terminal(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleBottomPanel, _, cx| {
                this.bottom_open = !this.bottom_open;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NewConnection, window, cx| {
                this.open_connection_dialog(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NewConsole, window, cx| {
                this.new_console(None, None, None, None, window, cx)
            }))
            .child(self.render_title_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_activity_bar(cx))
                    .child(div().flex_1().min_w_0().h_full().child(body)),
            )
            .child(self.render_status_bar(cx))
    }
}

// ---------------------------------------------------------------- geliştirici otomasyonu
//
// `YILDIRIM_AUTOMATION` ortam değişkeni ";;" ile ayrılmış adımlar içerir. Arayüzü elle
// tıklamadan uçtan uca denemek ve ekran görüntüsü almak için kullanılır:
//
//   YILDIRIM_AUTOMATION='wait 800;; open src/main.rs;; wait 1500;; snap /tmp/a.png;; quit'

impl Workspace {
    fn start_automation(&mut self, script: String, window: &mut Window, cx: &mut Context<Self>) {
        let steps: Vec<String> = script
            .split(";;")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            for step in steps {
                let (cmd, arg) = step
                    .split_once(' ')
                    .map(|(a, b)| (a.to_string(), b.trim().to_string()))
                    .unwrap_or((step.clone(), String::new()));
                match cmd.as_str() {
                    "wait" => {
                        let ms = arg.parse().unwrap_or(500);
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(ms))
                            .await;
                    }
                    #[cfg(feature = "snapshot")]
                    "snap" => {
                        let image = cx.update(|window, _| window.render_to_image());
                        match image {
                            Ok(Ok(img)) => match img.save(&arg) {
                                Ok(()) => eprintln!("[otomasyon] ekran görüntüsü: {arg}"),
                                Err(e) => eprintln!("[otomasyon] kaydedilemedi: {e}"),
                            },
                            Ok(Err(e)) | Err(e) => {
                                eprintln!("[otomasyon] görüntü alınamadı: {e:#}")
                            }
                        }
                    }
                    #[cfg(not(feature = "snapshot"))]
                    "snap" => eprintln!("[otomasyon] `snap` için --features snapshot ile derleyin"),
                    "quit" => {
                        cx.update(|_, cx| cx.quit()).ok();
                    }
                    _ => {
                        this.update_in(cx, |ws, window, cx| {
                            ws.automation_step(&cmd, &arg, window, cx)
                        })
                        .ok();
                    }
                }
                // Her adımdan sonra bir kare çizilsin.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(60))
                    .await;
            }
        })
        .detach();
    }

    fn automation_step(
        &mut self,
        cmd: &str,
        arg: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let find_conn = |name: &str, cx: &App| {
            AppState::get(cx)
                .config
                .connections
                .iter()
                .find(|c| c.display_name() == name || c.id == name)
                .map(|c| c.id.clone())
        };
        match cmd {
            "project" => self.set_project(Some(PathBuf::from(arg)), window, cx),
            "open" => {
                let path = match &self.project_root {
                    Some(root) if !Path::new(arg).is_absolute() => root.join(arg),
                    _ => PathBuf::from(arg),
                };
                self.open_file(path, None, window, cx);
            }
            "goto" => {
                let mut parts = arg.split(':').map(|p| p.parse::<u32>().unwrap_or(1));
                let (line, col) = (parts.next().unwrap_or(1), parts.next().unwrap_or(1));
                let pos = gpui_kit::component::input::Position::new(line - 1, col - 1);
                match self.active_content() {
                    Some(TabContent::File(f)) => {
                        f.update(cx, |f, cx| f.go_to(line - 1, col - 1, window, cx))
                    }
                    Some(TabContent::Console(c)) => {
                        let editor = c.read(cx).editor.clone();
                        editor.update(cx, |s, cx| s.set_cursor_position(pos, window, cx));
                    }
                    _ => {}
                }
            }
            "rkey" => {
                let p: Vec<&str> = arg.split('|').map(str::trim).collect();
                if p.len() == 3 {
                    if let Some(conn) = find_conn(p[0], cx) {
                        self.open_redis_key(conn, p[1].into(), p[2].into(), window, cx);
                    }
                }
            }
            "panel" => {
                self.left = match arg {
                    "db" => Some(LeftPanel::Database),
                    "project" => Some(LeftPanel::Project),
                    _ => None,
                }
            }
            "bottom" => {
                self.bottom_open = true;
                self.bottom_tab = match arg {
                    "search" => BottomTab::Search,
                    "usages" => BottomTab::Usages,
                    _ => BottomTab::Problems,
                };
            }
            "search" => {
                self.bottom_open = true;
                self.bottom_tab = BottomTab::Search;
                let q = arg.to_string();
                self.search_panel.update(cx, |s, cx| {
                    s.set_query(q, window, cx);
                    s.search(cx);
                });
            }
            "console" => {
                let mut parts = arg.splitn(2, '|');
                let conn = parts.next().and_then(|n| find_conn(n.trim(), cx));
                let db = parts.next().map(|d| d.trim().to_string());
                self.new_console(conn, db, None, None, window, cx);
            }
            "type" => {
                let text = arg.replace("\\n", "\n");
                match self.active_content() {
                    Some(TabContent::Console(c)) => {
                        let editor = c.read(cx).editor.clone();
                        editor.update(cx, |s, cx| s.set_value(text, window, cx));
                    }
                    Some(TabContent::File(f)) => {
                        let editor = f.read(cx).editor.clone();
                        editor.update(cx, |s, cx| s.insert(text, window, cx));
                    }
                    _ => {}
                }
            }
            "run" => {
                if let Some(TabContent::Console(c)) = self.active_content() {
                    c.update(cx, |c, cx| c.run_all(window, cx));
                }
            }
            "table" => {
                // table <bağlantı>|<veritabanı veya ->|<şema>|<tablo>
                let p: Vec<&str> = arg.split('|').map(str::trim).collect();
                if p.len() == 4 {
                    if let Some(conn) = find_conn(p[0], cx) {
                        let db = (p[1] != "-").then(|| p[1].to_string());
                        self.open_table(
                            conn,
                            db,
                            p[2].into(),
                            p[3].into(),
                            crate::db::ObjectKind::Table,
                            window,
                            cx,
                        );
                    }
                }
            }
            "dbexpand" => {
                let labels: Vec<String> = arg.split('/').map(str::to_string).collect();
                self.left = Some(LeftPanel::Database);
                self.db_panel
                    .update(cx, |p, cx| p.expand_by_labels(&labels, cx));
            }
            "terminal" => {
                if self.terminals.is_empty() {
                    self.new_terminal(window, cx);
                } else {
                    self.bottom_open = true;
                    self.bottom_tab = BottomTab::Terminal;
                }
                if !arg.is_empty() {
                    let text = arg.replace("\\n", "\r");
                    if let Some((t, _)) = self.terminals.get(self.active_terminal) {
                        t.update(cx, |t, _| t.send_text(&text));
                    }
                }
            }
            "newconn" => self.open_connection_dialog(None, window, cx),
            "quickopen" => self.on_quick_open(&QuickOpen, window, cx),
            "theme" => {
                let dark = arg != "light";
                Theme::change(
                    if dark {
                        ThemeMode::Dark
                    } else {
                        ThemeMode::Light
                    },
                    Some(window),
                    cx,
                );
                crate::apply_brand_colors(cx);
            }
            "format" => self.on_reformat(&Reformat, window, cx),
            "usages" => self.on_find_usages(&FindUsages, window, cx),
            "save" => self.on_save(&Save, window, cx),
            "close" => self.on_close_tab(&CloseTab, window, cx),
            "complete" => {
                if let Some(TabContent::Console(c)) = self.active_content() {
                    let editor = c.read(cx).editor.clone();
                    editor.update(cx, |s, cx| s.show_completions(window, cx));
                } else if let Some(TabContent::File(f)) = self.active_content() {
                    let editor = f.read(cx).editor.clone();
                    editor.update(cx, |s, cx| s.show_completions(window, cx));
                }
            }
            other => eprintln!("[otomasyon] bilinmeyen adım: {other}"),
        }
        cx.notify();
    }
}
