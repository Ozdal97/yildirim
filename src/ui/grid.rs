//! Sorgu sonuçlarını ve tablo verisini gösteren sanal kaydırmalı ızgara.
//!
//! Aynı temsilci hem salt okunur sorgu sonuçlarında hem de düzenlenebilir tablo
//! görünümünde kullanılır; düzenlemeler (`edits`, `deleted`, eklenen satırlar)
//! gönderilene kadar burada bekler ve renkli vurgulanır.

use std::collections::{HashMap, HashSet};

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, IconName};
use gpui_kit::{
    App, ClipboardItem, Context, IntoElement, ParentElement as _, Pixels, SharedString,
    Styled as _, Window, div, px,
};

use crate::db::{Driver, QueryResult, ResultColumn, display_cell};

pub struct GridDelegate {
    pub columns: Vec<ResultColumn>,
    /// Veri satırları (eklenen satırlar sonda).
    pub rows: Vec<Vec<Option<String>>>,
    /// Görüntülenen sıra → veri satırı.
    order: Vec<usize>,
    widths: Vec<Pixels>,
    /// (veri satırı, sütun) → yeni değer.
    pub edits: HashMap<(usize, usize), Option<String>>,
    pub deleted: HashSet<usize>,
    /// Bu indeksten itibaren satırlar yeni eklenmiştir.
    pub inserted_from: usize,
    /// INSERT olarak kopyalama için.
    pub driver: Option<Driver>,
    pub table_name: Option<String>,
    /// En son tıklanan/sağ tıklanan hücre (görüntü satırı, sütun).
    pub active_cell: Option<(usize, usize)>,
    /// Çevrimdışı sıralama yerine sunucuya sıralama isteği gönderilsin mi?
    pub server_sort: Option<Box<dyn Fn(usize, ColumnSort, &mut Window, &mut App)>>,
}

impl GridDelegate {
    pub fn new(result: &QueryResult) -> Self {
        let mut grid = Self {
            columns: Vec::new(),
            rows: Vec::new(),
            order: Vec::new(),
            widths: Vec::new(),
            edits: HashMap::new(),
            deleted: HashSet::new(),
            inserted_from: 0,
            driver: None,
            table_name: None,
            active_cell: None,
            server_sort: None,
        };
        grid.set_data(result.columns.clone(), result.rows.clone());
        grid
    }

    pub fn set_data(&mut self, columns: Vec<ResultColumn>, rows: Vec<Vec<Option<String>>>) {
        self.widths = columns
            .iter()
            .enumerate()
            .map(|(ix, col)| {
                let header = col.name.chars().count() + col.type_name.chars().count().min(14) + 4;
                let longest = rows
                    .iter()
                    .take(200)
                    .map(|r| {
                        r.get(ix)
                            .map(|v| display_cell(v, 60).chars().count())
                            .unwrap_or(4)
                    })
                    .max()
                    .unwrap_or(4);
                px((header.max(longest) as f32 * 7.4 + 28.0).clamp(64.0, 420.0))
            })
            .collect();
        self.columns = columns;
        self.order = (0..rows.len()).collect();
        self.inserted_from = rows.len();
        self.rows = rows;
        self.edits.clear();
        self.deleted.clear();
        self.active_cell = None;
    }

    pub fn data_row(&self, display_row: usize) -> Option<usize> {
        self.order.get(display_row).copied()
    }

    /// Görüntülenen değer (düzenleme varsa düzenlenmiş hali).
    pub fn value(&self, data_row: usize, col: usize) -> Option<String> {
        if let Some(v) = self.edits.get(&(data_row, col)) {
            return v.clone();
        }
        self.rows
            .get(data_row)
            .and_then(|r| r.get(col).cloned().flatten())
    }

    pub fn original(&self, data_row: usize, col: usize) -> Option<String> {
        self.rows
            .get(data_row)
            .and_then(|r| r.get(col).cloned().flatten())
    }

    pub fn has_changes(&self) -> bool {
        !self.edits.is_empty() || !self.deleted.is_empty() || self.rows.len() > self.inserted_from
    }

    pub fn change_count(&self) -> usize {
        let edited_rows: HashSet<usize> = self
            .edits
            .keys()
            .map(|(r, _)| *r)
            .filter(|r| *r < self.inserted_from)
            .collect();
        edited_rows.len() + self.deleted.len() + (self.rows.len() - self.inserted_from)
    }

    pub fn add_row(&mut self) -> usize {
        let ix = self.rows.len();
        self.rows.push(vec![None; self.columns.len()]);
        self.order.push(ix);
        self.order.len() - 1
    }

    pub fn revert(&mut self) {
        self.rows.truncate(self.inserted_from);
        self.order.retain(|&r| r < self.inserted_from);
        self.edits.clear();
        self.deleted.clear();
    }

    pub fn toggle_deleted(&mut self, data_row: usize) {
        if data_row >= self.inserted_from {
            // Yeni satırı silmek = eklemekten vazgeçmek.
            self.rows.remove(data_row);
            self.order.retain(|&r| r != data_row);
            for r in self.order.iter_mut() {
                if *r > data_row {
                    *r -= 1;
                }
            }
            self.edits = std::mem::take(&mut self.edits)
                .into_iter()
                .filter(|((r, _), _)| *r != data_row)
                .map(|((r, c), v)| ((if r > data_row { r - 1 } else { r }, c), v))
                .collect();
        } else if !self.deleted.remove(&data_row) {
            self.deleted.insert(data_row);
        }
    }

    fn csv_escape(value: &str, sep: char) -> String {
        if value.contains(sep)
            || value.contains('"')
            || value.contains('\n')
            || value.contains('\r')
        {
            format!("\"{}\"", value.replace('"', "\"\""))
        } else {
            value.to_string()
        }
    }

    pub fn rows_for_export(&self, display_rows: Option<Vec<usize>>) -> Vec<Vec<Option<String>>> {
        let rows: Vec<usize> = match display_rows {
            Some(rows) => rows.into_iter().filter_map(|r| self.data_row(r)).collect(),
            None => self.order.clone(),
        };
        rows.into_iter()
            .map(|r| (0..self.columns.len()).map(|c| self.value(r, c)).collect())
            .collect()
    }

    pub fn to_delimited(&self, rows: &[Vec<Option<String>>], sep: char, header: bool) -> String {
        let mut out = String::new();
        if header {
            let names: Vec<String> = self
                .columns
                .iter()
                .map(|c| Self::csv_escape(&c.name, sep))
                .collect();
            out.push_str(&names.join(&sep.to_string()));
            out.push('\n');
        }
        for row in rows {
            let cells: Vec<String> = row
                .iter()
                .map(|v| match v {
                    Some(v) => Self::csv_escape(v, sep),
                    None => String::new(),
                })
                .collect();
            out.push_str(&cells.join(&sep.to_string()));
            out.push('\n');
        }
        out
    }

    pub fn to_json(&self, rows: &[Vec<Option<String>>]) -> String {
        let items: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                let mut map = serde_json::Map::new();
                for (ix, col) in self.columns.iter().enumerate() {
                    let value = match row.get(ix).cloned().flatten() {
                        None => serde_json::Value::Null,
                        Some(v) if col.is_numeric() => v
                            .parse::<f64>()
                            .ok()
                            .and_then(serde_json::Number::from_f64)
                            .map(|n| {
                                if let Ok(i) = v.parse::<i64>() {
                                    serde_json::Value::from(i)
                                } else {
                                    serde_json::Value::Number(n)
                                }
                            })
                            .unwrap_or(serde_json::Value::String(v)),
                        Some(v) => serde_json::Value::String(v),
                    };
                    map.insert(col.name.clone(), value);
                }
                serde_json::Value::Object(map)
            })
            .collect();
        serde_json::to_string_pretty(&items).unwrap_or_default()
    }

    pub fn to_inserts(&self, rows: &[Vec<Option<String>>]) -> String {
        let driver = self.driver.unwrap_or(Driver::Postgres);
        let table = self.table_name.clone().unwrap_or_else(|| "tablo".into());
        let cols: Vec<String> = self.columns.iter().map(|c| driver.ident(&c.name)).collect();
        rows.iter()
            .map(|row| {
                let values: Vec<String> = row
                    .iter()
                    .enumerate()
                    .map(|(ix, v)| match v {
                        None => "NULL".to_string(),
                        Some(v)
                            if self.columns.get(ix).is_some_and(|c| c.is_numeric())
                                && v.parse::<f64>().is_ok() =>
                        {
                            v.clone()
                        }
                        Some(v) => driver.quote_literal(v),
                    })
                    .collect();
                format!(
                    "INSERT INTO {table} ({}) VALUES ({});",
                    cols.join(", "),
                    values.join(", ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn copy(text: String, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}

impl TableDelegate for GridDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.order.len()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        let col = &self.columns[col_ix];
        let mut column = Column::new(
            SharedString::from(format!("c{col_ix}")),
            SharedString::from(col.name.clone()),
        )
        .width(self.widths.get(col_ix).copied().unwrap_or(px(120.)))
        .min_width(px(48.))
        .sortable()
        .resizable(true);
        if col.is_numeric() {
            column = column.text_right();
        }
        column
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let col = &self.columns[col_ix];
        div()
            .w_full()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .child(col.name.clone())
            .when_some_type(col.type_name.clone(), cx.theme().muted_foreground)
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if let Some(server_sort) = &self.server_sort {
            server_sort(col_ix, sort, window, cx);
            return;
        }
        let numeric = self.columns.get(col_ix).is_some_and(|c| c.is_numeric());
        match sort {
            ColumnSort::Default => self.order.sort_unstable(),
            ColumnSort::Ascending | ColumnSort::Descending => {
                let rows = &self.rows;
                let edits = &self.edits;
                let value = |r: usize| -> Option<String> {
                    edits
                        .get(&(r, col_ix))
                        .cloned()
                        .unwrap_or_else(|| rows[r].get(col_ix).cloned().flatten())
                };
                self.order.sort_by(|&a, &b| {
                    let (va, vb) = (value(a), value(b));
                    let ord = match (&va, &vb) {
                        (None, None) => std::cmp::Ordering::Equal,
                        (None, Some(_)) => std::cmp::Ordering::Less,
                        (Some(_), None) => std::cmp::Ordering::Greater,
                        (Some(x), Some(y)) if numeric => match (x.parse::<f64>(), y.parse::<f64>())
                        {
                            (Ok(fx), Ok(fy)) => {
                                fx.partial_cmp(&fy).unwrap_or(std::cmp::Ordering::Equal)
                            }
                            _ => x.cmp(y),
                        },
                        (Some(x), Some(y)) => x.to_lowercase().cmp(&y.to_lowercase()),
                    };
                    if sort == ColumnSort::Descending {
                        ord.reverse()
                    } else {
                        ord
                    }
                });
            }
        }
        cx.notify();
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let Some(data_row) = self.data_row(row_ix) else {
            return div();
        };
        let value = self.value(data_row, col_ix);
        let edited = self.edits.contains_key(&(data_row, col_ix));
        let deleted = self.deleted.contains(&data_row);
        let inserted = data_row >= self.inserted_from;
        let text = display_cell(&value, 200);
        let mut cell = div()
            .w_full()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .child(text);
        if value.is_none() {
            cell = cell.italic().text_color(theme.muted_foreground);
        }
        if inserted {
            cell = cell.bg(theme.success.opacity(0.12));
        } else if edited {
            cell = cell.bg(theme.warning.opacity(0.18));
        }
        if deleted {
            cell = cell
                .line_through()
                .text_color(theme.danger)
                .bg(theme.danger.opacity(0.08));
        }
        cell
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _cx: &App) -> Option<SharedString> {
        let r = self.data_row(row_ix)?;
        Some(display_cell(&self.value(r, col_ix), 200).into())
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _cx: &App) -> String {
        self.data_row(row_ix)
            .and_then(|r| self.value(r, col_ix))
            .unwrap_or_default()
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let col_ix = self
            .active_cell
            .filter(|(r, _)| *r == row_ix)
            .map(|(_, c)| c)
            .unwrap_or(0);
        let cell_value = self
            .data_row(row_ix)
            .and_then(|r| self.value(r, col_ix))
            .unwrap_or_default();
        let row = self.rows_for_export(Some(vec![row_ix]));
        let all = self.rows_for_export(None);

        let row_tsv = self.to_delimited(&row, '\t', false);
        let row_json = self.to_json(&row);
        let row_insert = self.to_inserts(&row);
        let all_csv = self.to_delimited(&all, ',', true);
        let all_tsv = self.to_delimited(&all, '\t', true);
        let all_json = self.to_json(&all);
        let all_insert = self.to_inserts(&all);
        let col_name = self
            .columns
            .get(col_ix)
            .map(|c| c.name.clone())
            .unwrap_or_default();

        menu.item(
            PopupMenuItem::new("Hücreyi kopyala")
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| copy(cell_value.clone(), cx)),
        )
        .item(
            PopupMenuItem::new(format!("Sütun adını kopyala ({col_name})"))
                .on_click(move |_, _, cx| copy(col_name.clone(), cx)),
        )
        .separator()
        .item(
            PopupMenuItem::new("Satırı kopyala (TSV)")
                .on_click(move |_, _, cx| copy(row_tsv.clone(), cx)),
        )
        .item(
            PopupMenuItem::new("Satırı JSON olarak kopyala")
                .on_click(move |_, _, cx| copy(row_json.clone(), cx)),
        )
        .item(
            PopupMenuItem::new("Satırı INSERT olarak kopyala")
                .on_click(move |_, _, cx| copy(row_insert.clone(), cx)),
        )
        .separator()
        .item(
            PopupMenuItem::new("Tümünü CSV olarak kopyala")
                .on_click(move |_, _, cx| copy(all_csv.clone(), cx)),
        )
        .item(
            PopupMenuItem::new("Tümünü TSV olarak kopyala")
                .on_click(move |_, _, cx| copy(all_tsv.clone(), cx)),
        )
        .item(
            PopupMenuItem::new("Tümünü JSON olarak kopyala")
                .on_click(move |_, _, cx| copy(all_json.clone(), cx)),
        )
        .item(
            PopupMenuItem::new("Tümünü INSERT olarak kopyala")
                .on_click(move |_, _, cx| copy(all_insert.clone(), cx)),
        )
    }
}

/// Başlık hücresinde tür bilgisini küçük ve soluk göstermek için yardımcı.
trait TypeHint {
    fn when_some_type(self, type_name: String, color: gpui_kit::Hsla) -> Self;
}

impl TypeHint for gpui_kit::Div {
    fn when_some_type(self, type_name: String, color: gpui_kit::Hsla) -> Self {
        if type_name.is_empty() {
            self
        } else {
            self.child(div().ml_1().text_xs().text_color(color).child(type_name))
                .flex()
                .items_center()
        }
    }
}
