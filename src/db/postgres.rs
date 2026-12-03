//! PostgreSQL sürücüsü (tokio-postgres, basit sorgu protokolü).
//!
//! Basit sorgu protokolü tüm değerleri metin olarak döndürür; böylece her PostgreSQL
//! tipini (json, uuid, interval, diziler, geometrik tipler...) ek kod yazmadan gösterebiliriz.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures::{StreamExt, pin_mut};
use postgres_native_tls::MakeTlsConnector;
use tokio_postgres::{CancelToken, Client, SimpleQueryMessage, config::SslMode as PgSslMode};

use super::{ConnectionConfig, QueryResult, ResultColumn, SslMode};

pub struct PgSession {
    client: Client,
    cancel_token: CancelToken,
    tls: MakeTlsConnector,
    /// SSH tüneli kullanılıyorsa oturumla birlikte yaşar.
    pub(crate) tunnel: Option<super::ssh::Tunnel>,
}

impl PgSession {
    pub async fn connect(cfg: &ConnectionConfig, database: Option<&str>) -> Result<Self> {
        let dbname = database
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if cfg.database.trim().is_empty() {
                    "postgres".into()
                } else {
                    cfg.database.trim().to_string()
                }
            });

        let mut config = tokio_postgres::Config::new();
        config
            .host(cfg.host.trim())
            .port(if cfg.port == 0 { 5432 } else { cfg.port })
            .user(cfg.user.trim())
            .dbname(&dbname)
            .application_name("Yildirim")
            .connect_timeout(Duration::from_secs(10))
            .keepalives(true)
            .keepalives_idle(Duration::from_secs(60))
            .ssl_mode(match cfg.ssl {
                SslMode::Disable => PgSslMode::Disable,
                SslMode::Prefer => PgSslMode::Prefer,
                SslMode::Require => PgSslMode::Require,
            });
        if !cfg.password.is_empty() {
            config.password(&cfg.password);
        }

        // libpq'nun `require` davranışı gibi: şifreler, ama sertifikayı doğrulamaz.
        let connector = native_tls::TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .build()?;
        let tls = MakeTlsConnector::new(connector);

        let (client, connection) = config.connect(tls.clone()).await.map_err(pg_error)?;
        tokio::spawn(async move {
            // Bağlantı kapanınca (düzgün ya da kopma) görev biter; kopma `is_closed` ile fark edilir.
            let _ = connection.await;
        });
        let cancel_token = client.cancel_token();
        Ok(Self {
            client,
            cancel_token,
            tls,
            tunnel: None,
        })
    }

    pub fn is_closed(&self) -> bool {
        self.client.is_closed()
    }

    pub async fn execute(&self, sql: &str, max_rows: usize) -> Result<Vec<QueryResult>> {
        let started = Instant::now();
        let stream = self.client.simple_query_raw(sql).await.map_err(pg_error)?;
        pin_mut!(stream);

        let mut results: Vec<QueryResult> = Vec::new();
        let mut current: Option<QueryResult> = None;

        while let Some(message) = stream.next().await {
            match message.map_err(pg_error)? {
                SimpleQueryMessage::RowDescription(columns) => {
                    current = Some(QueryResult {
                        columns: columns
                            .iter()
                            .map(|c| ResultColumn {
                                name: c.name().to_string(),
                                type_name: String::new(),
                            })
                            .collect(),
                        ..Default::default()
                    });
                }
                SimpleQueryMessage::Row(row) => {
                    let result = current.get_or_insert_with(QueryResult::default);
                    if result.rows.len() < max_rows {
                        result.rows.push(
                            (0..row.len())
                                .map(|i| row.get(i).map(str::to_string))
                                .collect(),
                        );
                    } else {
                        result.truncated = true;
                    }
                }
                SimpleQueryMessage::CommandComplete(count) => {
                    let mut result = current.take().unwrap_or_default();
                    if !result.has_rows() {
                        result.affected = Some(count);
                    }
                    result.elapsed = started.elapsed();
                    results.push(result);
                }
                _ => {}
            }
        }
        if let Some(mut result) = current.take() {
            result.elapsed = started.elapsed();
            results.push(result);
        }

        // Tek ifadelik sorgularda sütun tiplerini de gösterelim (en iyi çaba; hata yok sayılır).
        if results.len() == 1 && results[0].has_rows() {
            if let Ok(stmt) = self.client.prepare(sql).await {
                let result = &mut results[0];
                if stmt.columns().len() == result.columns.len() {
                    for (col, info) in result.columns.iter_mut().zip(stmt.columns()) {
                        col.type_name = info.type_().name().to_string();
                    }
                }
            }
        }

        Ok(results)
    }

    pub async fn cancel(&self) -> Result<()> {
        self.cancel_token
            .cancel_query(self.tls.clone())
            .await
            .map_err(pg_error)
    }
}

/// PostgreSQL hatasını okunaklı bir mesaja çevirir (detay, ipucu ve konum dahil).
fn pg_error(err: tokio_postgres::Error) -> anyhow::Error {
    if let Some(db) = err.as_db_error() {
        let mut msg = format!("{}: {}", db.severity(), db.message());
        if let Some(detail) = db.detail() {
            msg.push_str(&format!("\nDetay: {detail}"));
        }
        if let Some(hint) = db.hint() {
            msg.push_str(&format!("\nİpucu: {hint}"));
        }
        if let Some(tokio_postgres::error::ErrorPosition::Original(pos)) = db.position() {
            msg.push_str(&format!("\nKonum: {pos}"));
        }
        msg.push_str(&format!("\n[SQLSTATE {}]", db.code().code()));
        return anyhow!(msg);
    }
    let text = err.to_string();
    let mut source = std::error::Error::source(&err);
    let mut chain = text.clone();
    while let Some(s) = source {
        chain.push_str(&format!(": {s}"));
        source = s.source();
    }
    anyhow!(chain)
}
