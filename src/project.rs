//! Proje (klasör) işlemleri: dizin listeleme, dosya dizini, dosyalarda arama, git.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;

#[derive(Clone, Debug)]
pub struct DirEntryInfo {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

const HIDDEN_NAMES: &[&str] = &[".git", ".DS_Store", ".idea", "Thumbs.db"];

/// Dosya aramasında atlanan bağımlılık / derleme klasörleri.
fn is_build_dir(entry: &ignore::DirEntry) -> bool {
    if !entry.file_type().is_some_and(|t| t.is_dir()) {
        return false;
    }
    let name = entry.file_name().to_string_lossy();
    match name.as_ref() {
        "node_modules" | ".venv" | "venv" | "__pycache__" | ".next" | ".nuxt" | ".gradle"
        | ".turbo" | ".cache" => true,
        // Cargo'nun `target` klasörü (CACHEDIR.TAG içerir).
        "target" => entry.path().join("CACHEDIR.TAG").exists(),
        _ => false,
    }
}

/// Bir dizinin içeriğini (önce klasörler, sonra dosyalar) döndürür.
pub fn read_dir_sorted(path: &Path) -> Result<Vec<DirEntryInfo>> {
    let mut entries: Vec<DirEntryInfo> = std::fs::read_dir(path)?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if HIDDEN_NAMES.contains(&name.as_str()) {
                return None;
            }
            let path = entry.path();
            let is_dir = std::fs::metadata(&path)
                .map(|m| m.is_dir())
                .unwrap_or(false);
            Some(DirEntryInfo { path, name, is_dir })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

/// Projedeki tüm dosyalar (.gitignore'a uyar). Hızlı dosya açma için.
pub fn list_files(root: &Path, limit: usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .parents(true)
        .filter_entry(|e| {
            !HIDDEN_NAMES.contains(&e.file_name().to_string_lossy().as_ref()) && !is_build_dir(e)
        })
        .build();
    for entry in walker.flatten() {
        if entry.file_type().is_some_and(|t| t.is_file()) {
            files.push(entry.into_path());
            if files.len() >= limit {
                break;
            }
        }
    }
    files
}

/// Bulanık eşleşme puanı (yüksek = daha iyi). Eşleşme yoksa `None`.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let q: Vec<char> = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let c: Vec<char> = candidate.to_lowercase().chars().collect();
    let file_start = candidate
        .rfind(['/', '\\'])
        .map(|i| candidate[..i + 1].chars().count())
        .unwrap_or(0);

    let mut score: i64 = 0;
    let mut qi = 0;
    let mut prev_match: Option<usize> = None;
    for (ci, ch) in c.iter().enumerate() {
        if qi < q.len() && *ch == q[qi] {
            score += 10;
            if prev_match == Some(ci.wrapping_sub(1)) {
                score += 15; // ardışık eşleşme
            }
            if ci >= file_start {
                score += 8; // dosya adında eşleşme
            }
            if ci == 0 || matches!(c[ci - 1], '/' | '\\' | '_' | '-' | '.') {
                score += 12; // kelime başı
            }
            prev_match = Some(ci);
            qi += 1;
        }
    }
    if qi < q.len() {
        return None;
    }
    score -= (c.len() as i64) / 4;
    Some(score)
}

#[derive(Clone, Debug)]
pub struct SearchMatch {
    pub path: PathBuf,
    /// 0 tabanlı satır.
    pub line: u32,
    /// Satır içindeki karakter konumu (0 tabanlı).
    pub column: u32,
    pub line_text: String,
}

/// Proje genelinde metin arar (ikili dosyalar ve 2 MB üstü dosyalar atlanır).
pub fn search(
    root: &Path,
    query: &str,
    use_regex: bool,
    case_sensitive: bool,
    limit: usize,
) -> Result<Vec<SearchMatch>> {
    let pattern = if use_regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let re = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .build()?;
    let mut matches = Vec::new();

    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .filter_entry(|e| {
            !HIDDEN_NAMES.contains(&e.file_name().to_string_lossy().as_ref()) && !is_build_dir(e)
        })
        .build();
    'files: for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        if std::fs::metadata(path)
            .map(|m| m.len() > 2 * 1024 * 1024)
            .unwrap_or(true)
        {
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if bytes.iter().take(8000).any(|&b| b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (line_ix, line) in text.lines().enumerate() {
            if let Some(m) = re.find(line) {
                let column = line[..m.start()].chars().count() as u32;
                let line_text: String = line.trim_end().chars().take(300).collect();
                matches.push(SearchMatch {
                    path: path.to_path_buf(),
                    line: line_ix as u32,
                    column,
                    line_text,
                });
                if matches.len() >= limit {
                    break 'files;
                }
            }
        }
    }
    Ok(matches)
}

/// `.git/HEAD` dosyasından geçerli dal adını okur (süreç başlatmadan).
pub fn git_branch(root: &Path) -> Option<String> {
    let mut dir = Some(root);
    while let Some(d) = dir {
        let git = d.join(".git");
        let head_path = if git.is_dir() {
            git.join("HEAD")
        } else if git.is_file() {
            // worktree: "gitdir: <yol>"
            let content = std::fs::read_to_string(&git).ok()?;
            PathBuf::from(content.trim().strip_prefix("gitdir:")?.trim()).join("HEAD")
        } else {
            dir = d.parent();
            continue;
        };
        let head = std::fs::read_to_string(head_path).ok()?;
        let head = head.trim();
        return Some(match head.strip_prefix("ref: refs/heads/") {
            Some(branch) => branch.to_string(),
            None => head.chars().take(8).collect(),
        });
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitState {
    Modified,
    Added,
    Untracked,
    Deleted,
    Conflict,
}

/// `git status` ile değişmiş dosyalar (git yoksa boş).
pub fn git_status(root: &Path) -> HashMap<PathBuf, GitState> {
    let mut map = HashMap::new();
    let Ok(out) = std::process::Command::new("git")
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=normal"])
        .current_dir(root)
        .env("PATH", crate::env::path_env())
        .output()
    else {
        return map;
    };
    if !out.status.success() {
        return map;
    }
    let Some(top) = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
    else {
        return map;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split('\0');
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let (code, file) = entry.split_at(3);
        let code = code.trim_end();
        let state = match code {
            "??" => GitState::Untracked,
            c if c.contains('U') || c == "AA" || c == "DD" => GitState::Conflict,
            c if c.contains('A') => GitState::Added,
            c if c.contains('D') => GitState::Deleted,
            _ => GitState::Modified,
        };
        if code.starts_with('R') || code.starts_with('C') {
            parts.next(); // eski ad
        }
        let path = top.join(file);
        // Üst klasörleri de "değişmiş" olarak işaretle.
        let mut parent = path.parent();
        while let Some(p) = parent {
            if !p.starts_with(&top) || p == top {
                break;
            }
            map.entry(p.to_path_buf()).or_insert(GitState::Modified);
            parent = p.parent();
        }
        map.insert(path, state);
    }
    map
}

/// Dosyayı metin olarak okur; ikili veya çok büyük dosyaları reddeder.
pub fn read_text_file(path: &Path) -> Result<String> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > 20 * 1024 * 1024 {
        anyhow::bail!(
            "Dosya çok büyük ({:.1} MB)",
            meta.len() as f64 / 1_048_576.0
        );
    }
    let bytes = std::fs::read(path)?;
    if bytes.iter().take(8000).any(|&b| b == 0) {
        anyhow::bail!("İkili dosya düzenlenemez");
    }
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

pub fn relative_display(root: Option<&Path>, path: &Path) -> String {
    match root.and_then(|r| path.strip_prefix(r).ok()) {
        Some(rel) => rel.to_string_lossy().into_owned(),
        None => path.to_string_lossy().into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_prefers_file_name() {
        let a = fuzzy_score("main", "src/main.rs").unwrap();
        let b = fuzzy_score("main", "src/domain/thing.rs").unwrap_or(i64::MIN);
        assert!(a > b);
        assert!(fuzzy_score("xyz", "src/main.rs").is_none());
    }
}
