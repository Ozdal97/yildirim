//! Microsoft SQL Server sürücüsü (tiberius, TDS protokolü).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures::TryStreamExt;
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, FromSql, QueryItem};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use super::{ConnectionConfig, QueryResult, ResultColumn, SslMode, bytes_to_hex};

pub struct MsSession {
    client: tokio::sync::Mutex<Option<Client<Compat<TcpStream>>>>,
    broken: AtomicBool,
    /// SSH tüneli kullanılıyorsa oturumla birlikte yaşar.
    pub(crate) tunnel: Option<super::ssh::Tunnel>,
}

impl MsSession {
    pub async fn connect(cfg: &ConnectionConfig, database: Option<&str>) -> Result<Self> {
        let mut config = Config::new();
        config.host(cfg.host.trim());
        config.port(if cfg.port == 0 { 1433 } else { cfg.port });
        config.authentication(AuthMethod::sql_server(cfg.user.trim(), &cfg.password));
        config.application_name("Yildirim");
        let db = database
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .or_else(|| Some(cfg.database.trim().to_string()).filter(|d| !d.is_empty()));
        if let Some(db) = db {
            config.database(db);
        }
        match cfg.ssl {
            // Yalnızca oturum açma paketi şifrelenir (SQL Server'ın varsayılan davranışı).
            SslMode::Disable => config.encryption(EncryptionLevel::Off),
            SslMode::Prefer => config.encryption(EncryptionLevel::On),
            SslMode::Require => config.encryption(EncryptionLevel::Required),
        }
        // Docker ve şirket içi sunucular çoğunlukla kendinden imzalı sertifika kullanır.
        config.trust_cert();

        let tcp = tokio::time::timeout(
            Duration::from_secs(10),
            TcpStream::connect(config.get_addr()),
        )
        .await
        .map_err(|_| anyhow!("SQL Server'a bağlanılamadı: zaman aşımı"))?
        .map_err(|e| anyhow!("SQL Server'a bağlanılamadı ({}): {e}", config.get_addr()))?;
        tcp.set_nodelay(true)?;
        // Boştaki bağlantıyı ara cihazlar (NAT/firewall) kesmesin, kesilirse hızlı fark edilsin.
        let _ = socket2::SockRef::from(&tcp)
            .set_tcp_keepalive(&socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)));
        let client = Client::connect(config, tcp.compat_write())
            .await
            .map_err(ms_error)?;
        Ok(Self {
            client: tokio::sync::Mutex::new(Some(client)),
            broken: AtomicBool::new(false),
            tunnel: None,
        })
    }

    pub async fn execute(&self, sql: &str, max_rows: usize) -> Result<Vec<QueryResult>> {
        let started = Instant::now();
        let mut guard = self.client.lock().await;
        let Some(client) = guard.as_mut() else {
            anyhow::bail!("SQL Server bağlantısı kapatıldı");
        };

        // Etkilenen satır sayısı yalnızca RPC (sp_executesql) yolunda gelir; veri değiştiren
        // tek ifadeleri o yoldan, gerisini (SELECT, USE, SET, BEGIN TRAN...) basit sorguyla çalıştır.
        if is_dml(sql) {
            let result = client.execute(sql, &[]).await.map_err(|e| self.fail(e))?;
            return Ok(vec![QueryResult {
                affected: Some(result.rows_affected().iter().sum()),
                elapsed: started.elapsed(),
                ..Default::default()
            }]);
        }

        let mut stream = client.simple_query(sql).await.map_err(|e| self.fail(e))?;
        let mut results: Vec<QueryResult> = Vec::new();
        let mut current: Option<QueryResult> = None;
        while let Some(item) = stream.try_next().await.map_err(|e| self.fail(e))? {
            match item {
                QueryItem::Metadata(meta) => {
                    if let Some(mut done) = current.take() {
                        done.elapsed = started.elapsed();
                        results.push(done);
                    }
                    current = Some(QueryResult {
                        columns: meta
                            .columns()
                            .iter()
                            .map(|c| ResultColumn {
                                name: c.name().to_string(),
                                type_name: format!("{:?}", c.column_type()).to_ascii_lowercase(),
                            })
                            .collect(),
                        ..Default::default()
                    });
                }
                QueryItem::Row(row) => {
                    let result = current.get_or_insert_with(QueryResult::default);
                    if result.rows.len() < max_rows {
                        result
                            .rows
                            .push(row.cells().map(|(_, data)| cell_text(data)).collect());
                    } else {
                        result.truncated = true;
                    }
                }
            }
        }
        if let Some(mut done) = current.take() {
            done.elapsed = started.elapsed();
            results.push(done);
        }
        if results.is_empty() {
            results.push(QueryResult {
                elapsed: started.elapsed(),
                ..Default::default()
            });
        }
        Ok(results)
    }

    fn fail(&self, err: tiberius::error::Error) -> anyhow::Error {
        if matches!(err, tiberius::error::Error::Io { .. }) {
            self.broken.store(true, Ordering::Relaxed);
        }
        ms_error(err)
    }

    pub fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    /// Bağlantıyı düzgünce kapatır.
    pub async fn close(&self) {
        if let Some(client) = self.client.lock().await.take() {
            let _ = client.close().await;
        }
    }
}

fn is_dml(sql: &str) -> bool {
    let first = sql
        .trim_start()
        .split(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(first.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")
        && !sql.to_ascii_uppercase().contains(" OUTPUT ")
}

fn cell_text(data: &ColumnData<'static>) -> Option<String> {
    match data {
        ColumnData::U8(v) => v.map(|x| x.to_string()),
        ColumnData::I16(v) => v.map(|x| x.to_string()),
        ColumnData::I32(v) => v.map(|x| x.to_string()),
        ColumnData::I64(v) => v.map(|x| x.to_string()),
        ColumnData::F32(v) => v.map(|x| x.to_string()),
        ColumnData::F64(v) => v.map(|x| x.to_string()),
        ColumnData::Bit(v) => v.map(|b| if b { "1".into() } else { "0".into() }),
        ColumnData::String(v) => v.as_ref().map(|s| s.to_string()),
        ColumnData::Guid(v) => v.map(|g| g.to_string().to_uppercase()),
        ColumnData::Binary(v) => v.as_ref().map(|b| bytes_to_hex(b)),
        ColumnData::Numeric(v) => v.map(|n| n.to_string()),
        ColumnData::Xml(v) => v.as_ref().map(|x| x.to_string()),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => {
            chrono::NaiveDateTime::from_sql(data)
                .ok()
                .flatten()
                .map(|d| d.format("%Y-%m-%d %H:%M:%S%.f").to_string())
        }
        ColumnData::Date(_) => chrono::NaiveDate::from_sql(data)
            .ok()
            .flatten()
            .map(|d| d.to_string()),
        ColumnData::Time(_) => chrono::NaiveTime::from_sql(data)
            .ok()
            .flatten()
            .map(|t| t.to_string()),
        ColumnData::DateTimeOffset(_) => chrono::DateTime::<chrono::FixedOffset>::from_sql(data)
            .ok()
            .flatten()
            .map(|d| d.format("%Y-%m-%d %H:%M:%S%.f %:z").to_string()),
    }
}

fn ms_error(err: tiberius::error::Error) -> anyhow::Error {
    match &err {
        tiberius::error::Error::Server(token) => {
            anyhow!(
                "{} [Msg {}, Seviye {}, Satır {}]",
                token.message(),
                token.code(),
                token.class(),
                token.line()
            )
        }
        _ => anyhow!("SQL Server: {err}"),
    }
}
