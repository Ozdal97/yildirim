//! SQL / Redis konsolu (DataGrip "Query Console").

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, TabSize};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AppContext as _, Context, ElementId, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, px,
};

use crate::app_state::{AppState, flatten};
use crate::config::QueryHistory;
use crate::db::{ConnectionConfig, Driver, QueryResult};
use crate::runtime;
use crate::ui::grid::GridDelegate;
use crate::ui::sql_complete::{SqlCompletion, SqlMeta};

pub enum ConsoleEvent {
    TitleChanged,
    Status(SharedString),
}

pub struct ResultTab {
    pub title: SharedString,
    pub table: Option<Entity<TableState<GridDelegate>>>,
    pub summary: SharedString,
    pub error: Option<String>,
    pub sql: String,
    _subscription: Option<Subscription>,
}

struct OutputLine {
    at: String,
    text: String,
    error: bool,
}

pub struct SqlConsole {
    pub id: String,
    pub number: usize,
    pub conn_id: Option<String>,
    pub database: Option<String>,
    schema: Option<String>,
    schema_applied: bool,
    pub editor: Entity<EditorState>,
    meta: Rc<RefCell<SqlMeta>>,
    driver: Rc<RefCell<Driver>>,
    databases: Vec<String>,
    results: Vec<ResultTab>,
    output: Vec<OutputLine>,
    /// 0 = çıktı, 1.. = sonuç sekmeleri
    active_result: usize,
    running: bool,
    /// Canlı yazma onayı verildi (tek çalıştırma için).
    write_confirmed: bool,
    started: Option<Instant>,
    _run_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ConsoleEvent> for SqlConsole {}

pub fn format_sql(sql: &str) -> String {
    let options = sqlformat::FormatOptions {
        indent: sqlformat::Indent::Spaces(4),
        uppercase: Some(true),
        lines_between_queries: 2,
        ..Default::default()
    };
    sqlformat::format(sql, &sqlformat::QueryParams::None, &options)
}

fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

impl SqlConsole {
    pub fn new(
        number: usize,
        conn_id: Option<String>,
        database: Option<String>,
        schema: Option<String>,
        initial_sql: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let driver = conn_id
            .as_deref()
            .and_then(|id| AppState::connection(cx, id))
            .map(|c| c.driver)
            .unwrap_or(Driver::Postgres);
        let meta = Rc::new(RefCell::new(SqlMeta::default()));
        let driver_cell = Rc::new(RefCell::new(driver));
        let language = if driver.is_sql() { "sql" } else { "bash" };
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language.to_string())
                .line_number(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .default_value(initial_sql.unwrap_or_default())
        });
        let completion = Rc::new(SqlCompletion {
            meta: meta.clone(),
            driver: driver_cell.clone(),
        });
        editor.update(cx, |state, cx| {
            state.lsp_mut().completion_provider = Some(completion);
            cx.notify();
        });
        let sub = cx.subscribe_in(
            &editor,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter {
                    secondary: true,
                    shift,
                } = event
                {
                    if *shift {
                        this.run_all(window, cx);
                    } else {
                        this.run_current(window, cx);
                    }
                }
            },
        );

        let mut console = Self {
            id: uuid::Uuid::new_v4().to_string(),
            number,
            conn_id,
            database,
            schema,
            schema_applied: false,
            editor,
            meta,
            driver: driver_cell,
            databases: Vec::new(),
            results: Vec::new(),
            output: Vec::new(),
            active_result: 0,
            running: false,
            write_confirmed: false,
            started: None,
            _run_task: Task::ready(()),
            _subscriptions: vec![sub],
        };
        console.load_metadata(cx);
        console
    }

    pub fn title(&self, cx: &gpui_kit::App) -> SharedString {
        let conn = self
            .connection(cx)
            .map(|c| c.display_name())
            .unwrap_or_else(|| "bağlantı yok".into());
        match &self.database {
            Some(db) => format!("{conn} · {db}").into(),
            None => format!("konsol {} · {conn}", self.number).into(),
        }
    }

    pub fn connection(&self, cx: &gpui_kit::App) -> Option<ConnectionConfig> {
        self.conn_id
            .as_deref()
            .and_then(|id| AppState::connection(cx, id))
    }

    fn purpose(&self) -> String {
        format!("console:{}", self.id)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Otomatik tamamlama için şema bilgisini ve veritabanı listesini yükler.
    fn load_metadata(&mut self, cx: &mut Context<Self>) {
        let Some(cfg) = self.connection(cx) else {
            return;
        };
        *self.driver.borrow_mut() = cfg.driver;
        let db = AppState::db(cx);
        let database = self.database.clone();
        let fut = runtime::spawn(async move {
            let meta_db = if cfg.driver.session_per_database() {
                database.clone()
            } else {
                None
            };
            let s = db.session(&cfg, meta_db.as_deref(), "meta").await?;
            let databases = s.list_databases().await.unwrap_or_default();
            let columns = s
                .completion_columns(database.as_deref())
                .await
                .unwrap_or_default();
            anyhow::Ok((databases, columns))
        });
        cx.spawn(async move |this, cx| {
            if let Ok((databases, columns)) = flatten(fut.await) {
                this.update(cx, |this, cx| {
                    this.databases = databases;
                    *this.meta.borrow_mut() = SqlMeta::from_columns(columns);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub fn set_connection(
        &mut self,
        conn_id: String,
        database: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let db = AppState::db(cx);
        if let Some(old) = self.conn_id.clone() {
            let purpose = self.purpose();
            cx.background_spawn(runtime::spawn(async move {
                db.close_matching(&old, Some(&purpose)).await
            }))
            .detach();
        }
        let driver = AppState::connection(cx, &conn_id)
            .map(|c| c.driver)
            .unwrap_or(Driver::Postgres);
        self.conn_id = Some(conn_id);
        self.database = database;
        self.schema = None;
        self.schema_applied = false;
        self.databases.clear();
        let language = if driver.is_sql() { "sql" } else { "bash" };
        self.editor
            .update(cx, |s, cx| s.set_highlighter(language.to_string(), cx));
        let _ = window;
        self.load_metadata(cx);
        cx.emit(ConsoleEvent::TitleChanged);
        cx.notify();
    }

    fn log(&mut self, text: impl Into<String>, error: bool) {
        self.output.push(OutputLine {
            at: now_hms(),
            text: text.into(),
            error,
        });
        if self.output.len() > 500 {
            self.output.remove(0);
        }
    }

    /// İmlecin altındaki ifadeyi (veya seçimi) çalıştırır.
    pub fn run_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.editor.read(cx);
        let selected = state.selected_value().to_string();
        let text = state.value().to_string();
        let cursor = state.cursor();
        let driver = *self.driver.borrow();
        let statements: Vec<String> = if !selected.trim().is_empty() {
            if !driver.is_sql() {
                vec![selected]
            } else {
                crate::db::split::split_statements(&selected)
                    .into_iter()
                    .map(|s| s.sql)
                    .collect()
            }
        } else if !driver.is_sql() {
            let line_start = text[..cursor.min(text.len())]
                .rfind('\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            let line_end = text[cursor.min(text.len())..]
                .find('\n')
                .map(|i| cursor + i)
                .unwrap_or(text.len());
            vec![text[line_start..line_end].to_string()]
        } else {
            crate::db::split::statement_at(&text, cursor)
                .map(|s| vec![s.sql])
                .unwrap_or_default()
        };
        self.execute(statements, window, cx);
    }

    pub fn run_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value().to_string();
        let statements = if !self.driver.borrow().is_sql() {
            vec![text]
        } else {
            crate::db::split::split_statements(&text)
                .into_iter()
                .map(|s| s.sql)
                .collect()
        };
        self.execute(statements, window, cx);
    }

    fn execute(&mut self, statements: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let statements: Vec<String> = statements
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect();
        if statements.is_empty() || self.running {
            return;
        }
        let Some(cfg) = self.connection(cx) else {
            self.log("Önce bir bağlantı seçin.", true);
            self.active_result = 0;
            cx.notify();
            return;
        };
        if cfg.read_only {
            for stmt in &statements {
                if let Err(reason) = crate::db::guard::check_read_only(cfg.driver, stmt) {
                    self.log(format!("⛔ {reason}"), true);
                    self.active_result = 0;
                    cx.emit(ConsoleEvent::Status(reason.into()));
                    cx.notify();
                    return;
                }
            }
        }
        // Yazılabilir canlı bağlantıda yazma ifadeleri önce onaylanır.
        if cfg.environment.is_prod() && !cfg.read_only && !self.write_confirmed {
            let writes: Vec<String> = statements
                .iter()
                .filter(|s| crate::db::guard::check_read_only(cfg.driver, s).is_err())
                .cloned()
                .collect();
            if !writes.is_empty() {
                let preview: String = writes
                    .iter()
                    .map(|s| s.chars().take(300).collect::<String>())
                    .collect::<Vec<_>>()
                    .join(";\n\n");
                let view = cx.entity();
                let all = statements.clone();
                let title = format!(
                    "CANLI veritabanında {} yazma ifadesi çalıştırılsın mı? ({})",
                    writes.len(),
                    cfg.display_name()
                );
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let view = view.clone();
                    let all = all.clone();
                    alert
                        .title(title.clone())
                        .description(preview.clone())
                        .show_cancel(true)
                        .cancel_text("Vazgeç")
                        .ok_text("Canlıda Çalıştır")
                        .on_ok(move |_, window, cx| {
                            let all = all.clone();
                            view.update(cx, |this, cx| {
                                this.write_confirmed = true;
                                this.execute(all, window, cx);
                                this.write_confirmed = false;
                            });
                            true
                        })
                });
                return;
            }
        }
        let db = AppState::db(cx);
        let purpose = self.purpose();
        let database = match cfg.driver {
            Driver::Sqlite => None,
            _ => self.database.clone(),
        };
        let max_rows = AppState::get(cx).config.max_rows;
        let set_schema = match (&self.schema, self.schema_applied, cfg.driver) {
            (Some(schema), false, Driver::Postgres) => Some(format!(
                "SET search_path TO {}, public",
                Driver::Postgres.ident(schema)
            )),
            _ => None,
        };
        self.schema_applied = true;
        let conn_id = cfg.id.clone();
        for s in &statements {
            QueryHistory::append(&conn_id, s);
        }

        self.running = true;
        self.started = Some(Instant::now());
        let first = statements[0]
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(80)
            .collect::<String>();
        self.log(
            format!(
                "▶ {first}{}",
                if statements.len() > 1 {
                    format!("  (+{} ifade)", statements.len() - 1)
                } else {
                    String::new()
                }
            ),
            false,
        );
        cx.notify();

        let fut = runtime::spawn(async move {
            let session = db.session(&cfg, database.as_deref(), &purpose).await?;
            if let Some(sql) = set_schema {
                let _ = session.execute(&sql, 0).await;
            }
            let mut outcomes: Vec<(String, Result<Vec<QueryResult>, String>)> = Vec::new();
            for stmt in statements {
                let started = Instant::now();
                match session.execute(&stmt, max_rows).await {
                    Ok(mut results) => {
                        for r in results.iter_mut() {
                            if r.elapsed.is_zero() {
                                r.elapsed = started.elapsed();
                            }
                            if r.statement.is_empty() {
                                r.statement = stmt.clone();
                            }
                        }
                        outcomes.push((stmt, Ok(results)));
                    }
                    Err(err) => {
                        outcomes.push((stmt, Err(format!("{err:#}"))));
                        break;
                    }
                }
            }
            if session.is_closed() {
                db.forget_if_broken(&conn_id, database.as_deref(), &purpose)
                    .await;
            }
            anyhow::Ok(outcomes)
        });

        self._run_task = cx.spawn_in(window, async move |this, cx| {
            let outcome = flatten(fut.await);
            this.update_in(cx, |this, window, cx| {
                this.running = false;
                this.apply_outcome(outcome, window, cx);
            })
            .ok();
        });
    }

    fn apply_outcome(
        &mut self,
        outcome: anyhow::Result<Vec<(String, Result<Vec<QueryResult>, String>)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let total = self.started.take().map(|s| s.elapsed()).unwrap_or_default();
        let outcomes = match outcome {
            Ok(o) => o,
            Err(err) => {
                let message = match self.connection(cx) {
                    Some(cfg) => crate::db::explain_error(&cfg, &format!("{err:#}")),
                    None => format!("{err:#}"),
                };
                self.log(format!("Bağlantı hatası: {message}"), true);
                self.active_result = 0;
                cx.emit(ConsoleEvent::Status("Bağlantı hatası".into()));
                cx.notify();
                return;
            }
        };
        let mut new_tabs = Vec::new();
        let mut had_error = false;
        for (stmt, result) in outcomes {
            match result {
                Err(err) => {
                    had_error = true;
                    let first = stmt
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(60)
                        .collect::<String>();
                    self.log(format!("✖ {first}\n{err}"), true);
                }
                Ok(results) => {
                    for r in results {
                        let summary: SharedString = r.summary().into();
                        if r.has_rows() {
                            self.log(format!("✔ {summary}"), false);
                            new_tabs.push(self.make_result_tab(r, window, cx));
                        } else {
                            let first = r
                                .statement
                                .lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(60)
                                .collect::<String>();
                            self.log(format!("✔ {first} — {summary}"), false);
                        }
                    }
                }
            }
        }
        if !new_tabs.is_empty() {
            // DataGrip gibi: sabitlenmemiş eski sonuçları yenileriyle değiştir.
            self.results = new_tabs;
            for (i, tab) in self.results.iter_mut().enumerate() {
                tab.title = format!("Sonuç {}", i + 1).into();
            }
            self.active_result = if had_error { 0 } else { 1 };
        } else {
            self.active_result = 0;
        }
        cx.emit(ConsoleEvent::Status(
            format!(
                "{} · toplam {:.0} ms",
                if had_error { "Hata" } else { "Tamamlandı" },
                total.as_secs_f64() * 1000.0
            )
            .into(),
        ));
        cx.notify();
    }

    fn make_result_tab(
        &mut self,
        result: QueryResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ResultTab {
        let summary: SharedString = result.summary().into();
        let sql = result.statement.clone();
        let mut delegate = GridDelegate::new(&result);
        delegate.driver = Some(*self.driver.borrow());
        delegate.table_name = guess_table_name(&sql);
        let table = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .cell_selectable(true)
                .col_resizable(true)
                .sortable(true)
        });
        let sub = cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
            let cell = match event {
                TableEvent::SelectCell(r, c)
                | TableEvent::RightClickedCell(r, c)
                | TableEvent::DoubleClickedCell(r, c) => Some((*r, *c)),
                _ => None,
            };
            if let Some(cell) = cell {
                table.update(cx, |t, _| t.delegate_mut().active_cell = Some(cell));
            }
        });
        ResultTab {
            title: "Sonuç".into(),
            table: Some(table),
            summary,
            error: None,
            sql,
            _subscription: Some(sub),
        }
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.running {
            return;
        }
        let Some(conn_id) = self.conn_id.clone() else {
            return;
        };
        let db = AppState::db(cx);
        let database = self.database.clone();
        let purpose = self.purpose();
        let driver = *self.driver.borrow();
        let database = if driver == Driver::Sqlite {
            None
        } else {
            database
        };
        let fut = runtime::spawn(async move {
            match db.existing(&conn_id, database.as_deref(), &purpose).await {
                Some(s) => s.cancel().await,
                None => Ok(()),
            }
        });
        self.log("İptal isteniyor…", false);
        cx.spawn(async move |this, cx| {
            if let Err(err) = flatten(fut.await) {
                this.update(cx, |this, cx| {
                    this.log(format!("İptal edilemedi: {err:#}"), true);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    pub fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.driver.borrow().is_sql() {
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        let formatted = format_sql(&text);
        self.editor
            .update(cx, |s, cx| s.replace_all(formatted, window, cx));
    }

    fn export(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.active_table() else {
            return;
        };
        let content = {
            let grid = table.read(cx).delegate();
            let rows = grid.rows_for_export(None);
            if json {
                grid.to_json(&rows)
            } else {
                grid.to_delimited(&rows, ',', true)
            }
        };
        let dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let name = if json { "sonuc.json" } else { "sonuc.csv" };
        let path = cx.prompt_for_new_path(&dir, Some(name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let result = std::fs::write(&path, content);
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.log(format!("Dışa aktarıldı: {}", path.display()), false),
                    Err(err) => this.log(format!("Dışa aktarılamadı: {err}"), true),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn active_table(&self) -> Option<Entity<TableState<GridDelegate>>> {
        self.active_result
            .checked_sub(1)
            .and_then(|i| self.results.get(i))
            .and_then(|t| t.table.clone())
    }

    fn insert_history(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |s, cx| {
            s.insert(format!("{sql}\n"), window, cx);
            s.focus(window, cx);
        });
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let conn = self.connection(cx);
        let conn_label: SharedString = conn
            .as_ref()
            .map(|c| c.display_name())
            .unwrap_or_else(|| "Bağlantı seç".into())
            .into();
        let db_label: SharedString = self
            .database
            .clone()
            .unwrap_or_else(|| "varsayılan veritabanı".into())
            .into();
        let view = cx.entity();
        let view2 = cx.entity();
        let view3 = cx.entity();
        let databases = self.databases.clone();
        let conn_id = self.conn_id.clone();
        let history: Vec<String> = match &self.conn_id {
            Some(id) => QueryHistory::load()
                .entries
                .into_iter()
                .filter(|e| &e.connection_id == id)
                .take(25)
                .map(|e| e.sql)
                .collect(),
            None => Vec::new(),
        };
        let elapsed = self
            .started
            .map(|s| format!("{:.1} sn", s.elapsed().as_secs_f64()));

        h_flex()
            .h(px(36.))
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Button::new("run")
                    .small()
                    .ghost()
                    .icon(Icon::new(Lucide::Play).text_color(theme.success))
                    .tooltip("İmleçteki ifadeyi çalıştır (⌘↵)")
                    .disabled(self.running)
                    .on_click(cx.listener(|this, _, window, cx| this.run_current(window, cx))),
            )
            .child(
                Button::new("run-all")
                    .small()
                    .ghost()
                    .icon(Icon::new(Lucide::ChevronsRight).text_color(theme.success))
                    .tooltip("Tümünü çalıştır (⌘⇧↵)")
                    .disabled(self.running)
                    .on_click(cx.listener(|this, _, window, cx| this.run_all(window, cx))),
            )
            .child(
                Button::new("stop")
                    .small()
                    .ghost()
                    .icon(Icon::new(Lucide::Square).text_color(if self.running {
                        theme.danger
                    } else {
                        theme.muted_foreground
                    }))
                    .tooltip("Sorguyu iptal et")
                    .disabled(!self.running)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            )
            .child(div().w(px(1.)).h(px(18.)).bg(theme.border).mx_1())
            .child(
                Button::new("conn")
                    .small()
                    .ghost()
                    .icon(Icon::new(Lucide::Database))
                    .label(conn_label)
                    .dropdown_menu(move |menu, _, cx| {
                        let connections = AppState::get(cx).config.connections.clone();
                        let mut menu = menu;
                        if connections.is_empty() {
                            menu = menu.item(PopupMenuItem::label("Kayıtlı bağlantı yok"));
                        }
                        for c in connections {
                            let v = view.clone();
                            let id = c.id.clone();
                            let db = (c.driver != Driver::Sqlite && !c.database.is_empty())
                                .then(|| c.database.clone());
                            menu = menu.item(
                                PopupMenuItem::new(format!(
                                    "{} · {}",
                                    c.display_name(),
                                    c.driver.label()
                                ))
                                .on_click(move |_, window, cx| {
                                    let (id, db) = (id.clone(), db.clone());
                                    v.update(cx, |this, cx| {
                                        this.set_connection(id, db, window, cx)
                                    });
                                }),
                            );
                        }
                        menu
                    }),
            )
            .when_some_dbs(
                conn_id.is_some() && conn.as_ref().is_some_and(|c| c.driver != Driver::Sqlite),
                |row| {
                    row.child(
                        Button::new("database")
                            .small()
                            .ghost()
                            .icon(Icon::new(Lucide::Layers))
                            .label(db_label)
                            .dropdown_menu(move |menu, _, _| {
                                let mut menu = menu;
                                for db in &databases {
                                    let v = view2.clone();
                                    let (db, conn) =
                                        (db.clone(), conn_id.clone().unwrap_or_default());
                                    menu = menu.item(PopupMenuItem::new(db.clone()).on_click(
                                        move |_, window, cx| {
                                            let (db, conn) = (db.clone(), conn.clone());
                                            v.update(cx, |this, cx| {
                                                this.set_connection(conn, Some(db), window, cx)
                                            });
                                        },
                                    ));
                                }
                                if databases.is_empty() {
                                    menu = menu.item(PopupMenuItem::label(
                                        "Veritabanı listesi yükleniyor…",
                                    ));
                                }
                                menu
                            }),
                    )
                },
            )
            .child(div().w(px(1.)).h(px(18.)).bg(theme.border).mx_1())
            .children(conn.as_ref().filter(|c| c.environment.is_prod()).map(|_| {
                div()
                    .px_1p5()
                    .rounded(px(3.))
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::BOLD)
                    .text_color(gpui_kit::rgb(0xf85149))
                    .bg(gpui_kit::rgba(0xf8514926))
                    .child("PROD")
            }))
            .children(conn.as_ref().filter(|c| c.read_only).map(|_| {
                h_flex()
                    .gap_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(Lucide::Lock).size_3())
                    .child("salt okunur")
            }))
            .child(
                Button::new("format")
                    .small()
                    .ghost()
                    .icon(Icon::new(Lucide::WandSparkles))
                    .tooltip("SQL'i biçimlendir (⌘⌥L)")
                    .on_click(cx.listener(|this, _, window, cx| this.format(window, cx))),
            )
            .child(
                Button::new("history")
                    .small()
                    .ghost()
                    .icon(Icon::new(Lucide::Clock))
                    .tooltip("Sorgu geçmişi")
                    .dropdown_menu(move |menu, _, _| {
                        let mut menu = menu.max_h(px(420.)).scrollable(true);
                        if history.is_empty() {
                            menu = menu.item(PopupMenuItem::label("Geçmiş boş"));
                        }
                        for sql in &history {
                            let v = view3.clone();
                            let label: String = sql.replace('\n', " ").chars().take(70).collect();
                            let sql = sql.clone();
                            menu = menu.item(PopupMenuItem::new(label).on_click(
                                move |_, window, cx| {
                                    let sql = sql.clone();
                                    v.update(cx, |this, cx| this.insert_history(sql, window, cx));
                                },
                            ));
                        }
                        menu
                    }),
            )
            .child(div().flex_1())
            .children(self.running.then(|| {
                h_flex()
                    .gap_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child(format!("Çalışıyor {}", elapsed.unwrap_or_default()))
            }))
    }

    fn render_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let active = self.active_result;
        let mut tabs = vec![("Çıktı".to_string(), None::<SharedString>)];
        for r in &self.results {
            tabs.push((r.title.to_string(), Some(r.summary.clone())));
        }
        let strip = h_flex()
            .h(px(30.))
            .px_1()
            .gap_0p5()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.tab_bar)
            .children(tabs.into_iter().enumerate().map(|(ix, (title, summary))| {
                let selected = ix == active;
                h_flex()
                    .id(ElementId::Name(format!("rtab-{ix}").into()))
                    .h_full()
                    .px_3()
                    .gap_2()
                    .text_sm()
                    .cursor_pointer()
                    .border_b_2()
                    .border_color(if selected {
                        theme.primary
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .text_color(if selected {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .hover(|s| s.bg(theme.list_hover))
                    .child(
                        Icon::new(if ix == 0 {
                            Lucide::ScrollText
                        } else {
                            Lucide::Table
                        })
                        .size_3p5(),
                    )
                    .child(title)
                    .children(
                        summary
                            .map(|s| div().text_xs().text_color(theme.muted_foreground).child(s)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_result = ix;
                        cx.notify();
                    }))
            }))
            .child(div().flex_1())
            .when_some_dbs(self.active_table().is_some(), |row| {
                row.child(
                    Button::new("export-csv")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(Lucide::Download))
                        .label("CSV")
                        .tooltip("CSV olarak dışa aktar")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.export(false, window, cx)),
                        ),
                )
                .child(
                    Button::new("export-json")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(Lucide::Download))
                        .label("JSON")
                        .tooltip("JSON olarak dışa aktar")
                        .on_click(cx.listener(|this, _, window, cx| this.export(true, window, cx))),
                )
            });

        let body = if active == 0 {
            v_flex()
                .id("console-output")
                .size_full()
                .p_2()
                .gap_1()
                .overflow_y_scroll()
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .children(if self.output.is_empty() {
                    vec![
                        div()
                            .text_color(theme.muted_foreground)
                            .child("Sorgu yazıp ⌘↵ (Windows'ta Ctrl+Enter) ile çalıştırın.")
                            .into_any_element(),
                    ]
                } else {
                    self.output
                        .iter()
                        .map(|line| {
                            h_flex()
                                .items_start()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(theme.muted_foreground)
                                        .child(line.at.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(if line.error {
                                            theme.danger
                                        } else {
                                            theme.foreground
                                        })
                                        .child(line.text.clone()),
                                )
                                .into_any_element()
                        })
                        .collect()
                })
                .into_any_element()
        } else if let Some(table) = self.active_table() {
            DataTable::new(&table)
                .stripe(true)
                .bordered(false)
                .into_any_element()
        } else {
            div().into_any_element()
        };

        v_flex()
            .size_full()
            .child(strip)
            .child(div().flex_1().min_h_0().child(body))
    }
}

impl Drop for SqlConsole {
    fn drop(&mut self) {
        // Oturum kapatma Workspace tarafından yapılır (`close_console`).
    }
}

impl Render for SqlConsole {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let split_id = ElementId::Name(format!("console-split-{}", self.id).into());
        v_flex()
            .size_full()
            .key_context("SqlConsole")
            .child(self.render_toolbar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable(split_id)
                        .child(
                            resizable_panel().size(px(260.)).child(
                                Editor::new(&self.editor)
                                    .bordered(false)
                                    .h_full()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(px(13.)),
                            ),
                        )
                        .child(resizable_panel().child(self.render_results(cx))),
                ),
            )
    }
}

/// `SELECT ... FROM tablo` ifadesinden tablo adını tahmin eder (INSERT olarak kopyalama için).
fn guess_table_name(sql: &str) -> Option<String> {
    let lower = sql.to_lowercase();
    let idx = lower.find(" from ")?;
    let rest = sql[idx + 6..].trim_start();
    let name: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != ';' && *c != ',' && *c != ')')
        .collect();
    (!name.is_empty()).then_some(name)
}

trait WhenSome: Sized {
    fn when_some_dbs(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }
}

impl WhenSome for gpui_kit::Div {}
