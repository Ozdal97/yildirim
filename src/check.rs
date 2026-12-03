//! `yildirim --kontrol`: tüm bağlantıları arayüz açmadan test eder.
//!
//! Her bağlantı uygulamanın kendi yoluyla açılır (salt okunur ayarı ve SSH tüneli
//! dahil) ve yalnızca sunucu sürümü okunur; hiçbir şey yazılmaz. Parolalar yazdırılmaz.

use std::time::{Duration, Instant};

use futures::StreamExt as _;

use crate::config::AppConfig;
use crate::db::{ConnectionConfig, test_connection};

pub fn run(filter: Option<String>) -> i32 {
    let mut config = AppConfig::load();
    config.merge_project_files();
    let mut connections: Vec<ConnectionConfig> = config.connections.clone();
    if let Some(f) = &filter {
        let f = f.to_lowercase();
        connections.retain(|c| {
            c.display_name().to_lowercase().contains(&f)
                || c.group.as_deref().unwrap_or("").to_lowercase().contains(&f)
        });
    }
    if connections.is_empty() {
        println!("Kontrol edilecek bağlantı yok.");
        return 0;
    }
    println!("{} bağlantı kontrol ediliyor…\n", connections.len());

    let results = crate::runtime::handle().block_on(async {
        futures::stream::iter(connections.into_iter().map(|cfg| async move {
            let started = Instant::now();
            let outcome =
                match tokio::time::timeout(Duration::from_secs(25), test_connection(&cfg)).await {
                    Ok(Ok(version)) => Ok(version),
                    Ok(Err(err)) => Err(crate::db::explain_error(&cfg, &format!("{err:#}"))),
                    Err(_) => Err(
                        "zaman aşımı (25 sn) — sunucuya ulaşılamıyor (VPN/güvenlik duvarı?)".into(),
                    ),
                };
            (cfg, outcome, started.elapsed())
        }))
        .buffer_unordered(6)
        .collect::<Vec<_>>()
        .await
    });

    let mut results = results;
    results.sort_by(|a, b| {
        a.0.group
            .cmp(&b.0.group)
            .then(a.0.environment.cmp(&b.0.environment))
            .then(a.0.display_name().cmp(&b.0.display_name()))
    });

    let mut failures = 0;
    let mut current_group: Option<Option<String>> = None;
    for (cfg, outcome, elapsed) in &results {
        if current_group.as_ref() != Some(&cfg.group) {
            println!("── {} ──", cfg.group.as_deref().unwrap_or("(projesiz)"));
            current_group = Some(cfg.group.clone());
        }
        let env = if cfg.environment.label().is_empty() {
            "-"
        } else {
            cfg.environment.label()
        };
        let via = cfg
            .ssh
            .as_ref()
            .filter(|s| s.is_set())
            .map(|s| format!(" (ssh {})", s.label()))
            .unwrap_or_default();
        let target = match cfg.driver {
            crate::db::Driver::Sqlite => cfg.database.clone(),
            _ => format!("{}:{}", cfg.host, cfg.port),
        };
        match outcome {
            Ok(version) => {
                let v: String = version
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(70)
                    .collect();
                println!(
                    "  ✓ {:<44} {:<5} {:<10} {target}{via} · {v} · {} ms",
                    cfg.display_name(),
                    env,
                    cfg.driver.label(),
                    elapsed.as_millis()
                );
            }
            Err(err) => {
                failures += 1;
                let first: String = err.lines().next().unwrap_or("").chars().take(170).collect();
                println!(
                    "  ✗ {:<44} {:<5} {:<10} {target}{via}\n      → {first}",
                    cfg.display_name(),
                    env,
                    cfg.driver.label()
                );
            }
        }
    }
    println!(
        "\n{} başarılı, {failures} başarısız.",
        results.len() - failures
    );
    if failures > 0 { 1 } else { 0 }
}
