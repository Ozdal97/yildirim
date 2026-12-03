//! SSH üzerinden bağlantı: port yönlendirme (tünel) ve uzak SQLite.
//!
//! Sistemin `ssh` istemcisi kullanılır; böylece `~/.ssh/config` takma adları,
//! anahtarlar, ssh-agent ve known_hosts olduğu gibi çalışır. Etkileşim yoktur
//! (`BatchMode=yes`): parola sorulmaz, anahtar parolalıysa ssh-agent'ta olmalıdır.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{QueryResult, ResultColumn};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshConfig {
    /// `~/.ssh/config` içindeki takma ad (ör. "sunucum") ya da sunucu adresi.
    pub host: String,
    /// 0 = ssh yapılandırmasındaki/varsayılan port.
    pub port: u16,
    /// Boşsa ssh yapılandırmasındaki kullanıcı.
    pub user: String,
    /// Boşsa ssh yapılandırması / ssh-agent.
    pub key_path: String,
    /// Uzak SQLite için sunucuda çalışacak komut (varsayılan `sqlite3`).
    pub sqlite_command: String,
}

impl SshConfig {
    pub fn is_set(&self) -> bool {
        !self.host.trim().is_empty()
    }

    pub fn label(&self) -> String {
        if self.user.is_empty() {
            self.host.clone()
        } else {
            format!("{}@{}", self.user, self.host)
        }
    }

    fn destination(&self) -> String {
        let host = self.host.trim();
        if self.user.trim().is_empty() {
            host.to_string()
        } else {
            format!("{}@{host}", self.user.trim())
        }
    }

    fn base_args(&self, multiplex: bool) -> Vec<String> {
        let mut args: Vec<String> = [
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=3",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if self.port != 0 {
            args.extend(["-p".into(), self.port.to_string()]);
        }
        if !self.key_path.trim().is_empty() {
            args.extend([
                "-i".into(),
                expand_home(self.key_path.trim()),
                "-o".into(),
                "IdentitiesOnly=yes".into(),
            ]);
        }
        // Art arda uzak komutlar tek bir SSH bağlantısını paylaşsın (fail2ban'ı ve gecikmeyi azaltır).
        #[cfg(unix)]
        if multiplex {
            args.extend([
                "-o".into(),
                "ControlMaster=auto".into(),
                "-o".into(),
                "ControlPath=/tmp/yildirim-ssh-%C".into(),
                "-o".into(),
                "ControlPersist=120".into(),
            ]);
        }
        #[cfg(not(unix))]
        let _ = multiplex;
        // Testler ve özel kurulumlar için ek ssh seçenekleri.
        if let Ok(extra) = std::env::var("YILDIRIM_SSH_OPTS") {
            args.extend(extra.split_whitespace().map(str::to_string));
        }
        args
    }

    fn command(&self) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(
            crate::env::find_executable("ssh").unwrap_or_else(|| "ssh".into()),
        );
        cmd.env("PATH", crate::env::path_env());
        cmd
    }
}

fn expand_home(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()
            .map(|h| h.join(rest).to_string_lossy().into_owned())
            .unwrap_or_else(|| path.into()),
        None => path.to_string(),
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Açık bir SSH tüneli. Düşürüldüğünde `ssh` süreci sonlandırılır.
pub struct Tunnel {
    _child: tokio::process::Child,
    pub local_port: u16,
}

/// `127.0.0.1:<boş port>` → (SSH sunucusundan görünen) `target_host:target_port` tüneli açar.
pub async fn open_tunnel(ssh: &SshConfig, target_host: &str, target_port: u16) -> Result<Tunnel> {
    let local_port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let target_host = if target_host.trim().is_empty() {
        "127.0.0.1"
    } else {
        target_host.trim()
    };
    let mut cmd = ssh.command();
    cmd.args(ssh.base_args(false))
        .args([
            "-N",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
        ])
        .arg("-L")
        .arg(format!(
            "127.0.0.1:{local_port}:{target_host}:{target_port}"
        ))
        .arg(ssh.destination())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| anyhow!("ssh başlatılamadı: {e}"))?;

    for _ in 0..150 {
        if let Some(status) = child.try_wait()? {
            let mut err = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                let _ = stderr.read_to_string(&mut err).await;
            }
            let err = err.trim();
            if err.contains("Host key verification failed") {
                bail!(
                    "SSH sunucusunun anahtarı tanınmıyor ({}). Bir kez terminalden `ssh {}` ile bağlanıp anahtarı onaylayın.",
                    ssh.label(),
                    ssh.destination()
                );
            }
            bail!(
                "SSH tüneli açılamadı ({}, çıkış {status}): {}",
                ssh.label(),
                if err.is_empty() { "ayrıntı yok" } else { err }
            );
        }
        if tokio::net::TcpStream::connect(("127.0.0.1", local_port))
            .await
            .is_ok()
        {
            return Ok(Tunnel {
                _child: child,
                local_port,
            });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("SSH tüneli 15 saniyede hazır olmadı ({})", ssh.label())
}

/// Sunucuda bir komut çalıştırır, stdin'e metin yazar ve çıktıyı döndürür.
async fn run_remote(ssh: &SshConfig, remote_command: &str, input: &str) -> Result<String> {
    let mut cmd = ssh.command();
    cmd.args(ssh.base_args(true))
        .arg(ssh.destination())
        .arg(remote_command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| anyhow!("ssh başlatılamadı: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes()).await?;
        stdin.shutdown().await?;
    }
    let output = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output())
        .await
        .map_err(|_| anyhow!("SSH komutu zaman aşımına uğradı"))??;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !output.status.success() {
        if stderr.contains("command not found")
            || stderr.contains("not found") && stderr.contains("sqlite3")
        {
            bail!(
                "Sunucuda `sqlite3` bulunamadı. Bağlantı ayarındaki SSH > sqlite_command ile başka bir komut verin.\n{stderr}"
            );
        }
        bail!(
            "{}",
            if stderr.is_empty() {
                format!("uzak komut başarısız ({})", output.status)
            } else {
                stderr
            }
        );
    }
    Ok(stdout)
}

/// Sunucudaki bir SQLite dosyasına SSH üzerinden salt okunur erişim.
/// Her sorgu `sqlite3 -readonly -json <dosya>` ile sunucuda çalışır; hiçbir şey yazılamaz.
pub struct RemoteSqlite {
    ssh: SshConfig,
    path: String,
}

impl RemoteSqlite {
    pub async fn open(ssh: &SshConfig, path: &str) -> Result<Self> {
        if path.trim().is_empty() {
            bail!("Sunucudaki SQLite dosya yolu boş");
        }
        let session = Self {
            ssh: ssh.clone(),
            path: path.trim().to_string(),
        };
        session.execute("SELECT 1 AS ok;", 1).await?;
        Ok(session)
    }

    pub async fn execute(&self, sql: &str, max_rows: usize) -> Result<Vec<QueryResult>> {
        let started = std::time::Instant::now();
        let program = if self.ssh.sqlite_command.trim().is_empty() {
            "sqlite3"
        } else {
            self.ssh.sqlite_command.trim()
        };
        let command = format!(
            "{program} -readonly -bail -json {}",
            shell_quote(&self.path)
        );
        let mut input = sql.trim().to_string();
        if !input.ends_with(';') {
            input.push(';');
        }
        input.push('\n');
        let output = run_remote(&self.ssh, &command, &input).await?;

        let mut results = Vec::new();
        for value in serde_json::Deserializer::from_str(&output).into_iter::<serde_json::Value>() {
            let value = value.map_err(|e| anyhow!("sqlite3 çıktısı okunamadı: {e}"))?;
            let rows = value.as_array().cloned().unwrap_or_default();
            let mut result = QueryResult::default();
            if let Some(serde_json::Value::Object(first)) = rows.first() {
                result.columns = first
                    .keys()
                    .map(|k| ResultColumn {
                        name: k.clone(),
                        type_name: String::new(),
                    })
                    .collect();
            }
            for row in rows {
                if result.rows.len() >= max_rows {
                    result.truncated = true;
                    break;
                }
                if let serde_json::Value::Object(map) = row {
                    result.rows.push(
                        result
                            .columns
                            .iter()
                            .map(|c| match map.get(&c.name) {
                                None | Some(serde_json::Value::Null) => None,
                                Some(serde_json::Value::String(s)) => Some(s.clone()),
                                Some(other) => Some(other.to_string()),
                            })
                            .collect(),
                    );
                }
            }
            result.elapsed = started.elapsed();
            results.push(result);
        }
        if results.is_empty() {
            results.push(QueryResult {
                elapsed: started.elapsed(),
                ..Default::default()
            });
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_and_destination() {
        assert_eq!(shell_quote("/opt/a b/it's.db"), "'/opt/a b/it'\\''s.db'");
        let ssh = SshConfig {
            host: "sunucum".into(),
            user: "root".into(),
            ..Default::default()
        };
        assert_eq!(ssh.destination(), "root@sunucum");
        let args = ssh.base_args(false);
        assert!(args.contains(&"BatchMode=yes".to_string()));
    }
}
