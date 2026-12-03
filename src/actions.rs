//! Uygulama eylemleri ve klavye kısayolları.
//!
//! `secondary` macOS'ta Cmd, Windows/Linux'ta Ctrl tuşudur.

use gpui_kit::{App, KeyBinding, Menu, MenuItem};

gpui_kit::actions!(
    yildirim,
    [
        Quit,
        About,
        OpenFolder,
        CloseFolder,
        Save,
        SaveAll,
        CloseTab,
        NextTab,
        PrevTab,
        QuickOpen,
        FindInFiles,
        ToggleProjectPanel,
        ToggleDatabasePanel,
        ToggleBottomPanel,
        ToggleTerminal,
        NewTerminal,
        NewConnection,
        NewConsole,
        RunAll,
        CancelQuery,
        Reformat,
        FindUsages,
        GoToLine,
        ToggleTheme,
        RefreshAll,
    ]
);

/// `secondary` → macOS'ta `cmd`, diğer sistemlerde `ctrl`.
fn k(keys: &str) -> &'static str {
    let mapped = keys.replace(
        "secondary",
        if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        },
    );
    Box::leak(mapped.into_boxed_str())
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(k("secondary-q"), Quit, None),
        KeyBinding::new(k("secondary-o"), OpenFolder, None),
        KeyBinding::new(k("secondary-s"), Save, None),
        KeyBinding::new(k("secondary-alt-s"), SaveAll, None),
        KeyBinding::new(k("secondary-w"), CloseTab, None),
        KeyBinding::new(k("ctrl-tab"), NextTab, None),
        KeyBinding::new(k("ctrl-shift-tab"), PrevTab, None),
        KeyBinding::new(k("secondary-shift-]"), NextTab, None),
        KeyBinding::new(k("secondary-shift-["), PrevTab, None),
        KeyBinding::new(k("secondary-p"), QuickOpen, None),
        KeyBinding::new(k("secondary-shift-o"), QuickOpen, None),
        KeyBinding::new(k("secondary-shift-f"), FindInFiles, None),
        // Editör kendi Cmd+Shift+F (Değiştir) kısayolunu tanımlar; IDE davranışı için üzerine yaz.
        KeyBinding::new(k("secondary-shift-f"), FindInFiles, Some("Input")),
        KeyBinding::new(k("secondary-1"), ToggleProjectPanel, None),
        KeyBinding::new(k("secondary-2"), ToggleDatabasePanel, None),
        KeyBinding::new(k("secondary-j"), ToggleBottomPanel, None),
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        KeyBinding::new("alt-f12", ToggleTerminal, None),
        KeyBinding::new("ctrl-shift-`", NewTerminal, None),
        KeyBinding::new(k("secondary-6"), ToggleBottomPanel, None),
        KeyBinding::new(k("secondary-shift-n"), NewConsole, None),
        KeyBinding::new(k("secondary-shift-enter"), RunAll, None),
        KeyBinding::new(k("secondary-."), CancelQuery, Some("SqlConsole")),
        KeyBinding::new(k("secondary-alt-l"), Reformat, None),
        KeyBinding::new(k("shift-alt-f"), Reformat, None),
        KeyBinding::new(k("alt-f7"), FindUsages, None),
        KeyBinding::new(k("shift-f12"), FindUsages, None),
        KeyBinding::new(k("secondary-l"), GoToLine, None),
        KeyBinding::new(k("ctrl-g"), GoToLine, None),
        KeyBinding::new(k("f5"), RefreshAll, None),
    ]);
}

pub fn app_menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "Yıldırım".into(),
            items: vec![
                MenuItem::action("Yıldırım Hakkında", About),
                MenuItem::separator(),
                MenuItem::action("Açık / Koyu Tema", ToggleTheme),
                MenuItem::separator(),
                MenuItem::action("Yıldırım'dan Çık", Quit),
            ],
            disabled: false,
        },
        Menu {
            name: "Dosya".into(),
            items: vec![
                MenuItem::action("Klasör Aç…", OpenFolder),
                MenuItem::action("Klasörü Kapat", CloseFolder),
                MenuItem::separator(),
                MenuItem::action("Kaydet", Save),
                MenuItem::action("Tümünü Kaydet", SaveAll),
                MenuItem::action("Sekmeyi Kapat", CloseTab),
            ],
            disabled: false,
        },
        Menu {
            name: "Gezin".into(),
            items: vec![
                MenuItem::action("Dosyaya Git…", QuickOpen),
                MenuItem::action("Dosyalarda Bul…", FindInFiles),
                MenuItem::action("Satıra Git…", GoToLine),
                MenuItem::action("Kullanımları Bul", FindUsages),
                MenuItem::separator(),
                MenuItem::action("Sonraki Sekme", NextTab),
                MenuItem::action("Önceki Sekme", PrevTab),
            ],
            disabled: false,
        },
        Menu {
            name: "Kod".into(),
            items: vec![MenuItem::action("Kodu Biçimlendir", Reformat)],
            disabled: false,
        },
        Menu {
            name: "Veritabanı".into(),
            items: vec![
                MenuItem::action("Yeni Bağlantı…", NewConnection),
                MenuItem::action("Yeni Konsol", NewConsole),
                MenuItem::separator(),
                MenuItem::action("Tümünü Çalıştır", RunAll),
                MenuItem::action("Sorguyu İptal Et", CancelQuery),
                MenuItem::action("Yenile", RefreshAll),
            ],
            disabled: false,
        },
        Menu {
            name: "Görünüm".into(),
            items: vec![
                MenuItem::action("Proje Paneli", ToggleProjectPanel),
                MenuItem::action("Veritabanı Paneli", ToggleDatabasePanel),
                MenuItem::action("Alt Panel", ToggleBottomPanel),
                MenuItem::separator(),
                MenuItem::action("Terminal", ToggleTerminal),
                MenuItem::action("Yeni Terminal", NewTerminal),
            ],
            disabled: false,
        },
    ]
}
