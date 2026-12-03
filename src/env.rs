//! Süreç ortamı yardımcıları.
//!
//! macOS'ta Finder/Dock'tan açılan uygulamalar kısıtlı bir PATH ile başlar
//! (`/usr/bin:/bin:...`). gopls, intelephense, node gibi araçları bulabilmek için
//! kullanıcının giriş kabuğundaki PATH'i bir kez okuyup tüm alt süreçlere veririz.

use std::path::PathBuf;
use std::sync::OnceLock;

static PATH: OnceLock<String> = OnceLock::new();

/// Alt süreçlerde kullanılacak PATH değeri.
pub fn path_env() -> &'static str {
    PATH.get_or_init(compute_path)
}

fn compute_path() -> String {
    let mut parts: Vec<String> = Vec::new();

    #[cfg(unix)]
    {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        if let Ok(out) = std::process::Command::new(&shell)
            .args(["-l", "-c", "printf '%s' \"$PATH\""])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        {
            if out.status.success() {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                parts.extend(p.split(':').filter(|s| !s.is_empty()).map(String::from));
            }
        }
    }

    if let Ok(p) = std::env::var("PATH") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        parts.extend(p.split(sep).filter(|s| !s.is_empty()).map(String::from));
    }

    // Sık kullanılan araç dizinleri (gopls `go install` ile ~/go/bin'e kurulur).
    if let Some(home) = dirs::home_dir() {
        for extra in [
            "go/bin",
            ".cargo/bin",
            ".local/bin",
            ".composer/vendor/bin",
            ".npm-global/bin",
            ".bun/bin",
        ] {
            parts.push(home.join(extra).to_string_lossy().into_owned());
        }
    }
    #[cfg(target_os = "macos")]
    for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/local/go/bin"] {
        parts.push(extra.into());
    }

    let mut seen = std::collections::HashSet::new();
    parts.retain(|p| seen.insert(p.clone()));
    parts.join(if cfg!(windows) { ";" } else { ":" })
}

/// Bir çalıştırılabilir dosyayı genişletilmiş PATH içinde arar.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    which::which_in(name, Some(path_env()), cwd).ok()
}

/// Varsayılan kabuk (terminal ve komut çalıştırma için).
pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".into())
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
    }
}
