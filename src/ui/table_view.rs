//! Tablo verisi düzenleyicisi (DataGrip "Table Editor") ve Redis anahtar görüntüleyicisi.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::table::{ColumnSort, DataTable, TableEvent, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Task, Window, div, px,
};

use crate::app_state::{AppState, flatten};
use crate::db::{Driver, ObjectKind, QueryResult, TableDetails};
use crate::runtime;
use crate::ui::grid::GridDelegate;

pub enum TableViewEvent {
    Status(SharedString),
}

pub struct TableView {
    pub conn_id: String,
    pub database: Option<String>,
    pub schema: String,
    pub table: String,
    kind: ObjectKind,
    driver: Driver,
    read_only: bool,
    details: Option<TableDetails>,
    grid: Entity<TableState<GridDelegate>>,
    filter: Entity<InputState>,
    order: Entity<InputState>,
    page: usize,
    page_size: usize,
    total: Option<u64>,
    loading: bool,
    error: Option<String>,
    last_sql: String,
    _task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TableViewEvent> for TableView {}

impl TableView {
    pub fn new(
        conn_id: String,
        database: Option<String>,
        schema: String,
        table: String,
        kind: ObjectKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let driver = AppState::connection(cx, &conn_id)
            .map(|c| c.driver)
            .unwrap_or(Driver::Postgres);
        let read_only = AppState::connection(cx, &conn_id).is_some_and(|c| c.read_only);
        let page_size = AppState::get(cx).config.page_size;
        let grid = cx.new(|cx| {
            TableState::new(GridDelegate::new(&QueryResult::default()), window, cx)
                .cell_selectable(true)
                .col_resizable(true)
                .sortable(true)
        });
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder("WHERE  ör. id > 10 AND ad LIKE 'A%'")
        });
        let order = cx.new(|cx| InputState::new(window, cx).placeholder("ORDER BY  ör. id DESC"));

        // Sütun başlığına tıklayınca sunucu tarafında sırala.
        let weak = cx.entity().downgrade();
        grid.update(cx, |state, _| {
            state.delegate_mut().driver = Some(driver);
            state.delegate_mut().server_sort = Some(Box::new(move |col_ix, sort, _window, cx| {
                weak.update(cx, |this, cx| this.sort_by_column(col_ix, sort, cx))
                    .ok();
            }));
        });

        let subs = vec![
            cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.page = 0;
                    this.total = None;
                    this.reload(cx);
                }
            }),
            cx.subscribe_in(&order, window, |this, _, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.page = 0;
                    this.reload(cx);
                }
            }),
            cx.subscribe_in(
                &grid,
                window,
                |this, grid, event: &TableEvent, window, cx| {
                    let cell = match event {
                        TableEvent::SelectCell(r, c) | TableEvent::RightClickedCell(r, c) => {
                            Some((*r, *c))
                        }
                        TableEvent::DoubleClickedCell(r, c) => {
                            this.edit_cell(*r, *c, window, cx);
                            Some((*r, *c))
                        }
                        _ => None,
                    };
                    if let Some(cell) = cell {
                        grid.update(cx, |t, _| t.delegate_mut().active_cell = Some(cell));
                    }
                },
            ),
        ];

        let mut view = Self {
            conn_id,
            database,
            schema,
            table,
            kind,
            driver,
            read_only,
            details: None,
            grid,
            filter,
            order,
            page: 0,
            page_size,
            total: None,
            loading: false,
            error: None,
            last_sql: String::new(),
            _task: Task::ready(()),
            _subscriptions: subs,
        };
        view.reload(cx);
        view
    }

    pub fn title(&self) -> SharedString {
        self.table.clone().into()
    }

    fn qualified(&self) -> String {
        let schema = match self.driver {
            Driver::Postgres | Driver::MySql | Driver::MsSql => Some(self.schema.as_str()),
            _ => None,
        };
        self.driver.qualified(schema, &self.table)
    }

    fn editable(&self) -> bool {
        !self.read_only
            && self.kind == ObjectKind::Table
            && self
                .details
                .as_ref()
                .is_some_and(|d| !d.primary_key().is_empty())
    }

    fn sort_by_column(&mut self, col_ix: usize, sort: ColumnSort, cx: &mut Context<Self>) {
        let Some(name) = self
            .grid
            .read(cx)
            .delegate()
            .columns
            .get(col_ix)
            .map(|c| c.name.clone())
        else {
            return;
        };
        let clause = match sort {
            ColumnSort::Ascending => format!("{} ASC", self.driver.ident(&name)),
            ColumnSort::Descending => format!("{} DESC", self.driver.ident(&name)),
            ColumnSort::Default => String::new(),
        };
        // Kendi güncellememizin içinde tablo durumunu güncellemeyelim; bir sonraki karede yap.
        let order = self.order.clone();
        cx.spawn(async move |this, cx| {
            cx.update(|cx| {
                if let Some(window) = cx.active_window() {
                    window
                        .update(cx, |_, window, cx| {
                            order.update(cx, |s, cx| s.set_value(clause.clone(), window, cx));
                        })
                        .ok();
                }
            });
            this.update(cx, |this, cx| {
                this.page = 0;
                this.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(cfg) = AppState::connection(cx, &self.conn_id) else {
            self.error = Some("Bağlantı bulunamadı".into());
            cx.notify();
            return;
        };
        let filter = self.filter.read(cx).value().trim().to_string();
        let order = self.order.read(cx).value().trim().to_string();
        let mut sql = format!("SELECT * FROM {}", self.qualified());
        if !filter.is_empty() {
            sql.push_str(&format!(" WHERE {filter}"));
        }
        if self.driver == Driver::MsSql {
            // SQL Server: OFFSET/FETCH bir ORDER BY gerektirir.
            let order = if order.is_empty() {
                "(SELECT NULL)".to_string()
            } else {
                order
            };
            sql.push_str(&format!(
                " ORDER BY {order} OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
                self.page * self.page_size,
                self.page_size
            ));
        } else {
            if !order.is_empty() {
                sql.push_str(&format!(" ORDER BY {order}"));
            }
            sql.push_str(&format!(
                " LIMIT {} OFFSET {}",
                self.page_size,
                self.page * self.page_size
            ));
        }
        self.last_sql = sql.clone();

        let need_details = self.details.is_none();
        let (schema, table) = (self.schema.clone(), self.table.clone());
        let db = AppState::db(cx);
        let database = if cfg.driver == Driver::Sqlite {
            None
        } else {
            self.database.clone()
        };
        let page_size = self.page_size;
        let fut = runtime::spawn(async move {
            let s = db.session(&cfg, database.as_deref(), "data").await?;
            let details = if need_details {
                Some(s.table_details(&schema, &table).await.unwrap_or_default())
            } else {
                None
            };
            let result = s.query(&sql).await?;
            anyhow::Ok((details, result))
        });
        self.loading = true;
        self.error = None;
        cx.notify();
        self._task = cx.spawn(async move |this, cx| {
            let outcome = flatten(fut.await);
            this.update(cx, |this, cx| {
                this.loading = false;
                match outcome {
                    Ok((details, result)) => {
                        if let Some(d) = details {
                            this.details = Some(d);
                        }
                        let count = result.rows.len();
                        let summary = result.summary();
                        this.grid.update(cx, |state, cx| {
                            state
                                .delegate_mut()
                                .set_data(result.columns.clone(), result.rows);
                            state.delegate_mut().table_name = Some(this_qualified(
                                &state.delegate().driver,
                                &this.schema,
                                &this.table,
                            ));
                            state.refresh(cx);
                            cx.notify();
                        });
                        if count < page_size && this.total.is_none() {
                            this.total = Some((this.page * page_size + count) as u64);
                        }
                        cx.emit(TableViewEvent::Status(summary.into()));
                    }
                    Err(err) => this.error = Some(format!("{err:#}")),
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn count_rows(&mut self, cx: &mut Context<Self>) {
        let Some(cfg) = AppState::connection(cx, &self.conn_id) else {
            return;
        };
        let filter = self.filter.read(cx).value().trim().to_string();
        let mut sql = format!("SELECT COUNT(*) FROM {}", self.qualified());
        if !filter.is_empty() {
            sql.push_str(&format!(" WHERE {filter}"));
        }
        let db = AppState::db(cx);
        let database = if cfg.driver == Driver::Sqlite {
            None
        } else {
            self.database.clone()
        };
        let fut = runtime::spawn(async move {
            let s = db.session(&cfg, database.as_deref(), "data").await?;
            s.query(&sql).await
        });
        cx.spawn(async move |this, cx| {
            let res = flatten(fut.await);
            this.update(cx, |this, cx| {
                match res {
                    Ok(r) => {
                        this.total = r
                            .rows
                            .first()
                            .and_then(|row| row.first().cloned().flatten())
                            .and_then(|v| v.parse().ok())
                    }
                    Err(err) => this.error = Some(format!("{err:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn edit_cell(&mut self, row: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (data_row, value, col_name) = {
            let grid = self.grid.read(cx).delegate();
            let Some(data_row) = grid.data_row(row) else {
                return;
            };
            let inserted = data_row >= grid.inserted_from;
            if !inserted && !self.editable() {
                cx.emit(TableViewEvent::Status(if self.kind != ObjectKind::Table {
                    "Görünümler düzenlenemez".into()
                } else {
                    "Birincil anahtar olmadığı için düzenleme kapalı".into()
                }));
                return;
            }
            (
                data_row,
                grid.value(data_row, col),
                grid.columns
                    .get(col)
                    .map(|c| c.name.clone())
                    .unwrap_or_default(),
            )
        };
        let was_null = value.is_none();
        let text =
            cx.new(|cx| TextareaState::new(window, cx).default_value(value.unwrap_or_default()));
        text.update(cx, |s, cx| s.focus(window, cx));
        let grid = self.grid.clone();
        let view = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = cx.theme().clone();
            let (grid1, grid2, view1, view2, text1) = (
                grid.clone(),
                grid.clone(),
                view.clone(),
                view.clone(),
                text.clone(),
            );
            dialog
                .title(format!("{col_name} değerini düzenle"))
                .w(px(560.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(div().h(px(220.)).child(Textarea::new(&text).h_full()))
                        .children(was_null.then(|| {
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("Şu anki değer: NULL")
                        })),
                )
                .footer(
                    h_flex()
                        .gap_2()
                        .w_full()
                        .child(Button::new("set-null").label("NULL yap").on_click(
                            move |_, window, cx| {
                                grid1.update(cx, |g, cx| {
                                    g.delegate_mut().edits.insert((data_row, col), None);
                                    cx.notify();
                                });
                                view1.update(cx, |_, cx| cx.notify());
                                window.close_dialog(cx);
                            },
                        ))
                        .child(div().flex_1())
                        .child(
                            Button::new("cancel-edit")
                                .ghost()
                                .label("İptal")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("ok-edit").primary().label("Tamam").on_click(
                            move |_, window, cx| {
                                let v = text1.read(cx).value().to_string();
                                grid2.update(cx, |g, cx| {
                                    let d = g.delegate_mut();
                                    if d.original(data_row, col).as_deref() == Some(v.as_str())
                                        && data_row < d.inserted_from
                                    {
                                        d.edits.remove(&(data_row, col));
                                    } else {
                                        d.edits.insert((data_row, col), Some(v));
                                    }
                                    cx.notify();
                                });
                                view2.update(cx, |_, cx| cx.notify());
                                window.close_dialog(cx);
                            },
                        )),
                )
        });
    }

    fn add_row(&mut self, cx: &mut Context<Self>) {
        self.grid.update(cx, |g, cx| {
            let row = g.delegate_mut().add_row();
            g.refresh(cx);
            g.scroll_to_row(row, cx);
            cx.notify();
        });
        cx.notify();
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        if !self.editable() {
            cx.emit(TableViewEvent::Status(
                "Birincil anahtar olmadan satır silinemez".into(),
            ));
            return;
        }
        self.grid.update(cx, |g, cx| {
            let row = g
                .selected_cell()
                .map(|(r, _)| r)
                .or_else(|| g.selected_row());
            if let Some(data_row) = row.and_then(|r| g.delegate().data_row(r)) {
                g.delegate_mut().toggle_deleted(data_row);
                g.refresh(cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.grid.update(cx, |g, cx| {
            g.delegate_mut().revert();
            g.refresh(cx);
            cx.notify();
        });
        cx.notify();
    }

    /// Bekleyen değişiklikleri SQL'e çevirir.
    fn pending_statements(&self, cx: &Context<Self>) -> Vec<String> {
        let grid = self.grid.read(cx).delegate();
        let d = self.driver;
        let table = self.qualified();
        let pk = self
            .details
            .as_ref()
            .map(|d| d.primary_key())
            .unwrap_or_default();
        let col_ix = |name: &str| grid.columns.iter().position(|c| c.name == name);
        let literal = |v: &Option<String>| match v {
            None => "NULL".to_string(),
            Some(v) => d.quote_literal(v),
        };
        let where_pk = |row: usize| -> Option<String> {
            let parts: Option<Vec<String>> = pk
                .iter()
                .map(|k| {
                    let ix = col_ix(k)?;
                    let orig = grid.original(row, ix);
                    Some(match orig {
                        None => format!("{} IS NULL", d.ident(k)),
                        Some(v) => format!("{} = {}", d.ident(k), d.quote_literal(&v)),
                    })
                })
                .collect();
            parts.filter(|p| !p.is_empty()).map(|p| p.join(" AND "))
        };

        let mut stmts = Vec::new();
        let mut deleted: Vec<usize> = grid.deleted.iter().copied().collect();
        deleted.sort();
        for row in &deleted {
            if let Some(w) = where_pk(*row) {
                stmts.push(format!("DELETE FROM {table} WHERE {w}"));
            }
        }
        let mut edited_rows: Vec<usize> = grid
            .edits
            .keys()
            .map(|(r, _)| *r)
            .filter(|r| *r < grid.inserted_from && !grid.deleted.contains(r))
            .collect();
        edited_rows.sort();
        edited_rows.dedup();
        for row in edited_rows {
            let mut sets: Vec<(usize, String)> = grid
                .edits
                .iter()
                .filter(|((r, _), _)| *r == row)
                .map(|((_, c), v)| {
                    (
                        *c,
                        format!("{} = {}", d.ident(&grid.columns[*c].name), literal(v)),
                    )
                })
                .collect();
            sets.sort_by_key(|(c, _)| *c);
            if let Some(w) = where_pk(row) {
                let sets: Vec<String> = sets.into_iter().map(|(_, s)| s).collect();
                stmts.push(format!("UPDATE {table} SET {} WHERE {w}", sets.join(", ")));
            }
        }
        for row in grid.inserted_from..grid.rows.len() {
            let mut cols = Vec::new();
            let mut vals = Vec::new();
            for (c, col) in grid.columns.iter().enumerate() {
                if let Some(v) = grid.edits.get(&(row, c)) {
                    cols.push(d.ident(&col.name));
                    vals.push(literal(v));
                }
            }
            if cols.is_empty() {
                stmts.push(match d {
                    Driver::MySql => format!("INSERT INTO {table} () VALUES ()"),
                    _ => format!("INSERT INTO {table} DEFAULT VALUES"),
                });
            } else {
                stmts.push(format!(
                    "INSERT INTO {table} ({}) VALUES ({})",
                    cols.join(", "),
                    vals.join(", ")
                ));
            }
        }
        stmts
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let statements = self.pending_statements(cx);
        if statements.is_empty() {
            return;
        }
        let preview = statements.join(";\n") + ";";
        let is_prod =
            AppState::connection(cx, &self.conn_id).is_some_and(|c| c.environment.is_prod());
        let view = cx.entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let statements = statements.clone();
            alert
                .title(format!(
                    "{}{} değişiklik veritabanına gönderilsin mi?",
                    if is_prod { "CANLI: " } else { "" },
                    statements.len()
                ))
                .description(preview.clone())
                .show_cancel(true)
                .cancel_text("Vazgeç")
                .ok_text("Gönder")
                .on_ok(move |_, _, cx| {
                    let statements = statements.clone();
                    view.update(cx, |this, cx| this.apply(statements, cx));
                    true
                })
        });
    }

    fn apply(&mut self, statements: Vec<String>, cx: &mut Context<Self>) {
        let Some(cfg) = AppState::connection(cx, &self.conn_id) else {
            return;
        };
        let db = AppState::db(cx);
        let database = if cfg.driver == Driver::Sqlite {
            None
        } else {
            self.database.clone()
        };
        let fut = runtime::spawn(async move {
            let s = db.session(&cfg, database.as_deref(), "data").await?;
            s.execute_in_transaction(&statements).await
        });
        self.loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = flatten(fut.await);
            this.update(cx, |this, cx| {
                this.loading = false;
                match res {
                    Ok(n) => {
                        cx.emit(TableViewEvent::Status(
                            format!("Değişiklikler kaydedildi ({n} satır)").into(),
                        ));
                        this.total = None;
                        this.reload(cx);
                    }
                    Err(err) => this.error = Some(format!("{err:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

fn this_qualified(driver: &Option<Driver>, schema: &str, table: &str) -> String {
    let d = driver.unwrap_or(Driver::Postgres);
    match d {
        Driver::Postgres | Driver::MySql | Driver::MsSql => d.qualified(Some(schema), table),
        _ => d.qualified(None, table),
    }
}

impl Render for TableView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (has_changes, change_count, rows) = {
            let g = self.grid.read(cx).delegate();
            (g.has_changes(), g.change_count(), g.rows.len())
        };
        let from = self.page * self.page_size + 1;
        let to = self.page * self.page_size + rows.min(self.page_size);
        let has_next = rows >= self.page_size;
        let editable = self.editable();

        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(px(36.))
                    .px_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("tv-prev")
                            .small()
                            .ghost()
                            .icon(Icon::new(Lucide::ChevronLeft))
                            .disabled(self.page == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.page = this.page.saturating_sub(1);
                                this.reload(cx);
                            })),
                    )
                    .child(div().text_sm().child(if rows == 0 {
                        "0 satır".to_string()
                    } else {
                        format!("{from}–{to}")
                    }))
                    .child(
                        Button::new("tv-next")
                            .small()
                            .ghost()
                            .icon(Icon::new(Lucide::ChevronRight))
                            .disabled(!has_next)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.page += 1;
                                this.reload(cx);
                            })),
                    )
                    .child(
                        Button::new("tv-count")
                            .small()
                            .ghost()
                            .label(match self.total {
                                Some(n) => format!("/ {n}"),
                                None => "/ ?".into(),
                            })
                            .tooltip("Toplam satır sayısını hesapla")
                            .on_click(cx.listener(|this, _, _, cx| this.count_rows(cx))),
                    )
                    .child(div().w(px(1.)).h(px(18.)).bg(theme.border).mx_1())
                    .child(
                        Button::new("tv-refresh")
                            .small()
                            .ghost()
                            .icon(Icon::new(Lucide::RefreshCw))
                            .tooltip("Yenile")
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    )
                    .child(
                        Button::new("tv-add")
                            .small()
                            .ghost()
                            .icon(Icon::new(Lucide::Plus))
                            .tooltip("Satır ekle")
                            .disabled(self.kind != ObjectKind::Table)
                            .on_click(cx.listener(|this, _, _, cx| this.add_row(cx))),
                    )
                    .child(
                        Button::new("tv-del")
                            .small()
                            .ghost()
                            .icon(Icon::new(Lucide::Minus))
                            .tooltip("Seçili satırı sil (işaretle)")
                            .disabled(!editable)
                            .on_click(cx.listener(|this, _, _, cx| this.delete_selected(cx))),
                    )
                    .child(
                        Button::new("tv-revert")
                            .small()
                            .ghost()
                            .icon(Icon::new(Lucide::Undo2))
                            .tooltip("Değişiklikleri geri al")
                            .disabled(!has_changes)
                            .on_click(cx.listener(|this, _, _, cx| this.revert(cx))),
                    )
                    .child(
                        Button::new("tv-submit")
                            .small()
                            .when_primary(has_changes)
                            .icon(Icon::new(Lucide::Check))
                            .label(if has_changes {
                                format!("Gönder ({change_count})")
                            } else {
                                "Gönder".into()
                            })
                            .disabled(!has_changes)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    )
                    .child(div().flex_1())
                    .children(self.loading.then(|| Spinner::new().small()))
                    .children(
                        (!editable && self.details.is_some() && self.kind == ObjectKind::Table)
                            .then(|| {
                                div()
                                    .text_xs()
                                    .text_color(theme.warning)
                                    .child("Birincil anahtar yok · salt okunur")
                            }),
                    ),
            )
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div().flex_1().child(
                            Input::new(&self.filter)
                                .small()
                                .prefix(Icon::new(Lucide::Funnel).size_3p5()),
                        ),
                    )
                    .child(
                        div().w(px(260.)).child(
                            Input::new(&self.order)
                                .small()
                                .prefix(Icon::new(Lucide::ArrowDownUp).size_3p5()),
                        ),
                    ),
            )
            .children(self.error.clone().map(|err| {
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_start()
                    .bg(theme.danger.opacity(0.08))
                    .text_color(theme.danger)
                    .text_sm()
                    .child(Icon::new(Lucide::CircleX).size_4().flex_shrink_0())
                    .child(div().flex_1().min_w_0().child(err))
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(DataTable::new(&self.grid).stripe(true).bordered(false)),
            )
            .child(
                div()
                    .px_2()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .font_family(theme.mono_font_family.clone())
                    .truncate()
                    .child(self.last_sql.clone()),
            )
    }
}

trait WhenPrimary {
    fn when_primary(self, on: bool) -> Self;
}

impl WhenPrimary for Button {
    fn when_primary(self, on: bool) -> Self {
        if on { self.primary() } else { self.ghost() }
    }
}

/// Redis anahtar değeri görüntüleyicisi.
pub struct RedisKeyView {
    pub conn_id: String,
    pub database: String,
    pub key: String,
    kind: String,
    info: String,
    grid: Entity<TableState<GridDelegate>>,
    loading: bool,
    error: Option<String>,
}

impl RedisKeyView {
    pub fn new(
        conn_id: String,
        database: String,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let grid = cx.new(|cx| {
            TableState::new(GridDelegate::new(&QueryResult::default()), window, cx)
                .cell_selectable(true)
                .col_resizable(true)
        });
        let mut view = Self {
            conn_id,
            database,
            key,
            kind: String::new(),
            info: String::new(),
            grid,
            loading: false,
            error: None,
        };
        view.reload(cx);
        view
    }

    pub fn title(&self) -> SharedString {
        self.key.clone().into()
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(cfg) = AppState::connection(cx, &self.conn_id) else {
            return;
        };
        let db = AppState::db(cx);
        let (database, key) = (self.database.clone(), self.key.clone());
        let max_rows = AppState::get(cx).config.max_rows;
        let fut = runtime::spawn(async move {
            let s = db.session(&cfg, Some(&database), "data").await?;
            s.inspect(&key, max_rows).await
        });
        self.loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = flatten(fut.await);
            this.update(cx, |this, cx| {
                this.loading = false;
                match res {
                    Ok((kind, info, result)) => {
                        this.kind = kind;
                        this.info = info;
                        this.error = None;
                        this.grid.update(cx, |g, cx| {
                            g.delegate_mut().set_data(result.columns, result.rows);
                            g.refresh(cx);
                            cx.notify();
                        });
                    }
                    Err(err) => this.error = Some(format!("{err:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for RedisKeyView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(px(36.))
                    .px_3()
                    .gap_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_sm()
                    .child(if self.kind == "kuyruk" {
                        Icon::new(Lucide::Inbox)
                            .size_4()
                            .text_color(gpui_kit::rgb(0xff7a1a))
                    } else {
                        Icon::new(Lucide::Key)
                            .size_4()
                            .text_color(gpui_kit::rgb(0xe5534b))
                    })
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .child(self.key.clone()),
                    )
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(format!("tür: {}", self.kind)),
                    )
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(self.info.clone()),
                    )
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(self.database.clone()),
                    )
                    .child(div().flex_1())
                    .children(self.loading.then(|| Spinner::new().small()))
                    .child(
                        Button::new("rk-refresh")
                            .small()
                            .ghost()
                            .icon(Icon::new(Lucide::RefreshCw))
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .children(
                self.error
                    .clone()
                    .map(|e| div().p_3().text_color(theme.danger).text_sm().child(e)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(DataTable::new(&self.grid).stripe(true).bordered(false)),
            )
    }
}
