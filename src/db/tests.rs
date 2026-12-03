//! Entegrasyon testleri. PostgreSQL/MySQL testleri yalnızca `YILDIRIM_IT=1` ile çalışır:
//!
//! ```sh
//! docker run -d --rm --name yildirim-test-pg -e POSTGRES_PASSWORD=yildirim -e POSTGRES_DB=testdb -p 127.0.0.1:55432:5432 postgres:16-alpine
//! docker run -d --rm --name yildirim-test-mysql -e MYSQL_ROOT_PASSWORD=yildirim -e MYSQL_DATABASE=testdb -p 127.0.0.1:53306:3306 mysql:8.4
//! YILDIRIM_IT=1 cargo test db::tests
//! ```

use std::time::Duration;

use super::*;

fn run<F: std::future::Future>(f: F) -> F::Output {
    crate::runtime::handle().block_on(f)
}

fn it_enabled() -> bool {
    std::env::var_os("YILDIRIM_IT").is_some()
}

/// PostgreSQL'e bağlanan testler aynı anda koşarsa `pg_stat_activity` sayımları
/// birbirine karışır; bu kilitle sırayla çalışırlar.
static PG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn pg_lock() -> std::sync::MutexGuard<'static, ()> {
    PG_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn sqlite_end_to_end() {
    let dir = std::env::temp_dir().join(format!("yildirim-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = ConnectionConfig {
        driver: Driver::Sqlite,
        database: dir.join("test.db").to_string_lossy().into_owned(),
        ..Default::default()
    };
    run(async {
        let s = Session::connect(&cfg, None).await.unwrap();
        let results = s
            .execute(
                "CREATE TABLE kisi (id INTEGER PRIMARY KEY, ad TEXT NOT NULL, yas INT, foto BLOB);
                 CREATE INDEX kisi_ad ON kisi(ad);
                 INSERT INTO kisi (ad, yas, foto) VALUES ('Ayşe', 30, x'CAFE'), ('Mehmet', NULL, NULL);
                 SELECT * FROM kisi ORDER BY id;",
                100,
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 4);
        assert_eq!(results[2].affected, Some(2));
        let rows = &results[3];
        assert_eq!(rows.columns.len(), 4);
        assert_eq!(rows.rows[0][1].as_deref(), Some("Ayşe"));
        assert_eq!(rows.rows[0][3].as_deref(), Some("0xCAFE"));
        assert_eq!(rows.rows[1][2], None);

        let truncated = s.execute("SELECT * FROM kisi", 1).await.unwrap();
        assert!(truncated[0].truncated);

        let objects = s.list_objects("main").await.unwrap();
        assert!(
            objects
                .iter()
                .any(|o| o.name == "kisi" && o.kind == ObjectKind::Table)
        );
        let details = s.table_details("main", "kisi").await.unwrap();
        assert_eq!(details.primary_key(), vec!["id".to_string()]);
        assert!(details.indexes.iter().any(|i| i.name == "kisi_ad"));
        let ddl = s
            .object_ddl("main", "kisi", ObjectKind::Table)
            .await
            .unwrap();
        assert!(ddl.contains("CREATE TABLE kisi"));
        let cols = s.completion_columns(None).await.unwrap();
        assert!(cols.iter().any(|c| c.table == "kisi" && c.column == "yas"));

        let err = s
            .execute_in_transaction(&[
                "UPDATE kisi SET yas = 31 WHERE id = 1".into(),
                "UPDATE yok SET a = 1".into(),
            ])
            .await;
        assert!(err.is_err());
        let check = s.query("SELECT yas FROM kisi WHERE id = 1").await.unwrap();
        assert_eq!(
            check.rows[0][0].as_deref(),
            Some("30"),
            "işlem geri alınmalıydı"
        );
    });
    let _ = std::fs::remove_dir_all(dir);
}

fn pg_cfg() -> ConnectionConfig {
    ConnectionConfig {
        driver: Driver::Postgres,
        host: "127.0.0.1".into(),
        port: 55432,
        user: "postgres".into(),
        password: "yildirim".into(),
        database: "testdb".into(),
        ssl: SslMode::Prefer,
        ..Default::default()
    }
}

fn my_cfg() -> ConnectionConfig {
    ConnectionConfig {
        driver: Driver::MySql,
        host: "127.0.0.1".into(),
        port: 53306,
        user: "root".into(),
        password: "yildirim".into(),
        database: "testdb".into(),
        ssl: SslMode::Prefer,
        ..Default::default()
    }
}

#[test]
fn postgres_end_to_end() {
    if !it_enabled() {
        return;
    }
    let _pg = pg_lock();
    run(async {
        let version = test_connection(&pg_cfg()).await.unwrap();
        assert!(version.contains("PostgreSQL"), "{version}");
        let s = Session::connect(&pg_cfg(), None).await.unwrap();
        s.execute(
            "DROP SCHEMA IF EXISTS deneme CASCADE; CREATE SCHEMA deneme;
             CREATE TABLE deneme.urun (id serial PRIMARY KEY, ad text NOT NULL, fiyat numeric(10,2) DEFAULT 0,
               etiketler text[], veri jsonb, kimlik uuid, olusturma timestamptz DEFAULT now(), ham bytea);
             COMMENT ON TABLE deneme.urun IS 'Ürünler';
             CREATE INDEX urun_ad_idx ON deneme.urun (ad);
             CREATE VIEW deneme.pahali AS SELECT * FROM deneme.urun WHERE fiyat > 100;
             INSERT INTO deneme.urun (ad, fiyat, etiketler, veri, kimlik, ham)
               VALUES ('Çay', 42.50, '{a,b}', '{\"x\": 1}', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '\\xdeadbeef');",
            10,
        )
        .await
        .unwrap();
        let r = s
            .query("SELECT id, ad, fiyat, etiketler, veri, kimlik, ham FROM deneme.urun")
            .await
            .unwrap();
        assert_eq!(r.rows[0][1].as_deref(), Some("Çay"));
        assert_eq!(r.rows[0][2].as_deref(), Some("42.50"));
        assert_eq!(r.rows[0][3].as_deref(), Some("{a,b}"));
        assert_eq!(r.rows[0][6].as_deref(), Some("\\xdeadbeef"));
        assert_eq!(r.columns[2].type_name, "numeric");
        assert!(r.columns[2].is_numeric());

        let dbs = s.list_databases().await.unwrap();
        assert_eq!(dbs.first().map(String::as_str), Some("testdb"));
        let schemas = s.list_schemas().await.unwrap();
        assert!(schemas.contains(&"deneme".to_string()));
        let objects = s.list_objects("deneme").await.unwrap();
        assert!(
            objects
                .iter()
                .any(|o| o.name == "urun" && o.kind == ObjectKind::Table)
        );
        assert!(
            objects
                .iter()
                .any(|o| o.name == "pahali" && o.kind == ObjectKind::View)
        );
        let details = s.table_details("deneme", "urun").await.unwrap();
        assert_eq!(details.primary_key(), vec!["id".to_string()]);
        assert!(
            details
                .columns
                .iter()
                .any(|c| c.name == "fiyat" && c.data_type == "numeric(10,2)")
        );
        let ddl = s
            .object_ddl("deneme", "urun", ObjectKind::Table)
            .await
            .unwrap();
        assert!(
            ddl.contains("CREATE TABLE deneme.urun")
                && ddl.contains("urun_ad_idx")
                && ddl.contains("'Ürünler'"),
            "{ddl}"
        );
        let vddl = s
            .object_ddl("deneme", "pahali", ObjectKind::View)
            .await
            .unwrap();
        assert!(vddl.contains("CREATE OR REPLACE VIEW"));

        let err = s.execute("SELEC 1", 10).await.unwrap_err().to_string();
        assert!(
            err.contains("syntax error") || err.contains("sözdizimi"),
            "{err}"
        );

        // İptal: uzun süren sorguyu 300 ms sonra iptal et.
        let s = std::sync::Arc::new(s);
        let s2 = s.clone();
        let canceller = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            s2.cancel().await.unwrap();
        });
        let started = std::time::Instant::now();
        let res = s.execute("SELECT pg_sleep(10)", 10).await;
        canceller.await.unwrap();
        assert!(res.is_err() && started.elapsed() < Duration::from_secs(5));
        s.execute("DROP SCHEMA deneme CASCADE", 0).await.unwrap();
    });
}

#[test]
fn mysql_end_to_end() {
    if !it_enabled() {
        return;
    }
    run(async {
        let version = test_connection(&my_cfg()).await.unwrap();
        assert!(version.starts_with("MySQL"), "{version}");
        let s = Session::connect(&my_cfg(), None).await.unwrap();
        let results = s
            .execute(
                "DROP TABLE IF EXISTS urun;
                 CREATE TABLE urun (id INT AUTO_INCREMENT PRIMARY KEY, ad VARCHAR(50) NOT NULL COMMENT 'Ad',
                   fiyat DECIMAL(10,2), veri JSON, ham VARBINARY(8), olusturma DATETIME DEFAULT CURRENT_TIMESTAMP,
                   KEY urun_ad (ad));
                 INSERT INTO urun (ad, fiyat, veri, ham) VALUES ('Çay', 42.5, '{\"x\": 1}', x'DEADBEEF'), ('Su\\'lu', NULL, NULL, NULL);
                 SELECT id, ad, fiyat, veri, ham FROM urun ORDER BY id;",
                10,
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 4, "{results:?}");
        assert_eq!(results[2].affected, Some(2));
        let r = &results[3];
        assert_eq!(r.rows[0][1].as_deref(), Some("Çay"));
        assert_eq!(r.rows[0][2].as_deref(), Some("42.50"));
        assert_eq!(r.rows[0][4].as_deref(), Some("0xDEADBEEF"));
        assert_eq!(r.rows[1][1].as_deref(), Some("Su'lu"));
        assert_eq!(r.rows[1][2], None);

        let dbs = s.list_databases().await.unwrap();
        assert_eq!(dbs.first().map(String::as_str), Some("testdb"));
        let objects = s.list_objects("testdb").await.unwrap();
        assert!(objects.iter().any(|o| o.name == "urun"));
        let details = s.table_details("testdb", "urun").await.unwrap();
        assert_eq!(details.primary_key(), vec!["id".to_string()]);
        assert!(details.indexes.iter().any(|i| i.name == "urun_ad"));
        let ddl = s
            .object_ddl("testdb", "urun", ObjectKind::Table)
            .await
            .unwrap();
        assert!(ddl.contains("CREATE TABLE `urun`"), "{ddl}");
        let cols = s.completion_columns(Some("testdb")).await.unwrap();
        assert!(cols.iter().any(|c| c.column == "fiyat"));

        let lit = Driver::MySql.quote_literal("a\\'b");
        let echo = s.query(&format!("SELECT {lit}")).await.unwrap();
        assert_eq!(echo.rows[0][0].as_deref(), Some("a\\'b"));

        let s = std::sync::Arc::new(s);
        let s2 = s.clone();
        let canceller = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            s2.cancel().await.unwrap();
        });
        let started = std::time::Instant::now();
        let _ = s.execute("SELECT SLEEP(10)", 10).await;
        canceller.await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        // Oturum iptalden sonra kullanılabilir olmalı.
        let one = s.query("SELECT 1").await.unwrap();
        assert_eq!(one.rows[0][0].as_deref(), Some("1"));
        s.execute("DROP TABLE urun", 0).await.unwrap();
    });
}

#[test]
fn redis_end_to_end() {
    if !it_enabled() {
        return;
    }
    let cfg = ConnectionConfig {
        driver: Driver::Redis,
        host: "127.0.0.1".into(),
        port: 56379,
        database: "2".into(),
        ssl: SslMode::Disable,
        ..Default::default()
    };
    run(async {
        let version = test_connection(&cfg).await.unwrap();
        assert!(version.starts_with("Redis "), "{version}");
        let s = Session::connect(&cfg, Some("db3")).await.unwrap();
        let results = s
            .execute(
                "FLUSHDB\n# yorum satırı\nSET kullanici:1:ad \"Ayşe Yılmaz\"\nHSET kullanici:1 ad Ayşe yas 30\n\
                 RPUSH kuyruk a b c\nZADD skor 10 ali 20 veli\nSADD etiket x y\nGET kullanici:1:ad\nHGETALL kullanici:1\nGET yok",
                100,
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 9);
        assert_eq!(results[6].rows[0][0].as_deref(), Some("Ayşe Yılmaz"));
        assert_eq!(results[7].columns.len(), 2);
        assert!(
            results[7]
                .rows
                .iter()
                .any(|r| r[0].as_deref() == Some("yas") && r[1].as_deref() == Some("30"))
        );
        assert_eq!(results[8].rows[0][0], None);

        let dbs = s.list_databases().await.unwrap();
        assert!(dbs.len() >= 4 && dbs[3] == "db3");
        let keys = s.list_objects("db3").await.unwrap();
        assert!(
            keys.iter()
                .any(|k| k.name == "kuyruk" && k.detail == "list")
        );
        assert!(keys.iter().any(|k| k.name == "skor" && k.detail == "zset"));
        let Session::Redis(r) = &s else {
            unreachable!()
        };
        let (kind, ttl, value) = r.key_value("skor", 100).await.unwrap();
        assert_eq!((kind.as_str(), ttl), ("zset", -1));
        assert_eq!(value.rows[1][0].as_deref(), Some("veli"));
        assert_eq!(value.rows[1][1].as_deref(), Some("20"));
        let err = s.execute("HGET", 10).await.unwrap_err().to_string();
        assert!(err.contains("wrong number"), "{err}");
        s.execute("FLUSHDB", 0).await.unwrap();
    });
}

fn ms_cfg() -> ConnectionConfig {
    ConnectionConfig {
        driver: Driver::MsSql,
        host: "127.0.0.1".into(),
        port: 51433,
        user: "sa".into(),
        password: "Yildirim!2026".into(),
        database: "master".into(),
        ssl: SslMode::Prefer,
        ..Default::default()
    }
}

#[test]
fn mssql_end_to_end() {
    if !it_enabled() {
        return;
    }
    run(async {
        let version = test_connection(&ms_cfg()).await.unwrap();
        assert!(version.contains("SQL Server"), "{version}");
        let s = Session::connect(&ms_cfg(), None).await.unwrap();
        s.execute(
            "IF DB_ID('yildirim_test') IS NULL CREATE DATABASE yildirim_test",
            0,
        )
        .await
        .unwrap();
        let s = Session::connect(&ms_cfg(), Some("yildirim_test"))
            .await
            .unwrap();
        let script = "IF OBJECT_ID('satis.siparis') IS NOT NULL DROP TABLE satis.siparis\nGO\n\
             IF SCHEMA_ID('satis') IS NULL EXEC('CREATE SCHEMA satis')\nGO\n\
             CREATE TABLE satis.siparis (id INT IDENTITY PRIMARY KEY, musteri NVARCHAR(80) NOT NULL, tutar DECIMAL(10,2), \
             tarih DATETIME2 DEFAULT SYSDATETIME(), kod UNIQUEIDENTIFIER DEFAULT NEWID(), aktif BIT DEFAULT 1, ham VARBINARY(8))\nGO\n\
             CREATE INDEX ix_siparis_musteri ON satis.siparis (musteri)";
        for stmt in split::split_statements(script) {
            s.execute(&stmt.sql, 0)
                .await
                .unwrap_or_else(|e| panic!("{}: {e:#}", stmt.sql));
        }
        let ins = s
            .execute(&format!("INSERT INTO satis.siparis (musteri, tutar, ham) VALUES ({}, 42.50, 0xCAFE), (N'Mehmet', NULL, NULL)", Driver::MsSql.quote_literal("Ayşe Yılmaz")), 0)
            .await
            .unwrap();
        assert_eq!(ins[0].affected, Some(2));
        let r = s
            .query(
                "SELECT id, musteri, tutar, tarih, kod, aktif, ham FROM satis.siparis ORDER BY id",
            )
            .await
            .unwrap();
        assert_eq!(r.rows.len(), 2);
        assert_eq!(r.rows[0][1].as_deref(), Some("Ayşe Yılmaz"));
        assert_eq!(r.rows[0][2].as_deref(), Some("42.50"));
        assert_eq!(r.rows[0][5].as_deref(), Some("1"));
        assert_eq!(r.rows[0][6].as_deref(), Some("0xCAFE"));
        assert_eq!(r.rows[1][2], None);
        assert!(r.rows[0][3].as_deref().unwrap_or("").starts_with("20"));

        let dbs = s.list_databases().await.unwrap();
        assert_eq!(dbs.first().map(String::as_str), Some("yildirim_test"));
        let schemas = s.list_schemas().await.unwrap();
        assert!(
            schemas.contains(&"dbo".to_string()) && schemas.contains(&"satis".to_string()),
            "{schemas:?}"
        );
        let objects = s.list_objects("satis").await.unwrap();
        assert!(
            objects
                .iter()
                .any(|o| o.name == "siparis" && o.kind == ObjectKind::Table)
        );
        let details = s.table_details("satis", "siparis").await.unwrap();
        assert_eq!(details.primary_key(), vec!["id".to_string()]);
        assert!(
            details
                .columns
                .iter()
                .any(|c| c.name == "musteri" && c.data_type == "nvarchar(80)"),
            "{:?}",
            details.columns
        );
        assert!(
            details
                .indexes
                .iter()
                .any(|i| i.name == "ix_siparis_musteri")
        );
        let ddl = s
            .object_ddl("satis", "siparis", ObjectKind::Table)
            .await
            .unwrap();
        assert!(
            ddl.contains("CREATE TABLE [satis].[siparis]") && ddl.contains("PRIMARY KEY"),
            "{ddl}"
        );
        let cols = s.completion_columns(None).await.unwrap();
        assert!(
            cols.iter()
                .any(|c| c.table == "siparis" && c.column == "tutar")
        );

        // Sayfalama sözdizimi (tablo görünümünün kullandığı).
        let page = s.query("SELECT * FROM satis.siparis ORDER BY (SELECT NULL) OFFSET 1 ROWS FETCH NEXT 1 ROWS ONLY").await.unwrap();
        assert_eq!(page.rows.len(), 1);

        let n = s
            .execute_in_transaction(&[
                "UPDATE satis.siparis SET tutar = 1 WHERE id = 1".into(),
                "DELETE FROM satis.siparis WHERE id = 2".into(),
            ])
            .await
            .unwrap();
        assert_eq!(n, 2);
        let err = s.execute("SELEC 1", 0).await.unwrap_err().to_string();
        assert!(err.contains("Msg"), "{err}");
    });
}

#[test]
fn rabbitmq_end_to_end() {
    if !it_enabled() {
        return;
    }
    let cfg = ConnectionConfig {
        driver: Driver::RabbitMq,
        host: "127.0.0.1".into(),
        port: 55672,
        user: "guest".into(),
        password: "guest".into(),
        database: "/".into(),
        ssl: SslMode::Disable,
        ..Default::default()
    };
    run(async {
        let version = test_connection(&cfg).await.unwrap();
        assert!(version.starts_with("RabbitMQ 3"), "{version}");
        let s = Session::connect(&cfg, Some("/")).await.unwrap();
        let results = s
            .execute(
                "declare siparisler\npurge siparisler\npublish \"\" siparisler {\"id\": 1, \"musteri\": \"Ayşe\"}\npublish amq.direct yok merhaba\nqueues\nget siparisler 5",
                100,
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 6);
        assert_eq!(
            results[2].rows[0][0].as_deref(),
            Some("İleti yönlendirildi")
        );
        assert_eq!(
            results[3].rows[0][0].as_deref(),
            Some("İleti hiçbir kuyruğa yönlenmedi")
        );
        assert!(
            results[4]
                .rows
                .iter()
                .any(|r| r[0].as_deref() == Some("siparisler"))
        );
        assert_eq!(results[5].rows.len(), 1);
        assert!(
            results[5].rows[0][1]
                .as_deref()
                .unwrap_or("")
                .contains("Ayşe")
        );

        let vhosts = s.list_databases().await.unwrap();
        assert!(vhosts.contains(&"/".to_string()));
        let objects = s.list_objects("/").await.unwrap();
        assert!(
            objects
                .iter()
                .any(|o| o.name == "siparisler" && o.kind == ObjectKind::Queue)
        );
        assert!(
            objects
                .iter()
                .any(|o| o.name == "amq.topic" && o.kind == ObjectKind::Exchange)
        );
        let (_, info, peek) = s.inspect("siparisler", 50).await.unwrap();
        // Yönetim API sayaçları birkaç saniye gecikebilir; yalnızca biçimi doğrula.
        assert!(info.contains(" mesaj · ilk 1 gösteriliyor"), "{info}");
        assert_eq!(peek.rows.len(), 1, "göz atma mesajı kuyruktan düşürmemeli");
        let err = s.execute("bilinmeyen", 1).await.unwrap_err().to_string();
        assert!(err.contains("Bilinmeyen"));
        s.execute("delete siparisler", 0).await.unwrap();
    });
}

/// Canlı sunucu güvenliği: bağlantılar gerçekten kapanıyor mu, salt okunur sunucuda da zorlanıyor mu?
#[test]
fn lifecycle_and_read_only() {
    if !it_enabled() {
        return;
    }
    let _pg = pg_lock();
    run(async {
        let observer = Session::connect(&pg_cfg(), None).await.unwrap();
        // Yalnızca bu testte açılan oturumlar sayılır (önceki testlerden kalanlar karışmasın).
        let t0 = observer
            .query("SELECT clock_timestamp()::text")
            .await
            .unwrap()
            .rows[0][0]
            .clone()
            .unwrap();
        let count_sql = format!(
            "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'Yildirim' \
             AND pid <> pg_backend_pid() AND backend_start >= '{t0}'::timestamptz"
        );
        let count_pg = || async {
            let r = observer.query(&count_sql).await.unwrap();
            r.rows[0][0].clone().unwrap().parse::<i64>().unwrap()
        };
        let base = count_pg().await;

        let manager = DbManager::default();
        let mut ro = pg_cfg();
        ro.read_only = true;
        let s = manager.session(&ro, None, "meta").await.unwrap();
        let _data = manager.session(&ro, None, "data").await.unwrap();
        assert_eq!(count_pg().await, base + 2);
        let err = s
            .execute("CREATE TABLE yasak (id int)", 0)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("read-only"),
            "sunucu salt okunuru zorlamalı: {err}"
        );
        drop(s);
        drop(_data);

        // Boştaki oturumlar kapatılır ve sunucudan düşer.
        assert_eq!(manager.reap_idle(Duration::ZERO).await, 2);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            count_pg().await,
            base,
            "kapatılan oturumlar sunucuda kalmamalı"
        );

        // Konsol oturumu: kapatılırken çalışan sorgu iptal edilir.
        let console_cfg = pg_cfg();
        let console = manager
            .session(&console_cfg, None, "console:1")
            .await
            .unwrap();
        let running = tokio::spawn(async move { console.execute("SELECT pg_sleep(30)", 1).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = std::time::Instant::now();
        manager
            .close_matching(&console_cfg.id, Some("console:1"))
            .await;
        let res = running.await.unwrap();
        assert!(
            res.is_err() && started.elapsed() < Duration::from_secs(5),
            "çalışan sorgu iptal edilmeli"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(count_pg().await, base);

        // MySQL: salt okunur + düzgün kapatma (COM_QUIT).
        let mut my_ro = my_cfg();
        my_ro.read_only = true;
        let my = manager.session(&my_ro, None, "meta").await.unwrap();
        let err = my
            .execute("CREATE TABLE yasak (id int)", 0)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("READ ONLY") || err.contains("read only") || err.contains("1792"),
            "{err}"
        );
        let id: String = my.query("SELECT CONNECTION_ID()").await.unwrap().rows[0][0]
            .clone()
            .unwrap();
        drop(my);
        manager.close_all().await;
        let checker = Session::connect(&my_cfg(), None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let alive = checker
            .query(&format!(
                "SELECT COUNT(*) FROM information_schema.processlist WHERE id = {id}"
            ))
            .await
            .unwrap();
        assert_eq!(
            alive.rows[0][0].as_deref(),
            Some("0"),
            "MySQL bağlantısı kapanmalı"
        );
        assert_eq!(manager.open_count().await, 0);
    });
}

/// SSH tüneli ve uzak SQLite. `YILDIRIM_SSH_KEY=<test anahtarı>` ile; sshd 127.0.0.1:52222'de,
/// PostgreSQL yalnızca sshd'nin iç ağında (`yildirim-test-pg:5432`) olmalı.
#[test]
fn ssh_tunnel_and_remote_sqlite() {
    let Ok(key) = std::env::var("YILDIRIM_SSH_KEY") else {
        return;
    };
    let _pg = pg_lock();
    let ssh = ssh::SshConfig {
        host: "127.0.0.1".into(),
        port: 52222,
        user: "root".into(),
        key_path: key,
        sqlite_command: String::new(),
    };
    run(async {
        // PostgreSQL: dışarıdan erişilemeyen sunucuya tünelle bağlan.
        let cfg = ConnectionConfig {
            driver: Driver::Postgres,
            host: "yildirim-test-pg".into(),
            port: 5432,
            user: "postgres".into(),
            password: "gizli".into(),
            database: "canli".into(),
            ssl: SslMode::Disable,
            environment: Environment::Prod,
            read_only: true,
            ssh: Some(ssh.clone()),
            ..Default::default()
        };
        let version = test_connection(&cfg).await.unwrap();
        assert!(version.contains("PostgreSQL"), "{version}");
        let manager = DbManager::default();
        let s = manager.session(&cfg, None, "meta").await.unwrap();
        let r = s.query("SELECT current_database()").await.unwrap();
        assert_eq!(r.rows[0][0].as_deref(), Some("canli"));
        let err = s
            .execute("CREATE TABLE x (id int)", 0)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("read-only"), "{err}");
        let dbs = s.list_databases().await.unwrap();
        assert!(dbs.contains(&"canli".to_string()));
        drop(s);
        manager.close_all().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let ps = std::process::Command::new("ps")
            .args(["-axo", "comm=,args="])
            .output()
            .unwrap();
        let leftover = String::from_utf8_lossy(&ps.stdout)
            .lines()
            .filter(|l| {
                l.split_whitespace()
                    .next()
                    .is_some_and(|c| c.ends_with("ssh"))
                    && l.contains("-L 127.0.0.1:")
            })
            .count();
        assert_eq!(leftover, 0, "tünel süreci kapanmalı");

        // Uzak SQLite: sunucudaki dosyayı salt okunur oku.
        let lite = ConnectionConfig {
            driver: Driver::Sqlite,
            database: "/opt/app/veri.db".into(),
            environment: Environment::Prod,
            ssh: Some(ssh.clone()),
            ..Default::default()
        };
        let s = Session::connect(&lite, None).await.unwrap();
        let rows = s
            .query("SELECT id, ad FROM kullanici ORDER BY id")
            .await
            .unwrap();
        assert_eq!(
            rows.columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["id", "ad"]
        );
        assert_eq!(rows.rows[0][1].as_deref(), Some("Ayşe"));
        let objects = s.list_objects("main").await.unwrap();
        assert!(objects.iter().any(|o| o.name == "kullanici"));
        let details = s.table_details("main", "kullanici").await.unwrap();
        assert_eq!(details.primary_key(), vec!["id".to_string()]);
        let err = s
            .execute("DELETE FROM kullanici", 0)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("readonly")
                || err.contains("read-only")
                || err.contains("attempt to write"),
            "{err}"
        );

        // Erişilemeyen sunucu anlaşılır bir hata vermeli.
        let mut bad = cfg.clone();
        bad.ssh = Some(ssh::SshConfig {
            port: 52999,
            ..ssh.clone()
        });
        let err = Session::connect(&bad, None)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("SSH tüneli açılamadı"), "{err}");
    });
}
