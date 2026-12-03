//! RabbitMQ (yönetim HTTP API'si üzerinden).
//!
//! RabbitMQ bir veritabanı değil, mesaj kuyruğudur. Yıldırım onu yönetim eklentisinin
//! (`rabbitmq_management`, varsayılan port 15672) REST API'siyle gezer:
//! vhost → kuyruklar / exchange'ler. Konsolda her satır bir komuttur:
//!
//! ```text
//! overview                           genel durum
//! queues | exchanges | bindings      listeler
//! connections | vhosts | consumers
//! get <kuyruk> [adet]                mesajlara göz at (kuyruktan düşürmeden)
//! publish <exchange> <anahtar> <ileti>   ileti yayınla ("" = varsayılan exchange)
//! purge <kuyruk>                     kuyruğu boşalt
//! declare <kuyruk>                   kalıcı kuyruk oluştur
//! delete <kuyruk>                    kuyruğu sil
//! ```

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use super::redis::parse_command_line;
use super::{ConnectionConfig, QueryResult, ResultColumn, SslMode};

pub struct RabbitSession {
    http: reqwest::Client,
    base: String,
    user: String,
    password: String,
    pub vhost: String,
    /// SSH tüneli kullanılıyorsa oturumla birlikte yaşar.
    pub(crate) tunnel: Option<super::ssh::Tunnel>,
}

pub const COMMANDS: &[(&str, &str)] = &[
    ("overview", "genel durum"),
    ("queues", "kuyruklar"),
    ("exchanges", "exchange'ler"),
    ("bindings", "bağlamalar"),
    ("connections", "bağlantılar"),
    ("consumers", "tüketiciler"),
    ("vhosts", "sanal sunucular"),
    ("get", "<kuyruk> [adet] — mesajlara göz at"),
    ("publish", "<exchange> <anahtar> <ileti>"),
    ("purge", "<kuyruk> — kuyruğu boşalt"),
    ("declare", "<kuyruk> — kuyruk oluştur"),
    ("delete", "<kuyruk> — kuyruğu sil"),
    ("help", "komut listesi"),
];

fn enc(segment: &str) -> String {
    let mut out = String::new();
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// İlk `n` argümanı (tırnak kurallarıyla) atlayıp satırın geri kalanını olduğu gibi döndürür.
fn raw_tail(line: &str, n: usize) -> String {
    let mut chars = line.char_indices().peekable();
    for _ in 0..n {
        while chars.peek().is_some_and(|(_, c)| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek().map(|(_, c)| *c) {
            Some(q @ ('"' | '\'')) => {
                chars.next();
                while let Some((_, c)) = chars.next() {
                    if c == '\\' && q == '"' {
                        chars.next();
                    } else if c == q {
                        break;
                    }
                }
            }
            Some(_) => {
                while chars.peek().is_some_and(|(_, c)| !c.is_whitespace()) {
                    chars.next();
                }
            }
            None => return String::new(),
        }
    }
    chars
        .peek()
        .map(|(i, _)| line[*i..].trim().to_string())
        .unwrap_or_default()
}

fn col(name: &str) -> ResultColumn {
    ResultColumn {
        name: name.into(),
        type_name: String::new(),
    }
}

fn num_col(name: &str) -> ResultColumn {
    ResultColumn {
        name: name.into(),
        type_name: "integer".into(),
    }
}

fn text(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

impl RabbitSession {
    pub async fn connect(cfg: &ConnectionConfig, database: Option<&str>) -> Result<Self> {
        let scheme = if cfg.ssl == SslMode::Require {
            "https"
        } else {
            "http"
        };
        let host = if cfg.host.trim().is_empty() {
            "127.0.0.1"
        } else {
            cfg.host.trim()
        };
        let port = if cfg.port == 0 { 15672 } else { cfg.port };
        let vhost = database
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .or_else(|| Some(cfg.database.trim().to_string()).filter(|d| !d.is_empty()))
            .unwrap_or_else(|| "/".into());
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .danger_accept_invalid_certs(true)
            .build()?;
        let session = Self {
            http,
            base: format!("{scheme}://{host}:{port}/api"),
            user: if cfg.user.trim().is_empty() {
                "guest".into()
            } else {
                cfg.user.trim().to_string()
            },
            password: if cfg.password.is_empty() && cfg.user.trim().is_empty() {
                "guest".into()
            } else {
                cfg.password.clone()
            },
            vhost,
            tunnel: None,
        };
        session.get_json("/overview").await.map_err(|e| {
            anyhow!("{e}\nNot: Yıldırım RabbitMQ'ya yönetim API'si (varsayılan port 15672) üzerinden bağlanır.")
        })?;
        Ok(session)
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        let url = format!("{}{path}", self.base);
        let mut req = self
            .http
            .request(method, &url)
            .basic_auth(&self.user, Some(&self.password));
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.map_err(|e| {
            // reqwest asıl nedeni (ör. "Connection refused") alt hata zincirinde tutar.
            let mut msg = e.to_string();
            let mut source = std::error::Error::source(&e);
            while let Some(inner) = source {
                msg.push_str(&format!(": {inner}"));
                source = inner.source();
            }
            anyhow!("RabbitMQ'ya ulaşılamadı: {msg}")
        })?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            let reason = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| text(v.get("reason")).or_else(|| text(v.get("error"))))
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            if status.as_u16() == 401 {
                bail!("RabbitMQ: kimlik doğrulama başarısız (401) — kullanıcı adı/parola hatalı");
            }
            bail!("RabbitMQ: {status} — {reason}");
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn get_json(&self, path: &str) -> Result<Value> {
        self.request(reqwest::Method::GET, path, None).await
    }

    fn vh(&self) -> String {
        enc(&self.vhost)
    }

    pub async fn version(&self) -> Result<String> {
        let o = self.get_json("/overview").await?;
        Ok(format!(
            "RabbitMQ {}",
            text(o.get("rabbitmq_version")).unwrap_or_else(|| "?".into())
        ))
    }

    pub async fn vhosts(&self) -> Result<Vec<String>> {
        let v = self.get_json("/vhosts").await?;
        Ok(v.as_array()
            .map(|a| a.iter().filter_map(|x| text(x.get("name"))).collect())
            .unwrap_or_default())
    }

    /// (kuyruk adı, mesaj sayısı) listesi.
    pub async fn queues(&self) -> Result<Vec<(String, i64)>> {
        let v = self.get_json(&format!("/queues/{}", self.vh())).await?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|q| {
                        Some((
                            text(q.get("name"))?,
                            q.get("messages").and_then(Value::as_i64).unwrap_or(0),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// (exchange adı, tür) listesi; varsayılan exchange "(varsayılan)" olarak gösterilir.
    pub async fn exchanges(&self) -> Result<Vec<(String, String)>> {
        let v = self.get_json(&format!("/exchanges/{}", self.vh())).await?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| {
                        let name = text(e.get("name"))?;
                        Some((
                            if name.is_empty() {
                                "(varsayılan)".into()
                            } else {
                                name
                            },
                            text(e.get("type")).unwrap_or_default(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn table(&self, value: &Value, fields: &[(&str, &str, bool)], max_rows: usize) -> QueryResult {
        let mut result = QueryResult {
            columns: fields
                .iter()
                .map(|(_, label, numeric)| if *numeric { num_col(label) } else { col(label) })
                .collect(),
            ..Default::default()
        };
        for item in value.as_array().into_iter().flatten() {
            if result.rows.len() >= max_rows {
                result.truncated = true;
                break;
            }
            result.rows.push(
                fields
                    .iter()
                    .map(|(path, _, _)| text(item.pointer(path)))
                    .collect(),
            );
        }
        result
    }

    /// Kuyruktaki mesajlara göz atar (ack_requeue_true: mesajlar kuyruğa geri konur).
    pub async fn peek(&self, queue: &str, count: usize) -> Result<QueryResult> {
        let v = self
            .request(
                reqwest::Method::POST,
                &format!("/queues/{}/{}/get", self.vh(), enc(queue)),
                Some(json!({ "count": count, "ackmode": "ack_requeue_true", "encoding": "auto", "truncate": 50000 })),
            )
            .await?;
        let mut result = QueryResult {
            columns: vec![
                num_col("#"),
                col("ileti"),
                col("yönlendirme anahtarı"),
                col("exchange"),
                col("tekrar"),
                col("özellikler"),
            ],
            ..Default::default()
        };
        for (i, m) in v.as_array().into_iter().flatten().enumerate() {
            result.rows.push(vec![
                Some((i + 1).to_string()),
                text(m.get("payload")),
                text(m.get("routing_key")),
                text(m.get("exchange")).map(|e| {
                    if e.is_empty() {
                        "(varsayılan)".into()
                    } else {
                        e
                    }
                }),
                text(m.get("redelivered")),
                m.get("properties").map(|p| p.to_string()),
            ]);
        }
        Ok(result)
    }

    pub async fn execute(&self, script: &str, max_rows: usize) -> Result<Vec<QueryResult>> {
        let mut results = Vec::new();
        for line in script.lines() {
            let line = line.trim().trim_end_matches(';').trim();
            if line.is_empty()
                || line.starts_with('#')
                || line.starts_with("//")
                || line.starts_with("--")
            {
                continue;
            }
            let args = parse_command_line(line)?;
            let Some(cmd) = args.first().map(|c| c.to_ascii_lowercase()) else {
                continue;
            };
            let started = Instant::now();
            let vh = self.vh();
            let arg = |i: usize| args.get(i).cloned();
            let mut result = match cmd.as_str() {
                "help" | "?" => QueryResult {
                    columns: vec![col("komut"), col("açıklama")],
                    rows: COMMANDS
                        .iter()
                        .map(|(c, d)| vec![Some(c.to_string()), Some(d.to_string())])
                        .collect(),
                    ..Default::default()
                },
                "overview" => {
                    let o = self.get_json("/overview").await?;
                    let pairs = [
                        ("RabbitMQ sürümü", "/rabbitmq_version"),
                        ("Erlang sürümü", "/erlang_version"),
                        ("Küme", "/cluster_name"),
                        ("Düğüm", "/node"),
                        ("Toplam mesaj", "/queue_totals/messages"),
                        ("Hazır", "/queue_totals/messages_ready"),
                        ("Onaysız", "/queue_totals/messages_unacknowledged"),
                        ("Kuyruk", "/object_totals/queues"),
                        ("Exchange", "/object_totals/exchanges"),
                        ("Bağlantı", "/object_totals/connections"),
                        ("Tüketici", "/object_totals/consumers"),
                    ];
                    QueryResult {
                        columns: vec![col("özellik"), col("değer")],
                        rows: pairs
                            .iter()
                            .map(|(k, p)| vec![Some(k.to_string()), text(o.pointer(p))])
                            .collect(),
                        ..Default::default()
                    }
                }
                "queues" => {
                    let v = self.get_json(&format!("/queues/{vh}")).await?;
                    self.table(
                        &v,
                        &[
                            ("/name", "ad", false),
                            ("/messages", "mesaj", true),
                            ("/messages_ready", "hazır", true),
                            ("/messages_unacknowledged", "onaysız", true),
                            ("/consumers", "tüketici", true),
                            ("/type", "tür", false),
                            ("/durable", "kalıcı", false),
                            ("/state", "durum", false),
                        ],
                        max_rows,
                    )
                }
                "exchanges" => {
                    let v = self.get_json(&format!("/exchanges/{vh}")).await?;
                    self.table(
                        &v,
                        &[
                            ("/name", "ad", false),
                            ("/type", "tür", false),
                            ("/durable", "kalıcı", false),
                            ("/auto_delete", "otomatik sil", false),
                            ("/internal", "iç", false),
                        ],
                        max_rows,
                    )
                }
                "bindings" => {
                    let v = self.get_json(&format!("/bindings/{vh}")).await?;
                    self.table(
                        &v,
                        &[
                            ("/source", "kaynak", false),
                            ("/destination", "hedef", false),
                            ("/destination_type", "hedef türü", false),
                            ("/routing_key", "anahtar", false),
                        ],
                        max_rows,
                    )
                }
                "connections" => {
                    let v = self.get_json("/connections").await?;
                    self.table(
                        &v,
                        &[
                            ("/name", "ad", false),
                            ("/user", "kullanıcı", false),
                            ("/vhost", "vhost", false),
                            ("/state", "durum", false),
                            ("/channels", "kanal", true),
                        ],
                        max_rows,
                    )
                }
                "consumers" => {
                    let v = self.get_json(&format!("/consumers/{vh}")).await?;
                    self.table(
                        &v,
                        &[
                            ("/queue/name", "kuyruk", false),
                            ("/consumer_tag", "etiket", false),
                            ("/ack_required", "onay", false),
                            ("/prefetch_count", "prefetch", true),
                        ],
                        max_rows,
                    )
                }
                "vhosts" => {
                    let v = self.get_json("/vhosts").await?;
                    self.table(
                        &v,
                        &[
                            ("/name", "ad", false),
                            ("/messages", "mesaj", true),
                            ("/tracing", "izleme", false),
                        ],
                        max_rows,
                    )
                }
                "get" | "peek" => {
                    let queue = arg(1).ok_or_else(|| anyhow!("Kullanım: get <kuyruk> [adet]"))?;
                    let count = arg(2)
                        .and_then(|c| c.parse().ok())
                        .unwrap_or(10usize)
                        .min(max_rows);
                    self.peek(&queue, count).await?
                }
                "publish" => {
                    let (Some(exchange), Some(key)) = (arg(1), arg(2)) else {
                        bail!("Kullanım: publish <exchange> <yönlendirme anahtarı> <ileti>");
                    };
                    // İleti, ilk üç argümandan sonraki ham metindir (içindeki tırnaklar korunur).
                    let payload = raw_tail(line, 3);
                    let exchange = if exchange.is_empty() || exchange == "(varsayılan)" {
                        "amq.default".to_string()
                    } else {
                        exchange
                    };
                    let v = self
                        .request(
                            reqwest::Method::POST,
                            &format!("/exchanges/{vh}/{}/publish", enc(&exchange)),
                            Some(json!({ "properties": {}, "routing_key": key, "payload": payload, "payload_encoding": "string" })),
                        )
                        .await?;
                    let routed = v.get("routed").and_then(Value::as_bool).unwrap_or(false);
                    QueryResult {
                        columns: vec![col("sonuç")],
                        rows: vec![vec![Some(if routed {
                            "İleti yönlendirildi".into()
                        } else {
                            "İleti hiçbir kuyruğa yönlenmedi".into()
                        })]],
                        ..Default::default()
                    }
                }
                "purge" => {
                    let queue = arg(1).ok_or_else(|| anyhow!("Kullanım: purge <kuyruk>"))?;
                    self.request(
                        reqwest::Method::DELETE,
                        &format!("/queues/{vh}/{}/contents", enc(&queue)),
                        None,
                    )
                    .await?;
                    QueryResult {
                        affected: Some(0),
                        ..Default::default()
                    }
                }
                "declare" => {
                    let queue = arg(1).ok_or_else(|| anyhow!("Kullanım: declare <kuyruk>"))?;
                    self.request(
                        reqwest::Method::PUT,
                        &format!("/queues/{vh}/{}", enc(&queue)),
                        Some(json!({ "durable": true })),
                    )
                    .await?;
                    QueryResult {
                        affected: Some(0),
                        ..Default::default()
                    }
                }
                "delete" => {
                    let queue = arg(1).ok_or_else(|| anyhow!("Kullanım: delete <kuyruk>"))?;
                    self.request(
                        reqwest::Method::DELETE,
                        &format!("/queues/{vh}/{}", enc(&queue)),
                        None,
                    )
                    .await?;
                    QueryResult {
                        affected: Some(0),
                        ..Default::default()
                    }
                }
                other => bail!("Bilinmeyen RabbitMQ komutu: {other} (yardım için: help)"),
            };
            result.elapsed = started.elapsed();
            result.statement = line.to_string();
            results.push(result);
        }
        if results.is_empty() {
            bail!("Çalıştırılacak komut yok (yardım için: help)");
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::raw_tail;

    #[test]
    fn publish_payload_keeps_quotes() {
        assert_eq!(
            raw_tail(r#"publish "" siparisler {"id": 1, "ad": "Ayşe"}"#, 3),
            r#"{"id": 1, "ad": "Ayşe"}"#
        );
        assert_eq!(
            raw_tail("publish amq.direct anahtar  merhaba dünya ", 3),
            "merhaba dünya"
        );
        assert_eq!(raw_tail("publish x y", 3), "");
    }
}
