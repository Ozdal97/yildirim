//! SQLite sürücüsü (rusqlite, gömülü SQLite).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use fallible_iterator::FallibleIterator;
use rusqlite::types::ValueRef;
use rusqlite::{Batch, Connection, InterruptHandle};

use super::{ConnectionConfig, QueryResult, ResultColumn, bytes_to_hex};

pub struct LiteSession {
    conn: Arc<Mutex<Connection>>,
    interrupt: InterruptHandle,
}

impl LiteSession {
    pub async fn open(cfg: &ConnectionConfig) -> Result<Self> {
        let path = cfg.database.trim().to_string();
        if path.is_empty() {
            return Err(anyhow!("SQLite dosya yolu boş"));
        }
        let path = expand_home(&path);
        tokio::task::spawn_blocking(move || {
            let conn = Connection::open(&path)
                .map_err(|e| anyhow!("SQLite dosyası açılamadı ({path}): {e}"))?;
            conn.busy_timeout(Duration::from_secs(5))?;
            let interrupt = conn.get_interrupt_handle();
            Ok(Self {
                conn: Arc::new(Mutex::new(conn)),
                interrupt,
            })
        })
        .await?
    }

    pub async fn execute(&self, sql: &str, max_rows: usize) -> Result<Vec<QueryResult>> {
        let conn = self.conn.clone();
        let sql = sql.to_string();
        tokio::task::spawn_blocking(move || -> Result<Vec<QueryResult>> {
            let conn = conn
                .lock()
                .map_err(|_| anyhow!("SQLite bağlantısı kilitli kaldı"))?;
            let started = Instant::now();
            let mut batch = Batch::new(&conn, &sql);
            let mut results = Vec::new();

            while let Some(mut stmt) = batch.next().map_err(lite_error)? {
                let column_count = stmt.column_count();
                if column_count == 0 {
                    let changed = stmt.raw_execute().map_err(lite_error)?;
                    results.push(QueryResult {
                        affected: Some(changed as u64),
                        elapsed: started.elapsed(),
                        ..Default::default()
                    });
                    continue;
                }

                let columns: Vec<ResultColumn> = stmt
                    .columns()
                    .map(|c| ResultColumn {
                        name: c.name().to_string(),
                        type_name: c.decl_type().unwrap_or("").to_string(),
                    })
                    .collect();

                let mut out_rows = Vec::new();
                let mut truncated = false;
                let mut rows = stmt.raw_query();
                while let Some(row) = rows.next().map_err(lite_error)? {
                    if out_rows.len() >= max_rows {
                        truncated = true;
                        break;
                    }
                    let mut values = Vec::with_capacity(column_count);
                    for i in 0..column_count {
                        values.push(match row.get_ref(i).map_err(lite_error)? {
                            ValueRef::Null => None,
                            ValueRef::Integer(v) => Some(v.to_string()),
                            ValueRef::Real(v) => Some(v.to_string()),
                            ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
                            ValueRef::Blob(b) => Some(bytes_to_hex(b)),
                        });
                    }
                    out_rows.push(values);
                }
                results.push(QueryResult {
                    columns,
                    rows: out_rows,
                    truncated,
                    elapsed: started.elapsed(),
                    ..Default::default()
                });
            }
            Ok(results)
        })
        .await?
    }

    pub fn cancel(&self) {
        self.interrupt.interrupt();
    }
}

fn lite_error(err: rusqlite::Error) -> anyhow::Error {
    anyhow!("SQLite: {err}")
}

fn expand_home(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    path.to_string()
}
