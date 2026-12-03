//! Şema keşfi: veritabanları, şemalar, tablolar, sütunlar, indeksler, DDL.
//!
//! Tüm sorgular metin döndürür; sürücüye özgü katalog sorgularıyla aynı yapıya çevrilir.

use anyhow::Result;

use super::{Driver, Session};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectKind {
    Table,
    View,
    MaterializedView,
    Routine,
    /// Redis anahtarı (`detail` = tür).
    Key,
    /// RabbitMQ kuyruğu (`detail` = mesaj sayısı).
    Queue,
    /// RabbitMQ exchange'i (`detail` = tür).
    Exchange,
}

impl ObjectKind {
    pub fn group_label(self) -> &'static str {
        match self {
            ObjectKind::Table => "tablolar",
            ObjectKind::View => "görünümler",
            ObjectKind::MaterializedView => "materyalize görünümler",
            ObjectKind::Routine => "rutinler",
            ObjectKind::Key => "anahtarlar",
            ObjectKind::Queue => "kuyruklar",
            ObjectKind::Exchange => "exchange'ler",
        }
    }

    pub fn is_relation(self) -> bool {
        !matches!(
            self,
            ObjectKind::Routine | ObjectKind::Key | ObjectKind::Queue | ObjectKind::Exchange
        )
    }
}

#[derive(Clone, Debug)]
pub struct DbObject {
    pub name: String,
    pub kind: ObjectKind,
    /// Rutinler için imza / tür bilgisi.
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub primary_key: bool,
    pub comment: Option<String>,
}

#[derive(Clone, Debug)]
pub struct IndexInfo {
    pub name: String,
    pub definition: String,
    pub unique: bool,
}

#[derive(Clone, Debug)]
pub struct ForeignKeyInfo {
    pub name: String,
    pub definition: String,
}

#[derive(Clone, Debug, Default)]
pub struct TableDetails {
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub foreign_keys: Vec<ForeignKeyInfo>,
}

impl TableDetails {
    pub fn primary_key(&self) -> Vec<String> {
        self.columns
            .iter()
            .filter(|c| c.primary_key)
            .map(|c| c.name.clone())
            .collect()
    }
}

/// Otomatik tamamlama için düz sütun listesi.
#[derive(Clone, Debug)]
pub struct SchemaColumn {
    pub schema: String,
    pub table: String,
    pub column: String,
    pub data_type: String,
}

fn cell(row: &[Option<String>], ix: usize) -> String {
    row.get(ix).cloned().flatten().unwrap_or_default()
}

fn opt_cell(row: &[Option<String>], ix: usize) -> Option<String> {
    row.get(ix).cloned().flatten()
}

fn truthy(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "t" | "true" | "1" | "yes" | "y" | "pri"
    )
}

impl Session {
    pub async fn list_databases(&self) -> Result<Vec<String>> {
        let sql = match self.driver() {
            Driver::Postgres => {
                "SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn \
                 ORDER BY datname = current_database() DESC, datname"
            }
            Driver::MySql => {
                "SELECT schema_name FROM information_schema.schemata ORDER BY schema_name = DATABASE() DESC, schema_name"
            }
            Driver::Sqlite => "SELECT name FROM pragma_database_list ORDER BY seq",
            Driver::Redis => {
                let Session::Redis(r) = self else {
                    unreachable!()
                };
                return Ok(r
                    .databases()
                    .await?
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect());
            }
            Driver::RabbitMq => {
                let Session::RabbitMq(r) = self else {
                    unreachable!()
                };
                return r.vhosts().await;
            }
            Driver::MsSql => {
                "SELECT name FROM sys.databases WHERE state = 0 AND HAS_DBACCESS(name) = 1 \
                 ORDER BY CASE WHEN name = DB_NAME() THEN 0 ELSE 1 END, database_id"
            }
        };
        Ok(self
            .query(sql)
            .await?
            .rows
            .iter()
            .map(|r| cell(r, 0))
            .collect())
    }

    /// Yalnızca PostgreSQL: bağlı veritabanındaki şemalar.
    pub async fn list_schemas(&self) -> Result<Vec<String>> {
        let sql = if self.driver() == Driver::MsSql {
            "SELECT name FROM sys.schemas WHERE schema_id < 16384 AND name NOT IN ('sys', 'INFORMATION_SCHEMA', 'guest') \
             ORDER BY CASE WHEN name = 'dbo' THEN 0 ELSE 1 END, name"
        } else {
            "SELECT nspname FROM pg_namespace \
             WHERE nspname <> 'information_schema' AND nspname NOT LIKE 'pg\\_%' \
             ORDER BY nspname = 'public' DESC, nspname"
        };
        Ok(self
            .query(sql)
            .await?
            .rows
            .iter()
            .map(|r| cell(r, 0))
            .collect())
    }

    /// `schema`: PostgreSQL'de şema, MySQL'de veritabanı, SQLite'ta ekli veritabanı adı.
    pub async fn list_objects(&self, schema: &str) -> Result<Vec<DbObject>> {
        let d = self.driver();
        let lit = d.quote_literal(schema);
        let mut objects = Vec::new();
        match d {
            Driver::Redis => {
                let Session::Redis(r) = self else {
                    unreachable!()
                };
                for (key, kind) in r.scan_keys("*", 5000).await? {
                    objects.push(DbObject {
                        name: key,
                        kind: ObjectKind::Key,
                        detail: kind,
                    });
                }
            }
            Driver::RabbitMq => {
                let Session::RabbitMq(r) = self else {
                    unreachable!()
                };
                for (name, count) in r.queues().await? {
                    objects.push(DbObject {
                        name,
                        kind: ObjectKind::Queue,
                        detail: format!("{count} mesaj"),
                    });
                }
                for (name, kind) in r.exchanges().await? {
                    objects.push(DbObject {
                        name,
                        kind: ObjectKind::Exchange,
                        detail: kind,
                    });
                }
            }
            Driver::MsSql => {
                let sql = format!(
                    "SELECT o.name, RTRIM(o.type) FROM sys.objects o \
                     WHERE o.schema_id = SCHEMA_ID({lit}) AND o.type IN ('U','V','P','FN','IF','TF') \
                     AND o.is_ms_shipped = 0 ORDER BY o.name"
                );
                for r in self.query(&sql).await?.rows {
                    let (kind, detail) = match cell(&r, 1).as_str() {
                        "U" => (ObjectKind::Table, String::new()),
                        "V" => (ObjectKind::View, String::new()),
                        "P" => (ObjectKind::Routine, "procedure".to_string()),
                        _ => (ObjectKind::Routine, "function".to_string()),
                    };
                    objects.push(DbObject {
                        name: cell(&r, 0),
                        kind,
                        detail,
                    });
                }
            }
            Driver::Postgres => {
                let sql = format!(
                    "SELECT c.relname, c.relkind::text FROM pg_class c \
                     JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = {lit} AND c.relkind IN ('r','p','v','m','f') ORDER BY c.relname"
                );
                for r in self.query(&sql).await?.rows {
                    let kind = match cell(&r, 1).as_str() {
                        "v" => ObjectKind::View,
                        "m" => ObjectKind::MaterializedView,
                        _ => ObjectKind::Table,
                    };
                    objects.push(DbObject {
                        name: cell(&r, 0),
                        kind,
                        detail: String::new(),
                    });
                }
                let sql = format!(
                    "SELECT p.proname, pg_get_function_identity_arguments(p.oid), \
                     CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END \
                     FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                     WHERE n.nspname = {lit} AND p.prokind IN ('f','p') ORDER BY 1, 2"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        objects.push(DbObject {
                            name: cell(&r, 0),
                            kind: ObjectKind::Routine,
                            detail: format!("({})", cell(&r, 1)),
                        });
                    }
                }
            }
            Driver::MySql => {
                let sql = format!(
                    "SELECT table_name, table_type FROM information_schema.tables \
                     WHERE table_schema = {lit} ORDER BY table_name"
                );
                for r in self.query(&sql).await?.rows {
                    let kind = if cell(&r, 1).contains("VIEW") {
                        ObjectKind::View
                    } else {
                        ObjectKind::Table
                    };
                    objects.push(DbObject {
                        name: cell(&r, 0),
                        kind,
                        detail: String::new(),
                    });
                }
                let sql = format!(
                    "SELECT routine_name, LOWER(routine_type) FROM information_schema.routines \
                     WHERE routine_schema = {lit} ORDER BY routine_name"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        objects.push(DbObject {
                            name: cell(&r, 0),
                            kind: ObjectKind::Routine,
                            detail: cell(&r, 1),
                        });
                    }
                }
            }
            Driver::Sqlite => {
                let master = sqlite_master(schema);
                let sql = format!(
                    "SELECT name, type FROM {master} WHERE type IN ('table','view') \
                     AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name"
                );
                for r in self.query(&sql).await?.rows {
                    let kind = if cell(&r, 1) == "view" {
                        ObjectKind::View
                    } else {
                        ObjectKind::Table
                    };
                    objects.push(DbObject {
                        name: cell(&r, 0),
                        kind,
                        detail: String::new(),
                    });
                }
            }
        }
        Ok(objects)
    }

    pub async fn table_details(&self, schema: &str, table: &str) -> Result<TableDetails> {
        let d = self.driver();
        let mut details = TableDetails::default();
        match d {
            Driver::Redis | Driver::RabbitMq => {}
            Driver::MsSql => {
                let obj = d.quote_literal(&format!(
                    "{}.{}",
                    d.quote_ident(schema),
                    d.quote_ident(table)
                ));
                let sql = format!(
                    "SELECT c.name, TYPE_NAME(c.user_type_id) + CASE \
                       WHEN TYPE_NAME(c.user_type_id) IN ('varchar','char','varbinary','binary') \
                         THEN '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length AS varchar(10)) END + ')' \
                       WHEN TYPE_NAME(c.user_type_id) IN ('nvarchar','nchar') \
                         THEN '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length / 2 AS varchar(10)) END + ')' \
                       WHEN TYPE_NAME(c.user_type_id) IN ('decimal','numeric') \
                         THEN '(' + CAST(c.precision AS varchar(5)) + ',' + CAST(c.scale AS varchar(5)) + ')' \
                       ELSE '' END + CASE WHEN c.is_identity = 1 THEN ' IDENTITY' ELSE '' END, \
                     CASE WHEN c.is_nullable = 1 THEN 'YES' ELSE 'NO' END, \
                     OBJECT_DEFINITION(c.default_object_id), \
                     CASE WHEN EXISTS (SELECT 1 FROM sys.index_columns ic JOIN sys.indexes i \
                        ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
                        WHERE i.is_primary_key = 1 AND ic.object_id = c.object_id AND ic.column_id = c.column_id) \
                       THEN 'PRI' ELSE '' END, \
                     CAST(ep.value AS nvarchar(4000)) \
                     FROM sys.columns c LEFT JOIN sys.extended_properties ep \
                       ON ep.major_id = c.object_id AND ep.minor_id = c.column_id AND ep.name = 'MS_Description' \
                     WHERE c.object_id = OBJECT_ID({obj}) ORDER BY c.column_id"
                );
                for r in self.query(&sql).await?.rows {
                    details.columns.push(ColumnInfo {
                        name: cell(&r, 0),
                        data_type: cell(&r, 1),
                        nullable: truthy(&cell(&r, 2)),
                        default: opt_cell(&r, 3),
                        primary_key: cell(&r, 4) == "PRI",
                        comment: opt_cell(&r, 5),
                    });
                }
                let sql = format!(
                    "SELECT i.name, CAST(i.is_unique AS int), STRING_AGG(c.name, ', ') WITHIN GROUP (ORDER BY ic.key_ordinal) \
                     FROM sys.indexes i JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                     JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                     WHERE i.object_id = OBJECT_ID({obj}) AND i.name IS NOT NULL AND ic.is_included_column = 0 \
                     GROUP BY i.name, i.is_unique, i.is_primary_key ORDER BY i.is_primary_key DESC, i.name"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        details.indexes.push(IndexInfo {
                            name: cell(&r, 0),
                            definition: format!("({})", cell(&r, 2)),
                            unique: cell(&r, 1) == "1",
                        });
                    }
                }
                let sql = format!(
                    "SELECT fk.name, STRING_AGG(pc.name, ', '), \
                     OBJECT_SCHEMA_NAME(fk.referenced_object_id) + '.' + OBJECT_NAME(fk.referenced_object_id), \
                     STRING_AGG(rc.name, ', ') FROM sys.foreign_keys fk \
                     JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id \
                     JOIN sys.columns pc ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id \
                     JOIN sys.columns rc ON rc.object_id = fkc.referenced_object_id AND rc.column_id = fkc.referenced_column_id \
                     WHERE fk.parent_object_id = OBJECT_ID({obj}) GROUP BY fk.name, fk.referenced_object_id ORDER BY fk.name"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        details.foreign_keys.push(ForeignKeyInfo {
                            name: cell(&r, 0),
                            definition: format!(
                                "({}) → {}({})",
                                cell(&r, 1),
                                cell(&r, 2),
                                cell(&r, 3)
                            ),
                        });
                    }
                }
            }
            Driver::Postgres => {
                let rel = pg_regclass(schema, table);
                let sql = format!(
                    "SELECT a.attname, format_type(a.atttypid, a.atttypmod), (NOT a.attnotnull)::text, \
                     pg_get_expr(d.adbin, d.adrelid), \
                     COALESCE((SELECT true FROM pg_index i WHERE i.indrelid = a.attrelid AND i.indisprimary \
                               AND a.attnum = ANY(i.indkey)), false)::text, \
                     col_description(a.attrelid, a.attnum) \
                     FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                     WHERE a.attrelid = {rel} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
                );
                for r in self.query(&sql).await?.rows {
                    details.columns.push(ColumnInfo {
                        name: cell(&r, 0),
                        data_type: cell(&r, 1),
                        nullable: truthy(&cell(&r, 2)),
                        default: opt_cell(&r, 3),
                        primary_key: truthy(&cell(&r, 4)),
                        comment: opt_cell(&r, 5),
                    });
                }
                let sql = format!(
                    "SELECT i.relname, pg_get_indexdef(ix.indexrelid), ix.indisunique::text \
                     FROM pg_index ix JOIN pg_class i ON i.oid = ix.indexrelid \
                     WHERE ix.indrelid = {rel} ORDER BY ix.indisprimary DESC, i.relname"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        details.indexes.push(IndexInfo {
                            name: cell(&r, 0),
                            definition: cell(&r, 1),
                            unique: truthy(&cell(&r, 2)),
                        });
                    }
                }
                let sql = format!(
                    "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint \
                     WHERE conrelid = {rel} AND contype = 'f' ORDER BY conname"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        details.foreign_keys.push(ForeignKeyInfo {
                            name: cell(&r, 0),
                            definition: cell(&r, 1),
                        });
                    }
                }
            }
            Driver::MySql => {
                let s = d.quote_literal(schema);
                let t = d.quote_literal(table);
                let sql = format!(
                    "SELECT column_name, column_type, is_nullable, column_default, column_key, column_comment \
                     FROM information_schema.columns WHERE table_schema = {s} AND table_name = {t} \
                     ORDER BY ordinal_position"
                );
                for r in self.query(&sql).await?.rows {
                    details.columns.push(ColumnInfo {
                        name: cell(&r, 0),
                        data_type: cell(&r, 1),
                        nullable: truthy(&cell(&r, 2)),
                        default: opt_cell(&r, 3),
                        primary_key: cell(&r, 4) == "PRI",
                        comment: opt_cell(&r, 5).filter(|c| !c.is_empty()),
                    });
                }
                let sql = format!(
                    "SELECT index_name, GROUP_CONCAT(column_name ORDER BY seq_in_index SEPARATOR ', '), \
                     MIN(non_unique) FROM information_schema.statistics \
                     WHERE table_schema = {s} AND table_name = {t} GROUP BY index_name \
                     ORDER BY index_name = 'PRIMARY' DESC, index_name"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        details.indexes.push(IndexInfo {
                            name: cell(&r, 0),
                            definition: format!("({})", cell(&r, 1)),
                            unique: cell(&r, 2) == "0",
                        });
                    }
                }
                let sql = format!(
                    "SELECT constraint_name, GROUP_CONCAT(column_name ORDER BY ordinal_position SEPARATOR ', '), \
                     referenced_table_name, \
                     GROUP_CONCAT(referenced_column_name ORDER BY ordinal_position SEPARATOR ', ') \
                     FROM information_schema.key_column_usage \
                     WHERE table_schema = {s} AND table_name = {t} AND referenced_table_name IS NOT NULL \
                     GROUP BY constraint_name, referenced_table_name ORDER BY constraint_name"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        details.foreign_keys.push(ForeignKeyInfo {
                            name: cell(&r, 0),
                            definition: format!(
                                "({}) → {}({})",
                                cell(&r, 1),
                                cell(&r, 2),
                                cell(&r, 3)
                            ),
                        });
                    }
                }
            }
            Driver::Sqlite => {
                let t = d.quote_literal(table);
                let s = d.quote_literal(schema);
                let sql = format!(
                    "SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info({t}, {s}) ORDER BY cid"
                );
                for r in self.query(&sql).await?.rows {
                    details.columns.push(ColumnInfo {
                        name: cell(&r, 0),
                        data_type: cell(&r, 1),
                        nullable: cell(&r, 2) == "0",
                        default: opt_cell(&r, 3),
                        primary_key: cell(&r, 4) != "0",
                        comment: None,
                    });
                }
                let sql = format!(
                    "SELECT il.name, il.\"unique\", group_concat(ii.name, ', ') \
                     FROM pragma_index_list({t}, {s}) il, pragma_index_info(il.name, {s}) ii \
                     GROUP BY il.name ORDER BY il.name"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        details.indexes.push(IndexInfo {
                            name: cell(&r, 0),
                            definition: format!("({})", cell(&r, 2)),
                            unique: cell(&r, 1) == "1",
                        });
                    }
                }
                let sql = format!(
                    "SELECT id, \"table\", group_concat(\"from\", ', '), group_concat(\"to\", ', ') \
                     FROM pragma_foreign_key_list({t}, {s}) GROUP BY id, \"table\" ORDER BY id"
                );
                if let Ok(res) = self.query(&sql).await {
                    for r in res.rows {
                        details.foreign_keys.push(ForeignKeyInfo {
                            name: format!("fk_{}", cell(&r, 0)),
                            definition: format!(
                                "({}) → {}({})",
                                cell(&r, 2),
                                cell(&r, 1),
                                cell(&r, 3)
                            ),
                        });
                    }
                }
            }
        }
        Ok(details)
    }

    /// Nesnenin `CREATE` ifadesini (DDL) üretir.
    pub async fn object_ddl(&self, schema: &str, name: &str, kind: ObjectKind) -> Result<String> {
        let d = self.driver();
        match d {
            Driver::Redis | Driver::RabbitMq => Ok(String::new()),
            Driver::MsSql => {
                if kind == ObjectKind::Table {
                    return self.mssql_table_ddl(schema, name).await;
                }
                let obj = d.quote_literal(&format!(
                    "{}.{}",
                    d.quote_ident(schema),
                    d.quote_ident(name)
                ));
                let res = self
                    .query(&format!("SELECT OBJECT_DEFINITION(OBJECT_ID({obj}))"))
                    .await?;
                Ok(res.rows.first().map(|r| cell(r, 0)).unwrap_or_default())
            }
            Driver::Postgres => match kind {
                ObjectKind::View | ObjectKind::MaterializedView => {
                    let rel = pg_regclass(schema, name);
                    let res = self
                        .query(&format!("SELECT pg_get_viewdef({rel}, true)"))
                        .await?;
                    let body = res.rows.first().map(|r| cell(r, 0)).unwrap_or_default();
                    let head = if kind == ObjectKind::View {
                        "CREATE OR REPLACE VIEW"
                    } else {
                        "CREATE MATERIALIZED VIEW"
                    };
                    Ok(format!(
                        "{head} {} AS\n{}",
                        d.qualified(Some(schema), name),
                        body.trim_end()
                    ))
                }
                ObjectKind::Routine => {
                    let sql = format!(
                        "SELECT pg_get_functiondef(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                         WHERE n.nspname = {} AND p.proname = {}",
                        d.quote_literal(schema),
                        d.quote_literal(name)
                    );
                    let res = self.query(&sql).await?;
                    Ok(res
                        .rows
                        .iter()
                        .map(|r| cell(r, 0))
                        .collect::<Vec<_>>()
                        .join(";\n\n"))
                }
                _ => self.pg_table_ddl(schema, name).await,
            },
            Driver::MySql => {
                let what = match kind {
                    ObjectKind::View | ObjectKind::MaterializedView => "VIEW",
                    ObjectKind::Routine => {
                        let res = self
                            .query(&format!(
                                "SELECT routine_type FROM information_schema.routines WHERE routine_schema = {} AND routine_name = {}",
                                d.quote_literal(schema),
                                d.quote_literal(name)
                            ))
                            .await?;
                        if res.rows.first().map(|r| cell(r, 0)).unwrap_or_default() == "PROCEDURE" {
                            "PROCEDURE"
                        } else {
                            "FUNCTION"
                        }
                    }
                    _ => "TABLE",
                };
                let res = self
                    .query(&format!(
                        "SHOW CREATE {what} {}",
                        d.qualified(Some(schema), name)
                    ))
                    .await?;
                let ix = if what == "PROCEDURE" || what == "FUNCTION" {
                    2
                } else {
                    1
                };
                Ok(res.rows.first().map(|r| cell(r, ix)).unwrap_or_default() + ";")
            }
            Driver::Sqlite => {
                let master = sqlite_master(schema);
                let sql = format!(
                    "SELECT sql FROM {master} WHERE (name = {n} OR tbl_name = {n}) AND sql IS NOT NULL \
                     ORDER BY type = 'table' DESC, type = 'view' DESC, name",
                    n = d.quote_literal(name)
                );
                let res = self.query(&sql).await?;
                Ok(res
                    .rows
                    .iter()
                    .map(|r| cell(r, 0) + ";")
                    .collect::<Vec<_>>()
                    .join("\n\n"))
            }
        }
    }

    async fn mssql_table_ddl(&self, schema: &str, table: &str) -> Result<String> {
        let d = Driver::MsSql;
        let details = self.table_details(schema, table).await?;
        let mut lines: Vec<String> = details
            .columns
            .iter()
            .map(|c| {
                let mut line = format!("    {} {}", d.quote_ident(&c.name), c.data_type);
                line.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
                if let Some(def) = &c.default {
                    line.push_str(&format!(" DEFAULT {def}"));
                }
                line
            })
            .collect();
        let pk = details.primary_key();
        if !pk.is_empty() {
            let pk_name = details
                .indexes
                .first()
                .map(|i| i.name.clone())
                .unwrap_or_else(|| format!("PK_{table}"));
            let cols: Vec<String> = pk.iter().map(|c| d.quote_ident(c)).collect();
            lines.push(format!(
                "    CONSTRAINT {} PRIMARY KEY ({})",
                d.quote_ident(&pk_name),
                cols.join(", ")
            ));
        }
        let full = format!("{}.{}", d.quote_ident(schema), d.quote_ident(table));
        let mut out = format!("CREATE TABLE {full} (\n{}\n);\nGO\n", lines.join(",\n"));
        for idx in details
            .indexes
            .iter()
            .skip(if pk.is_empty() { 0 } else { 1 })
        {
            out.push_str(&format!(
                "\nCREATE {}INDEX {} ON {full} {};\nGO\n",
                if idx.unique { "UNIQUE " } else { "" },
                d.quote_ident(&idx.name),
                idx.definition
            ));
        }
        Ok(out)
    }

    async fn pg_table_ddl(&self, schema: &str, table: &str) -> Result<String> {
        let d = Driver::Postgres;
        let rel = pg_regclass(schema, table);
        let details = self.table_details(schema, table).await?;
        let mut lines: Vec<String> = details
            .columns
            .iter()
            .map(|c| {
                let mut line = format!("    {} {}", d.ident(&c.name), c.data_type);
                if let Some(def) = &c.default {
                    line.push_str(&format!(" DEFAULT {def}"));
                }
                if !c.nullable {
                    line.push_str(" NOT NULL");
                }
                line
            })
            .collect();
        let constraints = self
            .query(&format!(
                "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = {rel} \
                 ORDER BY CASE contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'f' THEN 2 ELSE 3 END, conname"
            ))
            .await?;
        for r in &constraints.rows {
            lines.push(format!(
                "    CONSTRAINT {} {}",
                d.ident(&cell(r, 0)),
                cell(r, 1)
            ));
        }
        let mut out = format!(
            "CREATE TABLE {} (\n{}\n);\n",
            d.qualified(Some(schema), table),
            lines.join(",\n")
        );
        let constraint_names: Vec<String> = constraints.rows.iter().map(|r| cell(r, 0)).collect();
        for idx in &details.indexes {
            if !constraint_names.contains(&idx.name) {
                out.push_str(&format!("\n{};", idx.definition));
            }
        }
        let comment = self
            .query(&format!("SELECT obj_description({rel}, 'pg_class')"))
            .await
            .ok()
            .and_then(|r| r.rows.first().and_then(|row| opt_cell(row, 0)));
        if let Some(comment) = comment {
            out.push_str(&format!(
                "\n\nCOMMENT ON TABLE {} IS {};",
                d.qualified(Some(schema), table),
                d.quote_literal(&comment)
            ));
        }
        for c in &details.columns {
            if let Some(comment) = &c.comment {
                out.push_str(&format!(
                    "\nCOMMENT ON COLUMN {}.{} IS {};",
                    d.qualified(Some(schema), table),
                    d.ident(&c.name),
                    d.quote_literal(comment)
                ));
            }
        }
        Ok(out)
    }

    /// Otomatik tamamlama için tüm tablo/sütun adları.
    pub async fn completion_columns(
        &self,
        schema_or_db: Option<&str>,
    ) -> Result<Vec<SchemaColumn>> {
        let d = self.driver();
        let sql = match d {
            Driver::Redis | Driver::RabbitMq => return Ok(Vec::new()),
            Driver::MsSql => "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, DATA_TYPE FROM INFORMATION_SCHEMA.COLUMNS \
                 ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION"
                .to_string(),
            Driver::Postgres => "SELECT table_schema, table_name, column_name, data_type \
                 FROM information_schema.columns \
                 WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
                 ORDER BY table_schema, table_name, ordinal_position"
                .to_string(),
            Driver::MySql => {
                let filter = match schema_or_db {
                    Some(db) if !db.is_empty() => d.quote_literal(db),
                    _ => "DATABASE()".into(),
                };
                format!(
                    "SELECT table_schema, table_name, column_name, data_type FROM information_schema.columns \
                     WHERE table_schema = {filter} ORDER BY table_name, ordinal_position"
                )
            }
            Driver::Sqlite => "SELECT 'main', m.name, p.name, p.type FROM sqlite_master m \
                 JOIN pragma_table_info(m.name) p WHERE m.type IN ('table', 'view') \
                 AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY m.name, p.cid"
                .to_string(),
        };
        Ok(self
            .query(&sql)
            .await?
            .rows
            .iter()
            .map(|r| SchemaColumn {
                schema: cell(r, 0),
                table: cell(r, 1),
                column: cell(r, 2),
                data_type: cell(r, 3),
            })
            .collect())
    }
}

fn pg_regclass(schema: &str, table: &str) -> String {
    let d = Driver::Postgres;
    format!(
        "(quote_ident({}) || '.' || quote_ident({}))::regclass",
        d.quote_literal(schema),
        d.quote_literal(table)
    )
}

fn sqlite_master(schema: &str) -> String {
    if schema.is_empty() || schema == "main" {
        "sqlite_master".into()
    } else {
        format!("{}.sqlite_master", Driver::Sqlite.quote_ident(schema))
    }
}
