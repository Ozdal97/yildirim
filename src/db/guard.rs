//! Salt okunur bağlantılar için yazma ifadesi denetimi.
//!
//! Bu, PostgreSQL/MySQL'de sunucu tarafında açılan salt okunur oturumun yanında
//! ikinci bir güvenlik katmanıdır; SQL Server, SQLite, Redis ve RabbitMQ'da ise
//! tek koruma budur. Şüphede kalınca engeller.

use super::Driver;

/// İfade salt okunur bir bağlantıda çalıştırılabilir mi? Değilse nedeni döner.
pub fn check_read_only(driver: Driver, statement: &str) -> Result<(), String> {
    let deny = |what: &str| Err(format!("Bu bağlantı salt okunur: {what} çalıştırılamaz."));
    match driver {
        Driver::Redis => {
            for line in statement
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
            {
                let cmd = line
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_uppercase();
                let sub = line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_ascii_uppercase();
                let allowed = REDIS_READ.contains(&cmd.as_str())
                    || (cmd == "CONFIG" && sub == "GET")
                    || (cmd == "CLIENT"
                        && matches!(sub.as_str(), "LIST" | "INFO" | "GETNAME" | "ID"))
                    || (cmd == "MEMORY" && sub == "USAGE")
                    || (cmd == "OBJECT"
                        && matches!(sub.as_str(), "ENCODING" | "IDLETIME" | "FREQ" | "REFCOUNT"));
                if !allowed {
                    return deny(&format!("Redis `{cmd}` komutu"));
                }
            }
            Ok(())
        }
        Driver::RabbitMq => {
            for line in statement
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
            {
                let cmd = line
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !matches!(
                    cmd.as_str(),
                    "overview"
                        | "queues"
                        | "exchanges"
                        | "bindings"
                        | "connections"
                        | "consumers"
                        | "vhosts"
                        | "get"
                        | "peek"
                        | "help"
                        | "?"
                ) {
                    return deny(&format!("RabbitMQ `{cmd}` komutu"));
                }
            }
            Ok(())
        }
        _ => {
            let normalized = strip_comments(statement).to_ascii_uppercase();
            let words: Vec<&str> = normalized
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|w| !w.is_empty())
                .collect();
            let Some(first) = words.first().copied() else {
                return Ok(());
            };
            let has_write_word = words.iter().any(|w| WRITE_WORDS.contains(w));
            match first {
                "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "VALUES" | "TABLE" | "USE" | "BEGIN"
                | "COMMIT" | "ROLLBACK" | "START" => {
                    // `SELECT ... INTO yeni_tablo` (PostgreSQL/SQL Server) yazmadır.
                    if first == "SELECT"
                        && words.contains(&"INTO")
                        && !matches!(driver, Driver::MySql)
                    {
                        return deny("SELECT … INTO");
                    }
                    if first == "SELECT"
                        && words.iter().any(|w| {
                            matches!(
                                *w,
                                "NEXTVAL" | "SETVAL" | "PG_TERMINATE_BACKEND" | "PG_CANCEL_BACKEND"
                            )
                        })
                    {
                        return deny("durum değiştiren fonksiyon");
                    }
                    Ok(())
                }
                "WITH" | "EXPLAIN" => {
                    let analyze = words.contains(&"ANALYZE") || words.contains(&"ANALYSE");
                    if has_write_word && (first == "WITH" || analyze) {
                        deny("yazma içeren ifade")
                    } else {
                        Ok(())
                    }
                }
                "SET" => {
                    // Oturum ayarları serbest; salt okunur modu kapatma ve global ayarlar değil.
                    if normalized.contains("READ_ONLY")
                        || normalized.contains("READ WRITE")
                        || words.contains(&"GLOBAL")
                        || words.contains(&"PERSIST")
                    {
                        deny("bu SET ifadesi")
                    } else {
                        Ok(())
                    }
                }
                "PRAGMA" => {
                    if normalized.contains('=') {
                        deny("ayar değiştiren PRAGMA")
                    } else {
                        Ok(())
                    }
                }
                other => deny(&format!("`{other}` ifadesi")),
            }
        }
    }
}

const WRITE_WORDS: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "UPSERT", "TRUNCATE", "DROP", "ALTER", "CREATE",
    "GRANT", "REVOKE", "REPLACE", "RENAME", "COPY", "CALL", "EXEC", "EXECUTE", "VACUUM", "REINDEX",
    "CLUSTER", "LOCK",
];

const REDIS_READ: &[&str] = &[
    "GET",
    "MGET",
    "STRLEN",
    "GETRANGE",
    "EXISTS",
    "TYPE",
    "TTL",
    "PTTL",
    "KEYS",
    "SCAN",
    "DBSIZE",
    "INFO",
    "PING",
    "ECHO",
    "TIME",
    "HGET",
    "HMGET",
    "HGETALL",
    "HKEYS",
    "HVALS",
    "HLEN",
    "HEXISTS",
    "HSCAN",
    "HSTRLEN",
    "LRANGE",
    "LLEN",
    "LINDEX",
    "LPOS",
    "SMEMBERS",
    "SISMEMBER",
    "SMISMEMBER",
    "SCARD",
    "SSCAN",
    "SRANDMEMBER",
    "SINTER",
    "SUNION",
    "SDIFF",
    "ZRANGE",
    "ZREVRANGE",
    "ZRANGEBYSCORE",
    "ZREVRANGEBYSCORE",
    "ZSCORE",
    "ZMSCORE",
    "ZCARD",
    "ZCOUNT",
    "ZRANK",
    "ZREVRANK",
    "ZSCAN",
    "XRANGE",
    "XREVRANGE",
    "XLEN",
    "XINFO",
    "XPENDING",
    "PFCOUNT",
    "GEOPOS",
    "GEODIST",
    "GEOSEARCH",
    "BITCOUNT",
    "GETBIT",
    "JSON.GET",
    "JSON.MGET",
    "JSON.TYPE",
    "JSON.STRLEN",
    "JSON.OBJKEYS",
    "JSON.ARRLEN",
    "SELECT",
    "RANDOMKEY",
    "LASTSAVE",
    "SLOWLOG",
    "COMMAND",
    "DUMP",
];

fn strip_comments(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            // Dize içeriğini atla ki 'DELETE' gibi metinler yazma sayılmasın.
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                out.push(' ');
            }
            '-' if chars.peek() == Some(&'-') => {
                while let Some(n) = chars.next() {
                    if n == '\n' {
                        break;
                    }
                }
                out.push(' ');
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_reads_blocks_writes() {
        let pg = Driver::Postgres;
        assert!(check_read_only(pg, "SELECT * FROM t WHERE ad = 'DELETE'").is_ok());
        assert!(check_read_only(pg, "-- yorum\nselect 1").is_ok());
        assert!(check_read_only(pg, "WITH x AS (SELECT 1) SELECT * FROM x").is_ok());
        assert!(check_read_only(pg, "EXPLAIN SELECT 1").is_ok());
        assert!(check_read_only(pg, "SET search_path TO app").is_ok());
        assert!(check_read_only(pg, "UPDATE t SET a = 1").is_err());
        assert!(check_read_only(pg, "delete from t").is_err());
        assert!(
            check_read_only(pg, "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d").is_err()
        );
        assert!(check_read_only(pg, "EXPLAIN ANALYZE DELETE FROM t").is_err());
        assert!(check_read_only(pg, "SELECT * INTO yedek FROM t").is_err());
        assert!(check_read_only(pg, "SET default_transaction_read_only = off").is_err());
        assert!(check_read_only(pg, "DROP TABLE t").is_err());
        assert!(check_read_only(pg, "CALL temizle()").is_err());
        assert!(check_read_only(Driver::MySql, "SET GLOBAL max_connections = 1").is_err());
        assert!(check_read_only(Driver::Sqlite, "PRAGMA table_info(t)").is_ok());
        assert!(check_read_only(Driver::Sqlite, "PRAGMA journal_mode = WAL").is_err());
    }

    #[test]
    fn redis_and_rabbit() {
        assert!(
            check_read_only(
                Driver::Redis,
                "GET a\nHGETALL b\n# yorum\nCONFIG GET maxmemory"
            )
            .is_ok()
        );
        assert!(check_read_only(Driver::Redis, "SET a 1").is_err());
        assert!(check_read_only(Driver::Redis, "FLUSHDB").is_err());
        assert!(check_read_only(Driver::Redis, "CONFIG SET maxmemory 1").is_err());
        assert!(check_read_only(Driver::RabbitMq, "queues\nget siparisler 5").is_ok());
        assert!(check_read_only(Driver::RabbitMq, "purge siparisler").is_err());
        assert!(check_read_only(Driver::RabbitMq, "publish \"\" q merhaba").is_err());
    }
}
