//! MySQL / MariaDB sürücüsü (mysql_async, metin protokolü).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, SslOpts, Value};

use super::{ConnectionConfig, QueryResult, ResultColumn, SslMode, bytes_to_hex};

pub struct MySession {
    conn: tokio::sync::Mutex<Option<Conn>>,
    opts: Opts,
    connection_id: u32,
    broken: AtomicBool,
    /// SSH tüneli kullanılıyorsa oturumla birlikte yaşar.
    pub(crate) tunnel: Option<super::ssh::Tunnel>,
}

impl MySession {
    pub async fn connect(cfg: &ConnectionConfig, database: Option<&str>) -> Result<Self> {
        let db = database
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .or_else(|| Some(cfg.database.trim().to_string()).filter(|d| !d.is_empty()));

        let base = OptsBuilder::default()
            .ip_or_hostname(cfg.host.trim())
            .tcp_port(if cfg.port == 0 { 3306 } else { cfg.port })
            .user(Some(cfg.user.trim()))
            .pass(Some(cfg.password.clone()).filter(|p| !p.is_empty()))
            .db_name(db)
            .prefer_socket(false)
            .tcp_keepalive(Some(Duration::from_secs(60)));

        let tls = SslOpts::default()
            .with_danger_accept_invalid_certs(true)
            .with_danger_skip_domain_validation(true);

        let (conn, opts) = match cfg.ssl {
            SslMode::Disable => {
                let opts = Opts::from(base);
                (Conn::new(opts.clone()).await.map_err(my_error)?, opts)
            }
            SslMode::Require => {
                let opts = Opts::from(base.ssl_opts(Some(tls)));
                (Conn::new(opts.clone()).await.map_err(my_error)?, opts)
            }
            SslMode::Prefer => {
                let with_tls = Opts::from(base.clone().ssl_opts(Some(tls)));
                match Conn::new(with_tls.clone()).await {
                    Ok(conn) => (conn, with_tls),
                    Err(_) => {
                        let plain = Opts::from(base);
                        (Conn::new(plain.clone()).await.map_err(my_error)?, plain)
                    }
                }
            }
        };
        let connection_id = conn.id();
        Ok(Self {
            conn: tokio::sync::Mutex::new(Some(conn)),
            opts,
            connection_id,
            broken: AtomicBool::new(false),
            tunnel: None,
        })
    }

    pub async fn execute(&self, sql: &str, max_rows: usize) -> Result<Vec<QueryResult>> {
        let started = Instant::now();
        let mut guard = self.conn.lock().await;
        let Some(conn) = guard.as_mut() else {
            anyhow::bail!("MySQL bağlantısı kapatıldı");
        };
        let mut result = conn.query_iter(sql).await.map_err(|e| self.fail(e))?;
        let mut results = Vec::new();

        // Birden fazla sonuç kümesi (ör. çoklu ifade, CALL) olabilir.
        for _ in 0..10_000 {
            let columns = result.columns();
            let mut out = QueryResult::default();
            match columns {
                Some(cols) if !cols.is_empty() => {
                    let binary: Vec<bool> = cols
                        .iter()
                        .map(|c| is_binary_column(c.column_type(), c.flags(), c.character_set()))
                        .collect();
                    out.columns = cols
                        .iter()
                        .map(|c| ResultColumn {
                            name: c.name_str().into_owned(),
                            type_name: column_type_name(c.column_type()),
                        })
                        .collect();
                    let mut rows = Vec::new();
                    let mut truncated = false;
                    result
                        .for_each(|row| {
                            if rows.len() >= max_rows {
                                truncated = true;
                                return;
                            }
                            let values = row
                                .unwrap()
                                .into_iter()
                                .enumerate()
                                .map(|(i, v)| {
                                    value_to_text(v, binary.get(i).copied().unwrap_or(false))
                                })
                                .collect();
                            rows.push(values);
                        })
                        .await
                        .map_err(|e| self.fail(e))?;
                    out.rows = rows;
                    out.truncated = truncated;
                }
                _ => {
                    out.affected = Some(result.affected_rows());
                    // Bir sonraki sonuç kümesine geç.
                    result.for_each(|_| {}).await.map_err(|e| self.fail(e))?;
                }
            }
            out.elapsed = started.elapsed();
            results.push(out);
            if result.is_empty() {
                break;
            }
        }
        drop(result);
        Ok(results)
    }

    fn fail(&self, err: mysql_async::Error) -> anyhow::Error {
        if matches!(
            err,
            mysql_async::Error::Io(_) | mysql_async::Error::Driver(_)
        ) {
            self.broken.store(true, Ordering::Relaxed);
        }
        my_error(err)
    }

    /// Bağlantı koptu mu? (Bir sonraki istekte yeniden bağlanılır.)
    pub fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    /// Sunucuya `COM_QUIT` gönderip bağlantıyı düzgünce kapatır.
    pub async fn close(&self) {
        if let Some(conn) = self.conn.lock().await.take() {
            let _ = conn.disconnect().await;
        }
    }

    /// Ayrı bir bağlantıdan `KILL QUERY` gönderir.
    pub async fn cancel(&self) -> Result<()> {
        let mut killer = Conn::new(self.opts.clone()).await.map_err(my_error)?;
        killer
            .query_drop(format!("KILL QUERY {}", self.connection_id))
            .await
            .map_err(my_error)?;
        let _ = killer.disconnect().await;
        Ok(())
    }
}

/// Yalnızca ikili karakter kümesine sahip metin/blob sütunları onaltılık gösterilir.
/// (Metin protokolünde sayısal sütunlar da 63 numaralı "binary" kümesiyle gelir.)
fn is_binary_column(t: ColumnType, flags: ColumnFlags, charset: u16) -> bool {
    use ColumnType::*;
    match t {
        MYSQL_TYPE_BIT | MYSQL_TYPE_GEOMETRY => true,
        MYSQL_TYPE_STRING
        | MYSQL_TYPE_VAR_STRING
        | MYSQL_TYPE_VARCHAR
        | MYSQL_TYPE_BLOB
        | MYSQL_TYPE_TINY_BLOB
        | MYSQL_TYPE_MEDIUM_BLOB
        | MYSQL_TYPE_LONG_BLOB => charset == 63 && flags.contains(ColumnFlags::BINARY_FLAG),
        _ => false,
    }
}

fn column_type_name(t: ColumnType) -> String {
    let raw = format!("{t:?}");
    raw.trim_start_matches("MYSQL_TYPE_").to_ascii_lowercase()
}

fn value_to_text(value: Value, binary: bool) -> Option<String> {
    match value {
        Value::NULL => None,
        Value::Bytes(bytes) => Some(if binary {
            bytes_to_hex(&bytes)
        } else {
            match String::from_utf8(bytes) {
                Ok(s) => s,
                Err(e) => bytes_to_hex(e.as_bytes()),
            }
        }),
        Value::Int(i) => Some(i.to_string()),
        Value::UInt(u) => Some(u.to_string()),
        Value::Float(f) => Some(f.to_string()),
        Value::Double(d) => Some(d.to_string()),
        Value::Date(y, m, d, h, mi, s, us) => Some(if h == 0 && mi == 0 && s == 0 && us == 0 {
            format!("{y:04}-{m:02}-{d:02}")
        } else if us == 0 {
            format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02}")
        } else {
            format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02}.{us:06}")
        }),
        Value::Time(neg, days, h, mi, s, us) => {
            let hours = days * 24 + h as u32;
            let sign = if neg { "-" } else { "" };
            Some(if us == 0 {
                format!("{sign}{hours:02}:{mi:02}:{s:02}")
            } else {
                format!("{sign}{hours:02}:{mi:02}:{s:02}.{us:06}")
            })
        }
    }
}

fn my_error(err: mysql_async::Error) -> anyhow::Error {
    match &err {
        mysql_async::Error::Server(server) => {
            anyhow!(
                "{} [{} / SQLSTATE {}]",
                server.message,
                server.code,
                server.state
            )
        }
        _ => anyhow!(err.to_string()),
    }
}
