//! Dil sunucusu tanımları ve dosya uzantısı → dil eşlemesi.

use std::path::Path;

#[derive(Debug)]
pub struct ServerSpec {
    /// Sunucunun benzersiz anahtarı (birden çok dil aynı sunucuyu paylaşabilir).
    pub key: &'static str,
    /// Durum çubuğunda görünen ad.
    pub name: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    pub install_hint: &'static str,
}

pub static SERVERS: &[ServerSpec] = &[
    ServerSpec {
        key: "go",
        name: "gopls",
        command: "gopls",
        args: &[],
        install_hint: "go install golang.org/x/tools/gopls@latest",
    },
    ServerSpec {
        key: "php",
        name: "intelephense",
        command: "intelephense",
        args: &["--stdio"],
        install_hint: "npm install -g intelephense",
    },
    ServerSpec {
        key: "typescript",
        name: "typescript-language-server",
        command: "typescript-language-server",
        args: &["--stdio"],
        install_hint: "npm install -g typescript-language-server typescript",
    },
    ServerSpec {
        key: "rust",
        name: "rust-analyzer",
        command: "rust-analyzer",
        args: &[],
        install_hint: "rustup component add rust-analyzer",
    },
    ServerSpec {
        key: "python",
        name: "pyright",
        command: "pyright-langserver",
        args: &["--stdio"],
        install_hint: "npm install -g pyright",
    },
    ServerSpec {
        key: "html",
        name: "html-language-server",
        command: "vscode-html-language-server",
        args: &["--stdio"],
        install_hint: "npm install -g vscode-langservers-extracted",
    },
    ServerSpec {
        key: "css",
        name: "css-language-server",
        command: "vscode-css-language-server",
        args: &["--stdio"],
        install_hint: "npm install -g vscode-langservers-extracted",
    },
    ServerSpec {
        key: "json",
        name: "json-language-server",
        command: "vscode-json-language-server",
        args: &["--stdio"],
        install_hint: "npm install -g vscode-langservers-extracted",
    },
];

/// Bir dosyanın dil bilgisi.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanguageInfo {
    /// Sözdizimi renklendirici (tree-sitter) adı.
    pub highlight: &'static str,
    /// LSP `languageId` değeri.
    pub lsp_id: &'static str,
    /// Kullanıcıya gösterilen ad.
    pub display: &'static str,
    /// Sunucu anahtarı, yoksa `None`.
    pub server: Option<&'static str>,
}

const PLAIN: LanguageInfo = LanguageInfo {
    highlight: "text",
    lsp_id: "plaintext",
    display: "Düz Metin",
    server: None,
};

pub fn language_for_path(path: &Path) -> LanguageInfo {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match file_name.as_str() {
        "makefile" | "gnumakefile" => {
            return LanguageInfo {
                highlight: "make",
                lsp_id: "makefile",
                display: "Makefile",
                server: None,
            };
        }
        "dockerfile" => {
            return LanguageInfo {
                highlight: "bash",
                lsp_id: "dockerfile",
                display: "Dockerfile",
                server: None,
            };
        }
        ".env" | ".env.example" | ".env.local" => {
            return LanguageInfo {
                highlight: "bash",
                lsp_id: "dotenv",
                display: ".env",
                server: None,
            };
        }
        "go.mod" | "go.sum" | "go.work" => {
            return LanguageInfo {
                highlight: "text",
                lsp_id: "go.mod",
                display: "Go Modülü",
                server: None,
            };
        }
        _ => {}
    }

    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let (highlight, lsp_id, display, server) = match ext.as_str() {
        "go" => ("go", "go", "Go", Some("go")),
        "php" | "phtml" | "php5" | "php7" | "phpt" => ("php", "php", "PHP", Some("php")),
        "blade" => ("html", "blade", "Blade", None),
        "ts" | "mts" | "cts" => ("typescript", "typescript", "TypeScript", Some("typescript")),
        "tsx" => (
            "tsx",
            "typescriptreact",
            "TypeScript JSX",
            Some("typescript"),
        ),
        "js" | "mjs" | "cjs" => ("javascript", "javascript", "JavaScript", Some("typescript")),
        "jsx" => (
            "javascript",
            "javascriptreact",
            "JavaScript JSX",
            Some("typescript"),
        ),
        "vue" | "svelte" => ("html", "html", "Bileşen", Some("html")),
        "rs" => ("rust", "rust", "Rust", Some("rust")),
        "py" | "pyi" => ("python", "python", "Python", Some("python")),
        "json" | "jsonc" | "json5" => ("json", "json", "JSON", Some("json")),
        "html" | "htm" | "xhtml" => ("html", "html", "HTML", Some("html")),
        "css" => ("css", "css", "CSS", Some("css")),
        "scss" | "sass" | "less" => ("css", "scss", "SCSS", Some("css")),
        "yaml" | "yml" => ("yaml", "yaml", "YAML", None),
        "toml" => ("toml", "toml", "TOML", None),
        "md" | "markdown" | "mdx" => ("markdown", "markdown", "Markdown", None),
        "sh" | "bash" | "zsh" | "fish" => ("bash", "shellscript", "Shell", None),
        "sql" | "psql" | "mysql" => ("sql", "sql", "SQL", None),
        "xml" | "svg" | "plist" => ("html", "xml", "XML", None),
        "txt" | "log" | "" => return PLAIN,
        _ => return PLAIN,
    };
    LanguageInfo {
        highlight,
        lsp_id,
        display,
        server,
    }
}

pub fn spec(key: &str) -> Option<&'static ServerSpec> {
    SERVERS.iter().find(|s| s.key == key)
}
