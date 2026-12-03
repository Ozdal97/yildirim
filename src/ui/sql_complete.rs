//! SQL konsolu için şemaya duyarlı otomatik tamamlama (DataGrip benzeri).
//!
//! - Anahtar sözcükler
//! - Bağlı veritabanındaki tablolar
//! - `tablo.` / `takma_ad.` yazıldığında o tablonun sütunları
//! - İfadede geçen tabloların sütunları
//! - Redis konsolunda komut adları

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::LazyLock;

use anyhow::Result;
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt};
use gpui_kit::{App, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Range, TextEdit,
};
use regex::Regex;

use crate::db::{Driver, SchemaColumn};

#[derive(Default, Clone)]
pub struct TableMeta {
    pub schema: String,
    pub name: String,
    pub columns: Vec<(String, String)>,
}

#[derive(Default)]
pub struct SqlMeta {
    /// küçük harfli tablo adı → tablolar (farklı şemalarda aynı ad olabilir)
    pub tables: BTreeMap<String, Vec<TableMeta>>,
    pub schemas: Vec<String>,
}

impl SqlMeta {
    pub fn from_columns(columns: Vec<SchemaColumn>) -> Self {
        let mut map: BTreeMap<(String, String), TableMeta> = BTreeMap::new();
        for c in columns {
            let entry = map
                .entry((c.schema.clone(), c.table.clone()))
                .or_insert_with(|| TableMeta {
                    schema: c.schema.clone(),
                    name: c.table.clone(),
                    columns: Vec::new(),
                });
            entry.columns.push((c.column, c.data_type));
        }
        let mut meta = SqlMeta::default();
        for ((schema, _), table) in map {
            if !meta.schemas.contains(&schema) {
                meta.schemas.push(schema);
            }
            meta.tables
                .entry(table.name.to_lowercase())
                .or_default()
                .push(table);
        }
        meta
    }

    fn table(&self, name: &str) -> Option<&TableMeta> {
        let (schema, table) = match name.rsplit_once('.') {
            Some((s, t)) => (Some(s), t),
            None => (None, name),
        };
        let list = self.tables.get(&table.to_lowercase())?;
        match schema {
            Some(s) => list
                .iter()
                .find(|t| t.schema.eq_ignore_ascii_case(s))
                .or_else(|| list.first()),
            None => list
                .iter()
                .find(|t| t.schema == "public" || t.schema == "main")
                .or_else(|| list.first()),
        }
    }
}

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "IN",
    "EXISTS",
    "BETWEEN",
    "LIKE",
    "ILIKE",
    "ORDER BY",
    "GROUP BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "AS",
    "DISTINCT",
    "JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "INNER JOIN",
    "FULL JOIN",
    "CROSS JOIN",
    "ON",
    "USING",
    "UNION",
    "UNION ALL",
    "INTERSECT",
    "EXCEPT",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "RETURNING",
    "CREATE TABLE",
    "CREATE INDEX",
    "CREATE VIEW",
    "ALTER TABLE",
    "ADD COLUMN",
    "DROP TABLE",
    "DROP COLUMN",
    "TRUNCATE",
    "PRIMARY KEY",
    "FOREIGN KEY",
    "REFERENCES",
    "DEFAULT",
    "UNIQUE",
    "CHECK",
    "CONSTRAINT",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "WITH",
    "ASC",
    "DESC",
    "NULLS FIRST",
    "NULLS LAST",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "EXPLAIN",
    "EXPLAIN ANALYZE",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "COALESCE",
    "NULLIF",
    "CAST",
    "NOW()",
    "CURRENT_TIMESTAMP",
    "TRUE",
    "FALSE",
    "INTEGER",
    "BIGINT",
    "TEXT",
    "VARCHAR",
    "BOOLEAN",
    "TIMESTAMP",
    "DATE",
    "NUMERIC",
    "JSONB",
    "JSON",
    "UUID",
    "SERIAL",
    "BIGSERIAL",
    "AUTO_INCREMENT",
    "IF EXISTS",
    "IF NOT EXISTS",
    "CASCADE",
    "LATERAL",
    "OVER",
    "PARTITION BY",
    "ROW_NUMBER()",
    "STRING_AGG",
    "ARRAY_AGG",
    "GROUP_CONCAT",
];

static TABLE_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(?:from|join|update|into)\s+((?:[\w$]+|"[^"]+"|`[^`]+`)(?:\.(?:[\w$]+|"[^"]+"|`[^`]+`))?)(?:\s+(?:as\s+)?([\w$]+))?"#)
        .expect("geçerli regex")
});

const NOT_ALIAS: &[&str] = &[
    "where",
    "join",
    "left",
    "right",
    "inner",
    "outer",
    "full",
    "cross",
    "on",
    "using",
    "group",
    "order",
    "limit",
    "set",
    "values",
    "select",
    "natural",
    "union",
    "having",
    "returning",
    "window",
    "offset",
    "as",
];

fn unquote(s: &str) -> String {
    s.split('.')
        .map(|p| p.trim_matches(|c| c == '"' || c == '`'))
        .collect::<Vec<_>>()
        .join(".")
}

pub struct SqlCompletion {
    pub meta: Rc<RefCell<SqlMeta>>,
    pub driver: Rc<RefCell<Driver>>,
}

impl SqlCompletion {
    fn items(&self, text: &Rope, offset: usize) -> Vec<CompletionItem> {
        let point = text.offset_to_point(offset);
        let line_start = text.line_start_offset(point.row);
        let before = text.slice(line_start..offset).to_string();
        let prefix: String = before
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let prefix_start = offset - prefix.len();
        let range = Range {
            start: text.offset_to_position(prefix_start),
            end: text.offset_to_position(offset),
        };
        let lower = prefix.to_lowercase();
        let matches = |s: &str| lower.is_empty() || s.to_lowercase().starts_with(&lower);
        let edit = |label: &str,
                    insert: String,
                    kind: CompletionItemKind,
                    detail: Option<String>,
                    sort: &str| CompletionItem {
            label: label.to_string(),
            kind: Some(kind),
            detail,
            sort_text: Some(format!("{sort}{}", label.to_lowercase())),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range,
                new_text: insert,
            })),
            ..Default::default()
        };

        let driver = *self.driver.borrow();
        let mut items = Vec::new();

        if !driver.is_sql() {
            let commands = if driver == Driver::RabbitMq {
                crate::db::rabbitmq::COMMANDS
            } else {
                crate::db::redis::COMMANDS
            };
            for (cmd, args) in commands {
                if matches(cmd) {
                    items.push(edit(
                        cmd,
                        cmd.to_string(),
                        CompletionItemKind::KEYWORD,
                        Some(args.to_string()),
                        "1",
                    ));
                }
            }
            return items;
        }

        let meta = self.meta.borrow();
        let full = text.to_string();
        let statement = crate::db::split::statement_at(&full, offset)
            .map(|s| s.sql)
            .unwrap_or_default();

        // tablo/takma ad → tablo adı
        let mut aliases: Vec<(String, String)> = Vec::new();
        for cap in TABLE_REF.captures_iter(&statement) {
            let table = unquote(&cap[1]);
            aliases.push((table.clone(), table.clone()));
            if let Some(last) = table.rsplit('.').next() {
                aliases.push((last.to_string(), table.clone()));
            }
            if let Some(alias) = cap.get(2) {
                let a = alias.as_str();
                if !NOT_ALIAS.contains(&a.to_lowercase().as_str()) {
                    aliases.push((a.to_string(), table));
                }
            }
        }

        // `x.` niteleyicisi
        let before_prefix = &before[..before.len() - prefix.len()];
        if let Some(qual_text) = before_prefix.strip_suffix('.') {
            let qualifier: String = qual_text
                .chars()
                .rev()
                .take_while(|c| {
                    c.is_alphanumeric() || *c == '_' || *c == '$' || *c == '"' || *c == '`'
                })
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let qualifier = unquote(&qualifier);
            let table_name = aliases
                .iter()
                .find(|(a, _)| a.eq_ignore_ascii_case(&qualifier))
                .map(|(_, t)| t.clone())
                .unwrap_or_else(|| qualifier.clone());
            if let Some(table) = meta.table(&table_name) {
                for (ix, (col, ty)) in table.columns.iter().enumerate() {
                    if matches(col) {
                        items.push(edit(
                            col,
                            driver.ident(col),
                            CompletionItemKind::FIELD,
                            Some(ty.clone()),
                            &format!("0{ix:04}"),
                        ));
                    }
                }
                return items;
            }
            if meta
                .schemas
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&qualifier))
            {
                for list in meta.tables.values() {
                    for t in list
                        .iter()
                        .filter(|t| t.schema.eq_ignore_ascii_case(&qualifier))
                    {
                        if matches(&t.name) {
                            items.push(edit(
                                &t.name,
                                driver.ident(&t.name),
                                CompletionItemKind::CLASS,
                                Some(t.schema.clone()),
                                "0",
                            ));
                        }
                    }
                }
                return items;
            }
            return items;
        }

        // İfadede geçen tabloların sütunları önce.
        let mut seen_cols = std::collections::HashSet::new();
        for (_, table_name) in &aliases {
            if let Some(table) = meta.table(table_name) {
                for (col, ty) in &table.columns {
                    if matches(col) && seen_cols.insert(col.clone()) {
                        items.push(edit(
                            col,
                            driver.ident(col),
                            CompletionItemKind::FIELD,
                            Some(format!("{ty} · {}", table.name)),
                            "1",
                        ));
                    }
                }
            }
        }
        for list in meta.tables.values() {
            for t in list {
                if matches(&t.name) {
                    let insert = if t.schema.is_empty()
                        || t.schema == "public"
                        || t.schema == "main"
                        || meta.schemas.len() <= 1
                    {
                        driver.ident(&t.name)
                    } else {
                        driver.qualified(Some(&t.schema), &t.name)
                    };
                    items.push(edit(
                        &t.name,
                        insert,
                        CompletionItemKind::CLASS,
                        Some(format!("tablo · {}", t.schema)),
                        "2",
                    ));
                }
            }
        }
        for schema in &meta.schemas {
            if matches(schema) && !lower.is_empty() {
                items.push(edit(
                    schema,
                    driver.ident(schema),
                    CompletionItemKind::MODULE,
                    Some("şema".into()),
                    "3",
                ));
            }
        }
        if !lower.is_empty() {
            for kw in KEYWORDS {
                if matches(kw) {
                    items.push(edit(
                        kw,
                        kw.to_string(),
                        CompletionItemKind::KEYWORD,
                        None,
                        "4",
                    ));
                }
            }
        }
        items.truncate(300);
        items
    }
}

impl CompletionProvider for SqlCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        Task::ready(Ok(CompletionResponse::Array(self.items(text, offset))))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        let mut chars = new_text.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            return false;
        };
        ch.is_alphanumeric() || ch == '_' || ch == '.'
    }
}
