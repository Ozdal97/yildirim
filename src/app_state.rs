//! Uygulama genelindeki durum (GPUI global'i): ayarlar ve veritabanı oturumları.

use std::sync::Arc;

use anyhow::Result;
use gpui_kit::{App, Global};

use crate::config::AppConfig;
use crate::db::{ConnectionConfig, DbManager};

pub struct AppState {
    pub config: AppConfig,
    pub db: Arc<DbManager>,
}

impl Global for AppState {}

impl AppState {
    pub fn init(cx: &mut App) {
        cx.set_global(AppState {
            config: {
                let mut config = AppConfig::load();
                config.merge_project_files();
                config
            },
            db: Arc::new(DbManager::default()),
        });
    }

    /// `projeler/*.json` dosyalarını yeniden okur.
    pub fn reload_projects(cx: &mut App) {
        cx.global_mut::<AppState>().config.merge_project_files();
    }

    /// Boşta kalan gezgin/tablo oturumlarını her dakika kapatan arka plan görevi.
    pub fn start_idle_reaper(cx: &App) {
        let db = Self::db(cx);
        crate::runtime::handle().spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tick.tick().await;
                db.reap_idle(crate::db::IDLE_TIMEOUT).await;
            }
        });
    }

    pub fn get(cx: &App) -> &AppState {
        cx.global::<AppState>()
    }

    pub fn db(cx: &App) -> Arc<DbManager> {
        cx.global::<AppState>().db.clone()
    }

    pub fn connection(cx: &App, id: &str) -> Option<ConnectionConfig> {
        cx.global::<AppState>().config.connection(id).cloned()
    }

    /// Ayarları değiştirir ve diske yazar.
    pub fn update_config(cx: &mut App, f: impl FnOnce(&mut AppConfig)) {
        let state = cx.global_mut::<AppState>();
        f(&mut state.config);
        if let Err(err) = state.config.save() {
            eprintln!("ayarlar kaydedilemedi: {err:#}");
        }
    }
}

/// `runtime::spawn` sonucunu (iki katmanlı Result) düzleştirir.
pub fn flatten<T>(result: Result<Result<T>>) -> Result<T> {
    result.and_then(|r| r)
}
