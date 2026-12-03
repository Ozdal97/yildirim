//! Veritabanı katmanı: bağlantı ayarları, oturumlar, sorgu çalıştırma ve şema keşfi.
//!
//! Her sürücü sonuçları sürücüden bağımsız `QueryResult` biçimine çevirir: tüm
//! değerler metin (`Option<String>`, `None` = NULL) olarak taşınır. Bu, DataGrip
//! benzeri bir istemci için yeterlidir ve her veri tipini tek tek çözme yükünü kaldırır.

pub mod guard;
mod introspect;
mod mssql;
mod mysql;
mod postgres;
pub mod rabbitmq;
pub mod redis;
pub mod split;
mod sqlite;
pub mod ssh;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

pub use introspect::{
    ColumnInfo, DbObject, ForeignKeyInfo, IndexInfo, ObjectKind, SchemaColumn, TableDetails,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Driver {
    #[serde(alias = "postgres", alias = "postgresql", alias = "pg")]
    Postgres,
    #[serde(alias = "mysql", alias = "mariadb")]
    MySql,
    #[serde(alias = "sqlite", alias = "sqlite3")]
    Sqlite,
    #[serde(alias = "redis")]
    Redis,
    #[serde(alias = "mssql", alias = "sqlserver")]
    MsSql,
    #[serde(alias = "rabbitmq", alias = "amqp")]
    RabbitMq,
}

impl Driver {
    pub const ALL: [Driver; 6] = [
        Driver::Postgres,
        Driver::MySql,
        Driver::MsSql,
        Driver::Sqlite,
        Driver::Redis,
        Driver::RabbitMq,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Driver::Postgres => "PostgreSQL",
            Driver::MySql => "MySQL / MariaDB",
            Driver::Sqlite => "SQLite",
            Driver::Redis => "Redis",
            Driver::MsSql => "SQL Server",
            Driver::RabbitMq => "RabbitMQ",
        }
    }

    /// SQL konuşan bir sürücü mü? (Redis komut tabanlıdır.)
    pub fn is_sql(self) -> bool {
        !matches!(self, Driver::Redis | Driver::RabbitMq)
    }

    pub fn default_port(self) -> u16 {
        match self {
            Driver::Postgres => 5432,
            Driver::MySql => 3306,
            Driver::Sqlite => 0,
            Driver::Redis => 6379,
            Driver::MsSql => 1433,
            Driver::RabbitMq => 15672,
        }
    }

    /// Bu sürücüde veritabanı → şema → tablo hiyerarşisi var mı?
    pub fn has_schemas(self) -> bool {
        matches!(self, Driver::Postgres | Driver::MsSql)
    }

    /// Her veritabanı için ayrı oturum (bağlantı) gerekir mi?
    pub fn session_per_database(self) -> bool {
        matches!(
            self,
            Driver::Postgres | Driver::MsSql | Driver::Redis | Driver::RabbitMq
        )
    }

    pub fn quote_ident(self, ident: &str) -> String {
        match self {
            Driver::MySql => format!("`{}`", ident.replace('`', "``")),
            Driver::MsSql => format!("[{}]", ident.replace(']', "]]")),
            _ => format!("\"{}\"", ident.replace('"', "\"\"")),
        }
    }

    /// Adı yalnızca gerekiyorsa tırnaklar (okunaklı SQL üretimi için).
    pub fn ident(self, ident: &str) -> String {
        let mut chars = ident.chars();
        let plain = match chars.next() {
            Some(c) if c == '_' || c.is_ascii_alphabetic() => {
                chars.all(|c| c == '_' || c == '$' || c.is_ascii_alphanumeric())
            }
            _ => false,
        };
        // PostgreSQL ve SQLite büyük harfli adları küçültür; korumak için tırnak gerekir.
        let case_ok = matches!(self, Driver::MySql | Driver::MsSql)
            || !ident.chars().any(|c| c.is_ascii_uppercase());
        if plain && case_ok && !RESERVED.contains(&ident.to_ascii_lowercase().as_str()) {
            ident.to_string()
        } else {
            self.quote_ident(ident)
        }
    }

    /// SQL metin sabiti (tek tırnaklı) üretir.
    pub fn quote_literal(self, value: &str) -> String {
        match self {
            // MySQL varsayılan sql_mode'da ters eğik çizgiyi kaçış karakteri sayar.
            Driver::MySql => format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''")),
            // N'' : Unicode (Türkçe karakterler) için.
            Driver::MsSql => format!("N'{}'", value.replace('\'', "''")),
            _ => format!("'{}'", value.replace('\'', "''")),
        }
    }

    /// Şema/tablo adını tam nitelikli biçimde yazar.
    pub fn qualified(self, schema: Option<&str>, table: &str) -> String {
        match schema {
            Some(s) if !s.is_empty() && self != Driver::Sqlite => {
                format!("{}.{}", self.ident(s), self.ident(table))
            }
            _ => self.ident(table),
        }
    }
}

/// Tırnaksız kullanılamayacak yaygın ayrılmış sözcükler.
const RESERVED: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "between",
    "both",
    "by",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "constraint",
    "create",
    "cross",
    "current_date",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "delete",
    "desc",
    "distinct",
    "do",
    "drop",
    "else",
    "end",
    "except",
    "exists",
    "false",
    "fetch",
    "for",
    "foreign",
    "from",
    "full",
    "grant",
    "group",
    "having",
    "in",
    "index",
    "inner",
    "insert",
    "intersect",
    "into",
    "is",
    "join",
    "key",
    "lateral",
    "leading",
    "left",
    "like",
    "limit",
    "natural",
    "not",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "outer",
    "primary",
    "references",
    "returning",
    "right",
    "select",
    "set",
    "some",
    "table",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "update",
    "user",
    "using",
    "values",
    "view",
    "when",
    "where",
    "window",
    "with",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
}

impl SslMode {
    pub const ALL: [SslMode; 3] = [SslMode::Disable, SslMode::Prefer, SslMode::Require];

    pub fn label(self) -> &'static str {
        match self {
            SslMode::Disable => "Kapalı",
            SslMode::Prefer => "Varsa kullan",
            SslMode::Require => "Zorunlu",
        }
    }
}

/// Bağlantının ait olduğu ortam.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    #[serde(
        alias = "dev",
        alias = "development",
        alias = "localhost",
        alias = "yerel"
    )]
    Local,
    #[serde(
        alias = "staging",
        alias = "stage",
        alias = "qa",
        alias = "uat",
        alias = "preprod"
    )]
    Test,
    #[serde(alias = "production", alias = "live", alias = "canli", alias = "canlı")]
    Prod,
    #[default]
    #[serde(other, alias = "")]
    Unspecified,
}

impl Environment {
    pub const ALL: [Environment; 4] = [
        Environment::Unspecified,
        Environment::Local,
        Environment::Test,
        Environment::Prod,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Environment::Local => "LOCAL",
            Environment::Test => "TEST",
            Environment::Prod => "PROD",
            Environment::Unspecified => "",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            Environment::Local => "Yerel",
            Environment::Test => "Test",
            Environment::Prod => "Canlı (prod)",
            Environment::Unspecified => "Belirtilmemiş",
        }
    }

    pub fn is_prod(self) -> bool {
        self == Environment::Prod
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub driver: Driver,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// PostgreSQL/MySQL: varsayılan veritabanı. SQLite: dosya yolu.
    pub database: String,
    pub ssl: SslMode,
    /// Yazma işlemlerini engeller (PostgreSQL/MySQL'de sunucu tarafında da).
    pub read_only: bool,
    /// Ortam: local / test / prod. Prod arayüzde kırmızı işaretlenir.
    pub environment: Environment,
    /// Gezgindeki klasör (genellikle proje adı).
    pub group: Option<String>,
    /// Sunucuya SSH üzerinden erişim (tünel / uzak SQLite).
    pub ssh: Option<ssh::SshConfig>,
    /// `projeler/*.json` dosyasından içe aktarıldıysa o dosya (ayar dosyasına yazılmaz).
    #[serde(skip)]
    pub imported_from: Option<std::path::PathBuf>,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: String::new(),
            driver: Driver::Postgres,
            host: "localhost".into(),
            port: 5432,
            user: String::new(),
            password: String::new(),
            database: String::new(),
            ssl: SslMode::Prefer,
            read_only: false,
            environment: Environment::Unspecified,
            group: None,
            ssh: None,
            imported_from: None,
        }
    }
}

impl ConnectionConfig {
    pub fn display_name(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.clone();
        }
        match self.driver {
            Driver::Sqlite => std::path::Path::new(&self.database)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "SQLite".into()),
            _ => format!("{}@{}", self.user, self.host),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ResultColumn {
    pub name: String,
    pub type_name: String,
}

impl ResultColumn {
    /// Sağa yaslanması gereken sayısal bir tür mü?
    pub fn is_numeric(&self) -> bool {
        let t = self.type_name.to_ascii_lowercase();
        [
            "int", "serial", "numeric", "decimal", "float", "double", "real", "money", "number",
            "long", "short", "tiny", "year", "bit",
        ]
        .iter()
        .any(|k| t.contains(k))
            && !t.contains("interval")
            && !t.contains("point")
    }
}

#[derive(Clone, Debug, Default)]
pub struct QueryResult {
    pub columns: Vec<ResultColumn>,
    pub rows: Vec<Vec<Option<String>>>,
    /// Satır döndürmeyen ifadeler için etkilenen satır sayısı.
    pub affected: Option<u64>,
    /// `max_rows` sınırına takılıp kesildi mi?
    pub truncated: bool,
    pub elapsed: Duration,
    pub statement: String,
}

impl QueryResult {
    pub fn has_rows(&self) -> bool {
        !self.columns.is_empty()
    }

    pub fn summary(&self) -> String {
        let ms = self.elapsed.as_secs_f64() * 1000.0;
        if self.has_rows() {
            format!(
                "{}{} satır, {:.0} ms",
                self.rows.len(),
                if self.truncated { "+" } else { "" },
                ms
            )
        } else if let Some(n) = self.affected {
            format!("{n} satır etkilendi, {ms:.0} ms")
        } else {
            format!("Tamamlandı, {ms:.0} ms")
        }
    }
}

/// Açık bir veritabanı oturumu.
pub enum Session {
    Postgres(postgres::PgSession),
    MySql(mysql::MySession),
    Sqlite(sqlite::LiteSession),
    Redis(redis::RedisSession),
    MsSql(mssql::MsSession),
    RabbitMq(rabbitmq::RabbitSession),
    /// Sunucudaki SQLite dosyası (SSH üzerinden, salt okunur).
    SqliteRemote(ssh::RemoteSqlite),
}

impl Session {
    pub async fn connect(cfg: &ConnectionConfig, database: Option<&str>) -> Result<Session> {
        let ssh = cfg.ssh.clone().filter(|s| s.is_set());
        if let Some(ssh) = &ssh {
            if cfg.driver == Driver::Sqlite {
                // Sunucudaki dosya SSH üzerinden, her zaman salt okunur açılır.
                let fut = ssh::RemoteSqlite::open(ssh, &cfg.database);
                return Ok(Session::SqliteRemote(
                    tokio::time::timeout(Duration::from_secs(30), fut)
                        .await
                        .map_err(|_| anyhow!("SSH bağlantısı zaman aşımına uğradı"))??,
                ));
            }
            let target_host = if cfg.host.trim().is_empty() {
                "127.0.0.1".to_string()
            } else {
                cfg.host.trim().to_string()
            };
            let target_port = if cfg.port == 0 {
                cfg.driver.default_port()
            } else {
                cfg.port
            };
            let tunnel = ssh::open_tunnel(ssh, &target_host, target_port).await?;
            let mut local = cfg.clone();
            local.host = "127.0.0.1".into();
            local.port = tunnel.local_port;
            local.ssh = None;
            let mut session = Box::pin(Self::connect(&local, database)).await?;
            session.attach_tunnel(tunnel);
            return Ok(session);
        }
        let fut = async {
            Ok::<_, anyhow::Error>(match cfg.driver {
                Driver::Postgres => {
                    Session::Postgres(postgres::PgSession::connect(cfg, database).await?)
                }
                Driver::MySql => Session::MySql(mysql::MySession::connect(cfg, database).await?),
                Driver::Sqlite => Session::Sqlite(sqlite::LiteSession::open(cfg).await?),
                Driver::Redis => Session::Redis(redis::RedisSession::connect(cfg, database).await?),
                Driver::MsSql => Session::MsSql(mssql::MsSession::connect(cfg, database).await?),
                Driver::RabbitMq => {
                    Session::RabbitMq(rabbitmq::RabbitSession::connect(cfg, database).await?)
                }
            })
        };
        let session = tokio::time::timeout(Duration::from_secs(15), fut)
            .await
            .map_err(|_| anyhow!("Bağlantı zaman aşımına uğradı (15 sn)"))??;
        if cfg.read_only {
            // Uygulama tarafındaki denetime ek olarak sunucu da yazmayı reddetsin.
            let sql = match cfg.driver {
                Driver::Postgres => Some("SET default_transaction_read_only = on"),
                Driver::MySql => Some("SET SESSION TRANSACTION READ ONLY"),
                _ => None,
            };
            if let Some(sql) = sql {
                session.execute(sql, 0).await?;
            }
        }
        Ok(session)
    }

    pub fn driver(&self) -> Driver {
        match self {
            Session::Postgres(_) => Driver::Postgres,
            Session::MySql(_) => Driver::MySql,
            Session::Sqlite(_) | Session::SqliteRemote(_) => Driver::Sqlite,
            Session::Redis(_) => Driver::Redis,
            Session::MsSql(_) => Driver::MsSql,
            Session::RabbitMq(_) => Driver::RabbitMq,
        }
    }

    pub fn is_closed(&self) -> bool {
        match self {
            Session::Postgres(s) => s.is_closed(),
            Session::MySql(s) => s.is_broken(),
            Session::MsSql(s) => s.is_broken(),
            Session::Redis(s) => s.is_broken(),
            Session::Sqlite(_) | Session::RabbitMq(_) | Session::SqliteRemote(_) => false,
        }
    }

    fn attach_tunnel(&mut self, tunnel: ssh::Tunnel) {
        let slot = match self {
            Session::Postgres(s) => &mut s.tunnel,
            Session::MySql(s) => &mut s.tunnel,
            Session::MsSql(s) => &mut s.tunnel,
            Session::Redis(s) => &mut s.tunnel,
            Session::RabbitMq(s) => &mut s.tunnel,
            Session::Sqlite(_) | Session::SqliteRemote(_) => return,
        };
        *slot = Some(tunnel);
    }

    /// Bağlantıyı sunucuya haber vererek kapatır (PostgreSQL ve diğerleri düşürülünce kapanır).
    pub async fn close(&self) {
        match self {
            Session::MySql(s) => s.close().await,
            Session::MsSql(s) => s.close().await,
            _ => {}
        }
    }

    /// SQL metnini çalıştırır. Metin birden fazla ifade içerebilir; her biri ayrı sonuç döner.
    pub async fn execute(&self, sql: &str, max_rows: usize) -> Result<Vec<QueryResult>> {
        match self {
            Session::Postgres(s) => s.execute(sql, max_rows).await,
            Session::MySql(s) => s.execute(sql, max_rows).await,
            Session::Sqlite(s) => s.execute(sql, max_rows).await,
            Session::Redis(s) => s.execute(sql, max_rows).await,
            Session::MsSql(s) => s.execute(sql, max_rows).await,
            Session::RabbitMq(s) => s.execute(sql, max_rows).await,
            Session::SqliteRemote(s) => s.execute(sql, max_rows).await,
        }
    }

    /// Tek bir sonuç bekleyen yardımcı (iç sorgular için).
    pub async fn query(&self, sql: &str) -> Result<QueryResult> {
        self.execute(sql, usize::MAX)
            .await?
            .into_iter()
            .rev()
            .find(|r| r.has_rows())
            .ok_or_else(|| anyhow!("sorgu sonuç döndürmedi"))
    }

    /// Çalışan sorguyu iptal etmeyi dener.
    pub async fn cancel(&self) -> Result<()> {
        match self {
            Session::Postgres(s) => s.cancel().await,
            Session::MySql(s) => s.cancel().await,
            Session::Sqlite(s) => {
                s.cancel();
                Ok(())
            }
            Session::Redis(_) => Err(anyhow!("Redis komutları iptal edilemez")),
            Session::MsSql(_) => Err(anyhow!(
                "SQL Server sorguları için iptal henüz desteklenmiyor"
            )),
            Session::RabbitMq(_) => Err(anyhow!("RabbitMQ istekleri iptal edilemez")),
            Session::SqliteRemote(_) => Err(anyhow!("Uzak SQLite sorguları iptal edilemez")),
        }
    }

    /// Bir anahtarı / kuyruğu inceler: (tür, ek bilgi, içerik).
    pub async fn inspect(
        &self,
        key: &str,
        max_rows: usize,
    ) -> Result<(String, String, QueryResult)> {
        match self {
            Session::Redis(r) => {
                let (kind, ttl, result) = r.key_value(key, max_rows).await?;
                let ttl = match ttl {
                    -1 => "süresiz".to_string(),
                    -2 => "yok".to_string(),
                    n => format!("{n} sn"),
                };
                Ok((kind, format!("TTL: {ttl}"), result))
            }
            Session::RabbitMq(r) => {
                let total = r
                    .queues()
                    .await?
                    .into_iter()
                    .find(|(n, _)| n == key)
                    .map(|(_, c)| c)
                    .unwrap_or(0);
                let result = r.peek(key, max_rows.min(200)).await?;
                // Yönetim API istatistikleri birkaç saniye gecikmeli güncellenir.
                let total = total.max(result.rows.len() as i64);
                Ok((
                    "kuyruk".into(),
                    format!(
                        "{total} mesaj · ilk {} gösteriliyor (kuyruğa geri konur)",
                        result.rows.len()
                    ),
                    result,
                ))
            }
            _ => Err(anyhow!("Bu bağlantı türünde anahtar görüntüleme yok")),
        }
    }

    /// Birden çok ifadeyi tek bir işlem (transaction) içinde çalıştırır.
    pub async fn execute_in_transaction(&self, statements: &[String]) -> Result<u64> {
        let (begin, commit, rollback) = match self.driver() {
            Driver::Redis | Driver::RabbitMq => {
                return Err(anyhow!("Bu bağlantı türünde işlem (transaction) yok"));
            }
            Driver::MsSql => (
                "BEGIN TRANSACTION",
                "COMMIT TRANSACTION",
                "ROLLBACK TRANSACTION",
            ),
            Driver::MySql => ("START TRANSACTION", "COMMIT", "ROLLBACK"),
            _ => ("BEGIN", "COMMIT", "ROLLBACK"),
        };
        self.execute(begin, 0).await?;
        let mut total = 0u64;
        for stmt in statements {
            match self.execute(stmt, 0).await {
                Ok(results) => {
                    total += results.iter().filter_map(|r| r.affected).sum::<u64>();
                }
                Err(err) => {
                    let _ = self.execute(rollback, 0).await;
                    return Err(err.context(format!("İşlem geri alındı. Hatalı ifade:\n{stmt}")));
                }
            }
        }
        self.execute(commit, 0).await?;
        Ok(total)
    }
}

/// Kullanılmayan gezgin/tablo oturumlarının kapatılacağı süre.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

struct SessionEntry {
    session: Arc<Session>,
    last_used: std::time::Instant,
}

/// Açık oturumları yönetir. Anahtar: `bağlantı|veritabanı|amaç`.
///
/// Canlı sunucular için kurallar:
/// - kopan bağlantı (`is_closed`) bir sonraki istekte sessizce yeniden açılır;
/// - "meta" (gezgin) ve "data" (tablo görünümü) oturumları [`IDLE_TIMEOUT`] boyunca
///   kullanılmazsa kapatılır; konsol oturumları sekme kapanınca kapatılır;
/// - kapatılan oturumda çalışan bir sorgu varsa önce iptal edilir;
/// - uygulama çıkarken tüm oturumlar sunucuya haber verilerek kapatılır.
#[derive(Default)]
pub struct DbManager {
    sessions: tokio::sync::Mutex<HashMap<String, SessionEntry>>,
}

fn key_parts(key: &str) -> (&str, &str, &str) {
    let mut parts = key.splitn(3, '|');
    (
        parts.next().unwrap_or(""),
        parts.next().unwrap_or(""),
        parts.next().unwrap_or(""),
    )
}

/// Oturumu kapatır; başka bir görev hâlâ kullanıyorsa (çalışan sorgu) önce iptal eder.
async fn shutdown(session: Arc<Session>) {
    if Arc::strong_count(&session) > 1 {
        let _ = tokio::time::timeout(Duration::from_secs(3), session.cancel()).await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), session.close()).await;
}

impl DbManager {
    pub fn session_key(conn_id: &str, database: Option<&str>, purpose: &str) -> String {
        format!("{conn_id}|{}|{purpose}", database.unwrap_or(""))
    }

    /// Var olan oturumu döndürür ya da yenisini açar.
    pub async fn session(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
        purpose: &str,
    ) -> Result<Arc<Session>> {
        let key = Self::session_key(&cfg.id, database, purpose);
        {
            let mut sessions = self.sessions.lock().await;
            if let Some(entry) = sessions.get_mut(&key) {
                if !entry.session.is_closed() {
                    entry.last_used = std::time::Instant::now();
                    return Ok(entry.session.clone());
                }
                // Kopmuş: at ve yeniden bağlan.
                if let Some(old) = sessions.remove(&key) {
                    tokio::spawn(shutdown(old.session));
                }
            }
        }
        let session = Arc::new(Session::connect(cfg, database).await?);
        let replaced = self.sessions.lock().await.insert(
            key,
            SessionEntry {
                session: session.clone(),
                last_used: std::time::Instant::now(),
            },
        );
        if let Some(old) = replaced {
            tokio::spawn(shutdown(old.session));
        }
        Ok(session)
    }

    pub async fn existing(
        &self,
        cfg_id: &str,
        database: Option<&str>,
        purpose: &str,
    ) -> Option<Arc<Session>> {
        let key = Self::session_key(cfg_id, database, purpose);
        self.sessions
            .lock()
            .await
            .get(&key)
            .map(|e| e.session.clone())
    }

    /// Bir bağlantıya ait (ya da verilen amaçla açılmış) oturumları kapatır.
    pub async fn close_matching(&self, conn_id: &str, purpose: Option<&str>) {
        let removed: Vec<Arc<Session>> = {
            let mut sessions = self.sessions.lock().await;
            let keys: Vec<String> = sessions
                .keys()
                .filter(|key| {
                    let (id, _, p) = key_parts(key);
                    id == conn_id && purpose.is_none_or(|want| want == p)
                })
                .cloned()
                .collect();
            keys.iter()
                .filter_map(|k| sessions.remove(k))
                .map(|e| e.session)
                .collect()
        };
        futures::future::join_all(removed.into_iter().map(shutdown)).await;
    }

    /// Uzun süre kullanılmayan gezgin/tablo oturumlarını kapatır.
    pub async fn reap_idle(&self, idle: Duration) -> usize {
        let removed: Vec<Arc<Session>> = {
            let mut sessions = self.sessions.lock().await;
            let keys: Vec<String> = sessions
                .iter()
                .filter(|(key, entry)| {
                    let (_, _, purpose) = key_parts(key);
                    matches!(purpose, "meta" | "data")
                        && entry.last_used.elapsed() >= idle
                        && Arc::strong_count(&entry.session) == 1
                })
                .map(|(k, _)| k.clone())
                .collect();
            keys.iter()
                .filter_map(|k| sessions.remove(k))
                .map(|e| e.session)
                .collect()
        };
        let n = removed.len();
        futures::future::join_all(removed.into_iter().map(shutdown)).await;
        n
    }

    /// Tüm oturumları kapatır (uygulama çıkışı).
    pub async fn close_all(&self) {
        let all: Vec<Arc<Session>> = self
            .sessions
            .lock()
            .await
            .drain()
            .map(|(_, e)| e.session)
            .collect();
        futures::future::join_all(all.into_iter().map(shutdown)).await;
    }

    pub async fn open_count(&self) -> usize {
        self.sessions.lock().await.len()
    }

    /// Hata bağlantı kopmasından kaynaklandıysa oturumu atar ki bir sonraki istek yeniden bağlansın.
    pub async fn forget_if_broken(&self, cfg_id: &str, database: Option<&str>, purpose: &str) {
        let key = Self::session_key(cfg_id, database, purpose);
        let mut sessions = self.sessions.lock().await;
        if sessions.get(&key).is_some_and(|e| e.session.is_closed()) {
            if let Some(old) = sessions.remove(&key) {
                tokio::spawn(shutdown(old.session));
            }
        }
    }
}

/// Bağlantıyı test eder: açar, basit bir sorgu çalıştırır, sunucu sürümünü döndürür.
pub async fn test_connection(cfg: &ConnectionConfig) -> Result<String> {
    let session = Session::connect(cfg, None).await?;
    let sql = match cfg.driver {
        Driver::Postgres => "SELECT version()",
        Driver::MySql => "SELECT CONCAT('MySQL ', VERSION())",
        Driver::Sqlite => "SELECT 'SQLite ' || sqlite_version()",
        Driver::Redis => "INFO server",
        Driver::MsSql => "SELECT @@VERSION",
        Driver::RabbitMq => "",
    };
    if let Session::RabbitMq(r) = &session {
        return r.version().await;
    }
    if let Session::Redis(_) = &session {
        let info = session.execute(sql, 10).await?;
        let text = info
            .first()
            .and_then(|r| r.rows.first())
            .and_then(|r| r.first().cloned().flatten())
            .unwrap_or_default();
        let version = text
            .lines()
            .find_map(|l| l.strip_prefix("redis_version:"))
            .unwrap_or("?")
            .trim()
            .to_string();
        return Ok(format!("Redis {version}"));
    }
    let result = session.query(sql).await?;
    Ok(result
        .rows
        .first()
        .and_then(|r| r.first().cloned().flatten())
        .unwrap_or_else(|| "bağlantı başarılı".into()))
}

/// Bağlantı hatasını ne olduğunu ve ne yapılacağını söyleyen bir açıklamaya çevirir.
pub fn explain_error(cfg: &ConnectionConfig, err: &str) -> String {
    let lower = err.to_lowercase();
    let target = match cfg.driver {
        Driver::Sqlite => cfg.database.clone(),
        _ => format!("{}:{}", cfg.host, cfg.port),
    };
    let ssh = cfg.ssh.as_ref().filter(|s| s.is_set());
    let hint = if lower.contains("ssh")
        && (lower.contains("timed out") || lower.contains("zaman aşımı"))
    {
        format!(
            "SSH sunucusuna ulaşılamıyor ({}). Bu ağdan SSH (22) engelli olabilir ya da VPN gerekli.",
            ssh.map(|s| s.label()).unwrap_or_default()
        )
    } else if lower.contains("anahtarı tanınmıyor")
        || lower.contains("permission denied (publickey")
    {
        if lower.contains("permission denied") {
            format!(
                "SSH girişi reddedildi ({}): kullanıcı adı veya anahtar dosyası yanlış.",
                ssh.map(|s| s.label()).unwrap_or_default()
            )
        } else {
            return err.to_string();
        }
    } else if lower.contains("connection refused") {
        if ssh.is_some() {
            format!("Tünel açıldı ama sunucu tarafında {target} adresinde veritabanı dinlemiyor.")
        } else {
            format!(
                "Sunucu çalışmıyor: {target} adresinde dinleyen yok (Docker kapsayıcısı kapalı olabilir)."
            )
        }
    } else if lower.contains("password missing") || lower.contains("no password") {
        "Parola girilmemiş. Bağlantıya sağ tık → Bağlantıyı Düzenle → Parola.".to_string()
    } else if lower.contains("password authentication failed")
        || lower.contains("access denied for user")
        || lower.contains("login failed for user")
        || lower.contains("(401)")
        || lower.contains("wrongpass")
        || lower.contains("invalid username-password")
    {
        "Kullanıcı adı veya parola hatalı.".to_string()
    } else if lower.contains("failed to lookup address")
        || lower.contains("nodename nor servname")
        || lower.contains("name or service not known")
        || lower.contains("no such host")
    {
        format!(
            "Sunucu adı çözülemedi ({}). Şirket ağı/VPN gerekli olabilir.",
            cfg.host
        )
    } else if lower.contains("timed out") || lower.contains("zaman aşımı") {
        format!("Sunucuya ulaşılamıyor ({target}). VPN ya da güvenlik duvarı engelliyor olabilir.")
    } else if lower.contains("unable to open database file") {
        format!("SQLite dosyası bulunamadı: {}", cfg.database)
    } else {
        return err.to_string();
    };
    let detail: String = err.lines().next().unwrap_or("").chars().take(140).collect();
    format!("{hint}\n({detail})")
}

/// Ham bir değeri ekranda gösterilecek tek satırlık metne çevirir.
pub fn display_cell(value: &Option<String>, max_chars: usize) -> String {
    match value {
        None => "NULL".into(),
        Some(v) => {
            let mut out = String::with_capacity(v.len().min(max_chars + 1));
            for (i, ch) in v.chars().enumerate() {
                if i >= max_chars {
                    out.push('…');
                    break;
                }
                out.push(match ch {
                    '\n' | '\r' | '\t' => ' ',
                    c => c,
                });
            }
            out
        }
    }
}

pub fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        s.push_str(&format!("{b:02X}"));
    }
    s
}

#[cfg(test)]
mod tests;
