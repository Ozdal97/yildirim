//! Yıldırım — veritabanı istemcisi + çok dilli kod editörü.
//!
//! DataGrip (veritabanı) ile PhpStorm / WebStorm / GoLand (kod) deneyimini tek bir
//! yerel masaüstü uygulamasında birleştirir. Arayüz GPUI (Zed'in GPU hızlandırmalı
//! çizim motoru) ile tamamen Rust'ta çizilir; web görünümü yoktur.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

extern crate gpui_kit as gpui;

mod actions;
mod app_state;
mod check;
mod config;
mod db;
mod env;
mod lsp;
mod project;
mod runtime;
mod ui;

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::{App, AppContext as _, Bounds, Hsla, WindowBounds, WindowOptions, px, rgb, size};

use crate::app_state::AppState;
use crate::ui::workspace::Workspace;

/// Temaya Yıldırım'a özgü dokunuşlar: koyu modda JetBrains "New UI" tonlarına yakın
/// bir palet ve mavi vurgu rengi.
pub fn apply_brand_colors(cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.radius = px(6.);
        theme.radius_lg = px(8.);
        let c = |hex: u32| -> Hsla { rgb(hex).into() };
        let dark = theme.mode.is_dark();
        let colors = &mut theme.colors;
        if dark {
            colors.background = c(0x1e1f22);
            colors.foreground = c(0xdfe1e5);
            colors.muted = c(0x2b2d30);
            colors.muted_foreground = c(0x8c9099);
            colors.border = c(0x393b40);
            colors.input = c(0x4e5157);
            colors.sidebar = c(0x2b2d30);
            colors.sidebar_foreground = c(0xdfe1e5);
            colors.sidebar_border = c(0x1e1f22);
            colors.title_bar = c(0x2b2d30);
            colors.title_bar_border = c(0x1e1f22);
            colors.status_bar = c(0x2b2d30);
            colors.status_bar_border = c(0x1e1f22);
            colors.tab_bar = c(0x2b2d30);
            colors.popover = c(0x2b2d30);
            colors.list_active = c(0x2e436e);
            colors.list_hover = c(0x393b40);
            colors.table_head = c(0x2b2d30);
            colors.table_even = c(0x232427);
            colors.table_active = c(0x2e436e);
            colors.table_hover = c(0x2a2c30);
            colors.accent = c(0x393b40);
            colors.table = c(0x1e1f22);
            let mut highlight = (*theme.highlight_theme).clone();
            highlight.style.editor_background = Some(c(0x1e1f22));
            highlight.style.editor_gutter_background = Some(c(0x1e1f22));
            highlight.style.editor_active_line = Some(c(0x26282e));
            highlight.style.editor_line_number = Some(c(0x4b5059));
            highlight.style.editor_active_line_number = Some(c(0xa1a3ab));
            theme.highlight_theme = std::sync::Arc::new(highlight);
            theme.tokens.table = c(0x1e1f22).into();
            theme.tokens.table_even = c(0x232427).into();
            theme.tokens.table_head = c(0x2b2d30).into();
        }
        colors.primary = c(0x3574f0);
        colors.primary_hover = c(0x4682fa);
        colors.primary_active = c(0x2f65ca);
        colors.primary_foreground = c(0xffffff);
        colors.ring = c(0x3574f0);
        colors.button_primary = c(0x3574f0);
        colors.button_primary_hover = c(0x4682fa);
        colors.button_primary_active = c(0x2f65ca);
        colors.button_primary_foreground = c(0xffffff);
    });
}

fn main() {
    // `yildirim --kontrol [filtre]`: arayüz açmadan tüm bağlantıları test et.
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--kontrol" || a == "--check") {
        std::process::exit(check::run(args.get(pos + 1).cloned()));
    }

    // Giriş kabuğu PATH'ini arka planda hazırla (gopls, node, php... bulunabilsin).
    std::thread::spawn(|| {
        let _ = env::path_env();
    });

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            AppState::init(cx);

            let dark = AppState::get(cx).config.dark_theme;
            Theme::change(
                if dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
                None,
                cx,
            );
            apply_brand_colors(cx);

            actions::bind_keys(cx);
            cx.set_menus(actions::app_menus());
            cx.on_action(|_: &actions::Quit, cx| cx.quit());
            AppState::start_idle_reaper(cx);
            // Çıkışta bağlantıları sunucuya haber vererek kapat (GPUI ~200 ms tanır;
            // yetişmeyenleri işletim sistemi kapatır).
            cx.on_app_quit(|cx| {
                let db = AppState::db(cx);
                let fut = runtime::spawn(async move {
                    let _ =
                        tokio::time::timeout(std::time::Duration::from_millis(180), db.close_all())
                            .await;
                });
                async move {
                    let _ = fut.await;
                }
            })
            .detach();
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(860.), px(520.))),
                app_id: Some("dev.yildirim.app".into()),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Workspace::new(window, cx))
            })
            .expect("Yıldırım penceresi açılamadı");
            cx.activate(true);
        });
}
