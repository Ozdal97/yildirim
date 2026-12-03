//! Kalıcı ayarlar: bağlantılar, son projeler, sorgu geçmişi.
//!
//! Dosyalar `~/Library/Application Support/Yildirim` (macOS) veya
//! `%APPDATA%\Yildirim` (Windows) altında JSON olarak tutulur.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::db::ConnectionConfig;

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("YILDIRIM_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Yildirim")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub connections: Vec<ConnectionConfig>,
    pub recent_projects: Vec<PathBuf>,
    /// Bir sorgu sonucunda en fazla kaç satır getirileceği.
    pub max_rows: usize,
    /// Tablo görünümünde sayfa başına satır.
    pub page_size: usize,
    pub font_size: f32,
    pub dark_theme: bool,
    /// `projeler/*.json` dosyalarından gelen projeler (kaydedilmez).
    #[serde(skip)]
    pub projects: Vec<Project>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            connections: Vec::new(),
            recent_projects: Vec::new(),
            max_rows: 1000,
            page_size: 500,
            font_size: 13.0,
            dark_theme: true,
            projects: Vec::new(),
        }
    }
}

/// Bir projenin kodu ve veritabanları (`projeler/<ad>.json`).
///
/// ```json
/// {
///   "name": "Mağaza",
///   "path": "/Users/ben/kod/magaza",
///   "connections": [
///     { "name": "Mağaza yerel", "environment": "local", "driver": "Postgres",
///       "host": "localhost", "port": 5432, "user": "postgres", "password": "…", "database": "magaza" },
///     { "name": "Mağaza canlı", "environment": "prod", "driver": "MySql", "host": "…", "port": 3306,
///       "user": "…", "password": "…", "database": "magaza", "ssl": "Require" }
///   ]
/// }
/// ```
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectFile {
    pub name: String,
    pub path: Option<PathBuf>,
    pub connections: Vec<ConnectionConfig>,
}

#[derive(Clone, Debug)]
pub struct Project {
    pub name: String,
    pub path: Option<PathBuf>,
}

pub fn projects_dir() -> PathBuf {
    config_dir().join("projeler")
}

impl AppConfig {
    fn path() -> PathBuf {
        config_dir().join("config.json")
    }

    /// `projeler/*.json` dosyalarını okur; bağlantıları ve projeleri ayarlara ekler.
    /// Kullanıcının düzenleyip kaydettiği (aynı kimlikli) bağlantılar korunur.
    pub fn merge_project_files(&mut self) {
        self.connections.retain(|c| c.imported_from.is_none());
        self.projects.clear();
        let Ok(entries) = std::fs::read_dir(projects_dir()) else {
            return;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        for file in files {
            let parsed = std::fs::read_to_string(&file)
                .map_err(|e| e.to_string())
                .and_then(|t| serde_json::from_str::<ProjectFile>(&t).map_err(|e| e.to_string()));
            let project = match parsed {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("proje dosyası okunamadı ({}): {err}", file.display());
                    continue;
                }
            };
            let name = if project.name.trim().is_empty() {
                file.file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                project.name.trim().to_string()
            };
            self.projects.push(Project {
                name: name.clone(),
                path: project.path.clone(),
            });
            for (ix, mut conn) in project.connections.into_iter().enumerate() {
                if conn.id.is_empty() || uuid::Uuid::parse_str(&conn.id).is_ok() {
                    // Kararlı kimlik: dosya yeniden okunduğunda aynı bağlantı aynı kalır.
                    let slug: String = format!("{name}-{}-{ix}", conn.name)
                        .chars()
                        .map(|c| {
                            if c.is_alphanumeric() {
                                c.to_ascii_lowercase()
                            } else {
                                '-'
                            }
                        })
                        .collect();
                    conn.id = format!("proje:{slug}");
                }
                if conn.group.is_none() {
                    conn.group = Some(name.clone());
                }
                if conn.port == 0 && conn.driver != crate::db::Driver::Sqlite {
                    conn.port = conn.driver.default_port();
                }
                // Canlı ortam varsayılan olarak salt okunur (dosyada açıkça false yazılmadıkça).
                if conn.environment.is_prod() && !conn_explicitly_writable(&file, ix) {
                    conn.read_only = true;
                }
                conn.imported_from = Some(file.clone());
                if self.connections.iter().any(|c| c.id == conn.id) {
                    continue;
                }
                self.connections.push(conn);
            }
        }
    }

    pub fn load() -> Self {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|err| {
                eprintln!("ayar dosyası okunamadı ({}): {err}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let dir = config_dir();
        std::fs::create_dir_all(&dir).context("ayar dizini oluşturulamadı")?;
        let path = Self::path();
        let tmp = path.with_extension("json.tmp");
        let mut to_save = self.clone();
        to_save.connections.retain(|c| c.imported_from.is_none());
        std::fs::write(&tmp, serde_json::to_vec_pretty(&to_save)?)?;
        restrict_permissions(&tmp);
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn push_recent_project(&mut self, path: &Path) {
        self.recent_projects.retain(|p| p != path);
        self.recent_projects.insert(0, path.to_path_buf());
        self.recent_projects.truncate(12);
    }

    pub fn connection(&self, id: &str) -> Option<&ConnectionConfig> {
        self.connections.iter().find(|c| c.id == id)
    }
}

/// Proje dosyasında bu bağlantı için `"read_only": false` açıkça yazılmış mı?
fn conn_explicitly_writable(file: &Path, index: usize) -> bool {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| {
            v.get("connections")?
                .get(index)?
                .get("read_only")?
                .as_bool()
        })
        == Some(false)
}

/// Parolalar bu dosyada durduğu için yalnızca kullanıcının okuyabileceği izinler.
fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Bağlantı başına sorgu geçmişi (son 200 sorgu).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QueryHistory {
    pub entries: Vec<HistoryEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub connection_id: String,
    pub sql: String,
    pub at_unix_ms: u64,
}

impl QueryHistory {
    fn path() -> PathBuf {
        config_dir().join("history.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn append(connection_id: &str, sql: &str) {
        let mut history = Self::load();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        history
            .entries
            .retain(|e| !(e.connection_id == connection_id && e.sql == sql));
        history.entries.insert(
            0,
            HistoryEntry {
                connection_id: connection_id.to_string(),
                sql: sql.to_string(),
                at_unix_ms: now,
            },
        );
        history.entries.truncate(500);
        let _ = std::fs::create_dir_all(config_dir());
        if let Ok(bytes) = serde_json::to_vec(&history) {
            let _ = std::fs::write(Self::path(), bytes);
            restrict_permissions(&Self::path());
        }
    }
}
