//! SQL metnini ifadelere böler.
//!
//! Tırnaklar ('...', "...", `...`), yorumlar (-- ve /* */) ve PostgreSQL dolar
//! tırnaklama ($tag$ ... $tag$) içindeki noktalı virgüller ayırıcı sayılmaz.

use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    /// Metin içindeki bayt aralığı (baştaki/sondaki boşluklar hariç).
    pub range: Range<usize>,
    pub sql: String,
}

pub fn split_statements(text: &str) -> Vec<Statement> {
    let bytes = text.as_bytes();
    let mut statements = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        // SQL Server betiklerindeki tek başına `GO` satırı bir toplu iş ayırıcısıdır.
        if i == 0 || bytes[i - 1] == b'\n' {
            let line_end = text[i..].find('\n').map(|o| i + o).unwrap_or(bytes.len());
            if text[i..line_end].trim().eq_ignore_ascii_case("go") {
                push_statement(text, start, i, &mut statements);
                start = line_end;
                i = line_end;
                continue;
            }
        }
        let b = bytes[i];
        match b {
            b'\'' | b'"' | b'`' => {
                i = skip_quoted(bytes, i, b);
                continue;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'#' if is_mysql_hash_comment(bytes, i) => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            b'$' => {
                if let Some(tag_end) = dollar_tag_end(bytes, i) {
                    let tag = &bytes[i..=tag_end];
                    let mut j = tag_end + 1;
                    let mut closed = false;
                    while j + tag.len() <= bytes.len() {
                        if &bytes[j..j + tag.len()] == tag {
                            j += tag.len();
                            closed = true;
                            break;
                        }
                        j += 1;
                    }
                    i = if closed { j } else { bytes.len() };
                    continue;
                }
            }
            b';' => {
                push_statement(text, start, i, &mut statements);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    push_statement(text, start, bytes.len(), &mut statements);
    statements
}

/// İmlecin bulunduğu ifadeyi döndürür. İmleç iki ifade arasındaki boşluktaysa
/// bir önceki ifade seçilir (DataGrip davranışı).
pub fn statement_at(text: &str, cursor: usize) -> Option<Statement> {
    let statements = split_statements(text);
    if statements.is_empty() {
        return None;
    }
    // İmleç bir ifadenin içinde ya da hemen sonundaysa (noktalı virgül dahil) onu seç.
    for stmt in &statements {
        let end_with_semicolon = text[stmt.range.end..]
            .find(|c: char| !c.is_whitespace())
            .filter(|&off| text[stmt.range.end + off..].starts_with(';'))
            .map(|off| stmt.range.end + off + 1)
            .unwrap_or(stmt.range.end);
        if cursor >= stmt.range.start && cursor <= end_with_semicolon {
            return Some(stmt.clone());
        }
    }
    statements
        .iter()
        .rev()
        .find(|s| s.range.end <= cursor)
        .or_else(|| statements.first())
        .cloned()
}

fn push_statement(text: &str, start: usize, end: usize, out: &mut Vec<Statement>) {
    let slice = &text[start..end];
    let trimmed_start = slice.len() - slice.trim_start().len();
    let trimmed = slice.trim();
    if trimmed.is_empty() || is_only_comments(trimmed) {
        return;
    }
    let s = start + trimmed_start;
    out.push(Statement {
        range: s..s + trimmed.len(),
        sql: trimmed.to_string(),
    });
}

fn is_only_comments(sql: &str) -> bool {
    let mut rest = sql.trim();
    loop {
        if rest.is_empty() {
            return true;
        }
        if let Some(after) = rest.strip_prefix("--") {
            rest = after
                .split_once('\n')
                .map(|(_, r)| r)
                .unwrap_or("")
                .trim_start();
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after
                .split_once("*/")
                .map(|(_, r)| r)
                .unwrap_or("")
                .trim_start();
        } else {
            return false;
        }
    }
}

fn skip_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && quote != b'`' {
            // MySQL tarzı kaçış; PostgreSQL'de standart dizgilerde de zararsız.
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// `$tag$` başlangıcıysa kapanan `$`in konumunu döndürür.
fn dollar_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    // `$1` gibi parametreler dolar tırnağı değildir.
    if start > 0 {
        let prev = bytes[start - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return None;
        }
    }
    let mut j = start + 1;
    while j < bytes.len() {
        let c = bytes[j];
        if c == b'$' {
            return Some(j);
        }
        if !(c.is_ascii_alphanumeric() || c == b'_') || (j == start + 1 && c.is_ascii_digit()) {
            return None;
        }
        j += 1;
    }
    None
}

fn is_mysql_hash_comment(bytes: &[u8], i: usize) -> bool {
    // PostgreSQL'de `#` bir operatördür (ör. `a # b`); yalnızca satır başında yorum say.
    let line_start = bytes[..i]
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|p| p + 1)
        .unwrap_or(0);
    bytes[line_start..i].iter().all(|b| b.is_ascii_whitespace())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_simple() {
        let s = split_statements("select 1; select 2;\n\nselect 3");
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].sql, "select 1");
        assert_eq!(s[2].sql, "select 3");
    }

    #[test]
    fn ignores_semicolons_in_strings_and_comments() {
        let sql = "select ';' as a -- ; yorum\n; select \"a;b\" /* ; */ from t; select $$ a; b $$, $fn$ ; $fn$";
        let s = split_statements(sql);
        assert_eq!(s.len(), 3, "{s:?}");
        assert!(s[2].sql.contains("$fn$ ; $fn$"));
    }

    #[test]
    fn statement_at_cursor() {
        let sql = "select 1;\n\nselect 2;\n";
        let second = sql.find("select 2").unwrap();
        assert_eq!(statement_at(sql, second + 3).unwrap().sql, "select 2");
        assert_eq!(statement_at(sql, 9).unwrap().sql, "select 1");
        assert_eq!(statement_at(sql, sql.len()).unwrap().sql, "select 2");
    }

    #[test]
    fn go_separates_batches() {
        let s = split_statements(
            "CREATE TABLE a (x int)\nGO\nINSERT INTO a VALUES (1)\ngo\nSELECT * FROM a",
        );
        assert_eq!(s.len(), 3, "{s:?}");
        assert_eq!(s[1].sql, "INSERT INTO a VALUES (1)");
    }

    #[test]
    fn positional_params_are_not_dollar_quotes() {
        let s = split_statements("select $1; select 2");
        assert_eq!(s.len(), 2);
    }
}
