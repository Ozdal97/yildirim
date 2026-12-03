//! Redis sürücüsü.
//!
//! Konsolda her satır bir Redis komutudur (`HGETALL kullanici:1`, `SET a "b c"` ...).
//! Yanıtlar tabloya çevrilir; böylece SQL sonuçlarıyla aynı ızgarada görünür.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use redis::Value;
use redis::aio::MultiplexedConnection;

use super::{ConnectionConfig, QueryResult, ResultColumn, SslMode, bytes_to_hex};

pub struct RedisSession {
    conn: MultiplexedConnection,
    pub db: i64,
    broken: std::sync::atomic::AtomicBool,
    /// SSH tüneli kullanılıyorsa oturumla birlikte yaşar.
    pub(crate) tunnel: Option<super::ssh::Tunnel>,
}

impl RedisSession {
    pub async fn connect(cfg: &ConnectionConfig, database: Option<&str>) -> Result<Self> {
        let db: i64 = database
            .or(Some(cfg.database.as_str()))
            .map(|d| d.trim().trim_start_matches("db"))
            .and_then(|d| d.parse().ok())
            .unwrap_or(0);
        let scheme = if cfg.ssl == SslMode::Require {
            "rediss"
        } else {
            "redis"
        };
        let mut auth = String::new();
        if !cfg.user.trim().is_empty() || !cfg.password.is_empty() {
            auth = format!("{}:{}@", encode(cfg.user.trim()), encode(&cfg.password));
        }
        let host = if cfg.host.trim().is_empty() {
            "127.0.0.1"
        } else {
            cfg.host.trim()
        };
        let port = if cfg.port == 0 { 6379 } else { cfg.port };
        let mut url = format!("{scheme}://{auth}{host}:{port}/{db}");
        if scheme == "rediss" {
            url.push_str("#insecure");
        }
        let client = redis::Client::open(url.as_str()).map_err(redis_error)?;
        let conn = tokio::time::timeout(
            Duration::from_secs(10),
            client.get_multiplexed_async_connection(),
        )
        .await
        .map_err(|_| anyhow!("Redis bağlantısı zaman aşımına uğradı"))?
        .map_err(redis_error)?;
        Ok(Self {
            conn,
            db,
            broken: Default::default(),
            tunnel: None,
        })
    }

    async fn run(&self, args: &[String]) -> Result<Value> {
        let mut cmd = redis::cmd(&args[0]);
        for arg in &args[1..] {
            cmd.arg(arg);
        }
        let mut conn = self.conn.clone();
        cmd.query_async::<Value>(&mut conn)
            .await
            .map_err(|e| self.fail(e))
    }

    fn fail(&self, err: redis::RedisError) -> anyhow::Error {
        if err.is_io_error() || err.is_connection_dropped() || err.is_unrecoverable_error() {
            self.broken
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        redis_error(err)
    }

    pub fn is_broken(&self) -> bool {
        self.broken.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Her satırı ayrı bir komut olarak çalıştırır (`#` ve `//` ile başlayan satırlar yorumdur).
    pub async fn execute(&self, text: &str, max_rows: usize) -> Result<Vec<QueryResult>> {
        let mut results = Vec::new();
        for line in text.lines() {
            let line = line.trim().trim_end_matches(';').trim();
            if line.is_empty()
                || line.starts_with('#')
                || line.starts_with("//")
                || line.starts_with("--")
            {
                continue;
            }
            let args = parse_command_line(line)?;
            if args.is_empty() {
                continue;
            }
            let started = Instant::now();
            let value = self.run(&args).await?;
            let mut result = value_to_result(&args, value, max_rows);
            result.elapsed = started.elapsed();
            result.statement = line.to_string();
            results.push(result);
        }
        if results.is_empty() {
            bail!("Çalıştırılacak Redis komutu yok");
        }
        Ok(results)
    }

    /// `db0`, `db1`… ve her birindeki anahtar sayısı.
    pub async fn databases(&self) -> Result<Vec<(String, u64)>> {
        let count = match self
            .run(&["CONFIG".into(), "GET".into(), "databases".into()])
            .await
        {
            Ok(Value::Array(items)) | Ok(Value::Set(items)) => items
                .get(1)
                .and_then(text)
                .and_then(|t| t.parse().ok())
                .unwrap_or(16),
            Ok(Value::Map(pairs)) => pairs
                .first()
                .and_then(|(_, v)| text(v))
                .and_then(|t| t.parse().ok())
                .unwrap_or(16),
            _ => 16,
        };
        let info = self
            .run(&["INFO".into(), "keyspace".into()])
            .await
            .ok()
            .and_then(|v| text(&v))
            .unwrap_or_default();
        let mut out = Vec::new();
        for i in 0..count {
            let prefix = format!("db{i}:keys=");
            let keys = info
                .lines()
                .find_map(|l| l.strip_prefix(&prefix))
                .and_then(|rest| rest.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            out.push((format!("db{i}"), keys));
        }
        Ok(out)
    }

    /// SCAN ile anahtarları (en fazla `limit`) ve türlerini döndürür.
    pub async fn scan_keys(&self, pattern: &str, limit: usize) -> Result<Vec<(String, String)>> {
        let mut cursor = "0".to_string();
        let mut keys: Vec<String> = Vec::new();
        loop {
            let reply = self
                .run(&[
                    "SCAN".into(),
                    cursor.clone(),
                    "MATCH".into(),
                    pattern.into(),
                    "COUNT".into(),
                    "1000".into(),
                ])
                .await?;
            let Value::Array(parts) = reply else { break };
            cursor = parts.first().and_then(text).unwrap_or_else(|| "0".into());
            if let Some(Value::Array(batch)) = parts.get(1) {
                keys.extend(batch.iter().filter_map(text));
            }
            if cursor == "0" || keys.len() >= limit {
                break;
            }
        }
        keys.sort();
        keys.dedup();
        keys.truncate(limit);

        let mut pipe = redis::pipe();
        for key in &keys {
            pipe.cmd("TYPE").arg(key);
        }
        let mut conn = self.conn.clone();
        let types: Vec<String> = if keys.is_empty() {
            Vec::new()
        } else {
            pipe.query_async(&mut conn)
                .await
                .map_err(|e| self.fail(e))?
        };
        Ok(keys
            .into_iter()
            .zip(types.into_iter().chain(std::iter::repeat(String::new())))
            .collect())
    }

    /// Bir anahtarın türüne uygun komutla değerini getirir.
    pub async fn key_value(
        &self,
        key: &str,
        max_rows: usize,
    ) -> Result<(String, i64, QueryResult)> {
        let kind = self
            .run(&["TYPE".into(), key.into()])
            .await
            .ok()
            .and_then(|v| text(&v))
            .unwrap_or_default();
        let ttl = match self.run(&["TTL".into(), key.into()]).await {
            Ok(Value::Int(n)) => n,
            _ => -1,
        };
        let limit = max_rows.saturating_sub(1).min(9_999).to_string();
        let args: Vec<String> = match kind.as_str() {
            "string" => vec!["GET".into(), key.into()],
            "hash" => vec!["HGETALL".into(), key.into()],
            "list" => vec!["LRANGE".into(), key.into(), "0".into(), limit],
            "set" => vec!["SMEMBERS".into(), key.into()],
            "zset" => vec![
                "ZRANGE".into(),
                key.into(),
                "0".into(),
                limit,
                "WITHSCORES".into(),
            ],
            "stream" => vec![
                "XRANGE".into(),
                key.into(),
                "-".into(),
                "+".into(),
                "COUNT".into(),
                max_rows.to_string(),
            ],
            "ReJSON-RL" => vec!["JSON.GET".into(), key.into()],
            "none" => bail!("Anahtar bulunamadı: {key}"),
            other => bail!("Desteklenmeyen anahtar türü: {other}"),
        };
        let started = Instant::now();
        let value = self.run(&args).await?;
        let mut result = value_to_result(&args, value, max_rows);
        result.elapsed = started.elapsed();
        result.statement = shell_join(&args);
        Ok((kind, ttl, result))
    }
}

/// Bir yanıtı tabloya çevirir.
fn value_to_result(args: &[String], value: Value, max_rows: usize) -> QueryResult {
    let command = args[0].to_ascii_uppercase();
    let sub = args
        .get(1)
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_default();
    let with_scores = args.iter().any(|a| a.eq_ignore_ascii_case("WITHSCORES"));
    let col = |name: &str| ResultColumn {
        name: name.into(),
        type_name: String::new(),
    };
    let mut result = QueryResult::default();

    let paired = matches!(command.as_str(), "HGETALL" | "XINFO")
        || (command == "CONFIG" && sub == "GET")
        || (with_scores && command.starts_with('Z'));

    match value {
        Value::Okay => result.affected = Some(0),
        Value::Array(items) | Value::Set(items) if paired => {
            let (k, v) = if with_scores {
                ("üye", "skor")
            } else {
                ("alan", "değer")
            };
            result.columns = vec![col(k), col(v)];
            for chunk in items.chunks(2) {
                if result.rows.len() >= max_rows {
                    result.truncated = true;
                    break;
                }
                result
                    .rows
                    .push(vec![chunk.first().map(render), chunk.get(1).map(render)]);
            }
        }
        Value::Map(pairs) => {
            let (k, v) = if with_scores {
                ("üye", "skor")
            } else {
                ("alan", "değer")
            };
            result.columns = vec![col(k), col(v)];
            for (key, val) in pairs {
                if result.rows.len() >= max_rows {
                    result.truncated = true;
                    break;
                }
                result
                    .rows
                    .push(vec![Some(render(&key)), Some(render(&val))]);
            }
        }
        Value::Array(items) | Value::Set(items) => {
            if command == "XRANGE" || command == "XREVRANGE" {
                result.columns = vec![col("id"), col("alanlar")];
                for entry in items.iter().take(max_rows) {
                    if let Value::Array(parts) = entry {
                        result
                            .rows
                            .push(vec![parts.first().map(render), parts.get(1).map(render)]);
                    }
                }
            } else {
                result.columns = vec![col("#"), col("değer")];
                for (i, item) in items.iter().enumerate() {
                    if i >= max_rows {
                        result.truncated = true;
                        break;
                    }
                    result
                        .rows
                        .push(vec![Some((i + 1).to_string()), Some(render(item))]);
                }
            }
        }
        Value::Int(n) => {
            result.columns = vec![ResultColumn {
                name: "sonuç".into(),
                type_name: "integer".into(),
            }];
            result.rows.push(vec![Some(n.to_string())]);
        }
        Value::Nil => {
            result.columns = vec![col("değer")];
            result.rows.push(vec![None]);
        }
        other => {
            result.columns = vec![col("değer")];
            result.rows.push(vec![Some(render(&other))]);
        }
    }
    result
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::SimpleString(s) => Some(s.clone()),
        Value::VerbatimString { text, .. } => Some(text.clone()),
        Value::Int(n) => Some(n.to_string()),
        Value::Okay => Some("OK".into()),
        _ => None,
    }
}

/// Bir değeri okunur metne çevirir (iç içe diziler JSON benzeri yazılır).
fn render(value: &Value) -> String {
    match value {
        Value::Nil => "(nil)".into(),
        Value::Int(n) => n.to_string(),
        Value::BulkString(bytes) => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => bytes_to_hex(bytes),
        },
        Value::SimpleString(s) => s.clone(),
        Value::Okay => "OK".into(),
        Value::Double(d) => d.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::VerbatimString { text, .. } => text.clone(),
        Value::BigNumber(n) => n.to_string(),
        Value::Array(items) | Value::Set(items) => {
            format!(
                "[{}]",
                items.iter().map(render).collect::<Vec<_>>().join(", ")
            )
        }
        Value::Map(pairs) => format!(
            "{{{}}}",
            pairs
                .iter()
                .map(|(k, v)| format!("{}: {}", render(k), render(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Attribute { data, .. } => render(data),
        Value::Push { data, .. } => format!(
            "[{}]",
            data.iter().map(render).collect::<Vec<_>>().join(", ")
        ),
        Value::ServerError(e) => format!("HATA: {e}"),
        _ => format!("{value:?}"),
    }
}

/// Kabuk benzeri ayrıştırma: boşlukla ayrılmış argümanlar, "çift" ve 'tek' tırnak, \ kaçışları.
pub fn parse_command_line(line: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_arg = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some('n') => current.push('\n'),
                            Some('t') => current.push('\t'),
                            Some('r') => current.push('\r'),
                            Some(other) => current.push(other),
                            None => bail!("Kapanmamış kaçış karakteri"),
                        },
                        Some(other) => current.push(other),
                        None => bail!("Kapanmamış çift tırnak"),
                    }
                }
            }
            '\'' => {
                in_arg = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(other) => current.push(other),
                        None => bail!("Kapanmamış tek tırnak"),
                    }
                }
            }
            c if c.is_whitespace() => {
                if in_arg {
                    args.push(std::mem::take(&mut current));
                    in_arg = false;
                }
            }
            other => {
                in_arg = true;
                current.push(other);
            }
        }
    }
    if in_arg {
        args.push(current);
    }
    Ok(args)
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.is_empty()
                || a.chars()
                    .any(|c| c.is_whitespace() || c == '"' || c == '\'')
            {
                format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn redis_error(err: redis::RedisError) -> anyhow::Error {
    anyhow!("Redis: {err}")
}

/// Konsolda otomatik tamamlama için yaygın Redis komutları.
pub const COMMANDS: &[(&str, &str)] = &[
    ("GET", "key"),
    ("SET", "key value [EX seconds]"),
    ("DEL", "key [key ...]"),
    ("EXISTS", "key"),
    ("EXPIRE", "key seconds"),
    ("TTL", "key"),
    ("PERSIST", "key"),
    ("TYPE", "key"),
    ("RENAME", "key newkey"),
    ("KEYS", "pattern"),
    ("SCAN", "cursor [MATCH pattern] [COUNT n]"),
    ("INCR", "key"),
    ("INCRBY", "key n"),
    ("DECR", "key"),
    ("MGET", "key [key ...]"),
    ("MSET", "key value [key value ...]"),
    ("APPEND", "key value"),
    ("STRLEN", "key"),
    ("HGET", "key field"),
    ("HSET", "key field value"),
    ("HGETALL", "key"),
    ("HDEL", "key field"),
    ("HKEYS", "key"),
    ("HVALS", "key"),
    ("HLEN", "key"),
    ("HINCRBY", "key field n"),
    ("LPUSH", "key value"),
    ("RPUSH", "key value"),
    ("LPOP", "key"),
    ("RPOP", "key"),
    ("LRANGE", "key start stop"),
    ("LLEN", "key"),
    ("LINDEX", "key index"),
    ("SADD", "key member"),
    ("SREM", "key member"),
    ("SMEMBERS", "key"),
    ("SISMEMBER", "key member"),
    ("SCARD", "key"),
    ("ZADD", "key score member"),
    ("ZRANGE", "key start stop [WITHSCORES]"),
    ("ZREVRANGE", "key start stop [WITHSCORES]"),
    ("ZSCORE", "key member"),
    ("ZREM", "key member"),
    ("ZCARD", "key"),
    ("XADD", "key * field value"),
    ("XRANGE", "key - +"),
    ("XLEN", "key"),
    ("PUBLISH", "channel message"),
    ("SELECT", "db"),
    ("DBSIZE", ""),
    ("INFO", "[section]"),
    ("CONFIG", "GET parameter"),
    ("CLIENT", "LIST"),
    ("FLUSHDB", ""),
    ("PING", ""),
    ("MEMORY", "USAGE key"),
    ("OBJECT", "ENCODING key"),
    ("JSON.GET", "key [path]"),
    ("JSON.SET", "key path value"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_args() {
        assert_eq!(
            parse_command_line(r#"SET "a b" 'c d'"#).unwrap(),
            vec!["SET", "a b", "c d"]
        );
        assert_eq!(
            parse_command_line(r#"SET k "x\"y""#).unwrap(),
            vec!["SET", "k", "x\"y"]
        );
        assert_eq!(
            parse_command_line(r#"SET k """#).unwrap(),
            vec!["SET", "k", ""]
        );
        assert!(parse_command_line(r#"SET k "x"#).is_err());
    }
}
