//! Language Server Protocol istemcisi.
//!
//! Her (sunucu, proje kökü) çifti için bir süreç başlatılır. Mesajlar
//! `Content-Length` çerçeveli JSON-RPC olarak stdin/stdout üzerinden akar.
//! İstekler tokio kanallarıyla beklenir; bu kanallar hangi yürütücüden
//! beklenirse beklensin çalışır (GPUI arka plan görevleri dahil).

pub mod provider;
pub mod servers;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use lsp_types::notification::Notification;
use lsp_types::request::Request;
use lsp_types::{ServerCapabilities, Uri};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

pub use servers::{LanguageInfo, ServerSpec, language_for_path};

/// Sunucudan arayüze giden olaylar.
#[derive(Debug)]
pub enum LspEvent {
    Diagnostics {
        path: PathBuf,
        diagnostics: Vec<lsp_types::Diagnostic>,
    },
    Progress {
        server: &'static str,
        title: Option<String>,
        done: bool,
    },
    Message {
        server: &'static str,
        error: bool,
        text: String,
    },
    Exited {
        server: &'static str,
        root: PathBuf,
    },
}

type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>>;

pub struct LspClient {
    pub spec: &'static ServerSpec,
    pub root: PathBuf,
    outgoing: mpsc::UnboundedSender<Vec<u8>>,
    pending: Pending,
    next_id: AtomicI64,
    capabilities: Mutex<ServerCapabilities>,
}

impl LspClient {
    /// Sunucu sürecini başlatır ve `initialize` el sıkışmasını tamamlar.
    /// Tokio çalışma zamanı içinde çağrılmalıdır.
    async fn start(
        spec: &'static ServerSpec,
        executable: PathBuf,
        root: PathBuf,
        events: mpsc::UnboundedSender<LspEvent>,
    ) -> Result<Arc<Self>> {
        let mut child = tokio::process::Command::new(&executable)
            .args(spec.args)
            .current_dir(&root)
            .env("PATH", crate::env::path_env())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("{} başlatılamadı", spec.name))?;

        let mut stdin = child.stdin.take().context("stdin yok")?;
        let stdout = child.stdout.take().context("stdout yok")?;
        let stderr = child.stderr.take().context("stderr yok")?;

        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let pending: Pending = Arc::default();

        // Yazıcı görev.
        tokio::spawn(async move {
            while let Some(body) = rx.recv().await {
                let header = format!("Content-Length: {}\r\n\r\n", body.len());
                if stdin.write_all(header.as_bytes()).await.is_err()
                    || stdin.write_all(&body).await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
        });

        // stderr: son satırları sakla (başlatma hatalarını kullanıcıya göstermek için).
        let stderr_tail: Arc<Mutex<std::collections::VecDeque<String>>> = Arc::default();
        {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if std::env::var_os("YILDIRIM_LSP_LOG").is_some() {
                        eprintln!("[{}] {line}", spec.name);
                    }
                    let mut tail = tail.lock();
                    tail.push_back(line);
                    if tail.len() > 20 {
                        tail.pop_front();
                    }
                }
            });
        }

        let client = Arc::new(Self {
            spec,
            root: root.clone(),
            outgoing: tx.clone(),
            pending: pending.clone(),
            next_id: AtomicI64::new(1),
            capabilities: Mutex::new(ServerCapabilities::default()),
        });

        // Okuyucu görev.
        {
            let events = events.clone();
            let root = root.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_message(&mut reader).await {
                        Ok(Some(message)) => dispatch(spec, &root, message, &pending, &tx, &events),
                        Ok(None) | Err(_) => break,
                    }
                }
                // Bekleyen tüm istekleri hata ile sonlandır.
                for (_, sender) in pending.lock().drain() {
                    let _ = sender.send(Err("dil sunucusu kapandı".into()));
                }
                let _ = child.kill().await;
                let _ = events.send(LspEvent::Exited {
                    server: spec.name,
                    root,
                });
            });
        }

        let root_uri = path_to_uri(&root);
        let folder_name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "proje".into());
        let init_params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "Yildirim", "version": env!("CARGO_PKG_VERSION") },
            "locale": "tr",
            "rootPath": root.to_string_lossy(),
            "rootUri": root_uri.as_str(),
            "workspaceFolders": [{ "uri": root_uri.as_str(), "name": folder_name }],
            "initializationOptions": initialization_options(spec),
            "capabilities": {
                "workspace": {
                    "configuration": true,
                    "workspaceFolders": true,
                    "applyEdit": false,
                    "didChangeConfiguration": { "dynamicRegistration": false }
                },
                "textDocument": {
                    "synchronization": { "didSave": true, "willSave": false, "dynamicRegistration": false },
                    "completion": {
                        "completionItem": {
                            "snippetSupport": false,
                            "documentationFormat": ["markdown", "plaintext"],
                            "deprecatedSupport": true,
                            "insertReplaceSupport": true,
                            "labelDetailsSupport": true,
                            "resolveSupport": { "properties": ["documentation", "detail"] }
                        },
                        "contextSupport": true
                    },
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "definition": { "linkSupport": true },
                    "typeDefinition": { "linkSupport": true },
                    "implementation": { "linkSupport": true },
                    "references": {},
                    "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                    "formatting": {},
                    "rangeFormatting": {},
                    "rename": { "prepareSupport": false },
                    "codeAction": {
                        "codeActionLiteralSupport": {
                            "codeActionKind": { "valueSet": ["quickfix", "refactor", "source"] }
                        }
                    },
                    "publishDiagnostics": { "relatedInformation": true, "versionSupport": false },
                    "signatureHelp": {
                        "signatureInformation": { "documentationFormat": ["markdown", "plaintext"] }
                    }
                },
                "window": { "workDoneProgress": true, "showMessage": {} },
                "general": { "positionEncodings": ["utf-16"] }
            }
        });

        let result = match tokio::time::timeout(
            Duration::from_secs(60),
            client.request_raw("initialize", init_params),
        )
        .await
        {
            Ok(Ok(result)) => result,
            other => {
                // Sürecin stderr çıktısının gelmesi için kısa bir süre bekle.
                tokio::time::sleep(Duration::from_millis(150)).await;
                let tail: Vec<String> = stderr_tail
                    .lock()
                    .iter()
                    .filter(|l| !l.trim().is_empty())
                    .cloned()
                    .collect();
                let reason = match other {
                    Err(_) => "initialize zaman aşımı".to_string(),
                    Ok(Err(e)) => e.to_string(),
                    Ok(Ok(_)) => unreachable!(),
                };
                let detail = tail.last().cloned().unwrap_or(reason);
                return Err(anyhow!(
                    "{}: {detail}\nKurulum: {}",
                    spec.name,
                    spec.install_hint
                ));
            }
        };

        if let Some(caps) = result.get("capabilities") {
            if let Ok(caps) = serde_json::from_value::<ServerCapabilities>(caps.clone()) {
                *client.capabilities.lock() = caps;
            }
        }
        client.notify_raw("initialized", json!({}));
        Ok(client)
    }

    pub fn capabilities(&self) -> ServerCapabilities {
        self.capabilities.lock().clone()
    }

    /// Ham JSON-RPC isteği. Dönen future tokio bağlamı gerektirmez.
    pub fn request_raw(
        &self,
        method: &str,
        params: Value,
    ) -> impl std::future::Future<Output = Result<Value>> + Send + 'static + use<> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id, tx);
        let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let sent = self.outgoing.send(body.to_string().into_bytes()).is_ok();
        let method = method.to_string();
        let pending = self.pending.clone();
        let outgoing = self.outgoing.clone();
        // Zaman aşımı sayacı tokio gerektirir; bu yüzden bekleme tokio üzerinde yapılır
        // ve dönen future herhangi bir yürütücüden (GPUI dahil) beklenebilir.
        let inner = async move {
            if !sent {
                pending.lock().remove(&id);
                return Err(anyhow!("dil sunucusu çalışmıyor"));
            }
            match tokio::time::timeout(Duration::from_secs(30), rx).await {
                Ok(Ok(Ok(value))) => Ok(value),
                Ok(Ok(Err(err))) => Err(anyhow!("{method}: {err}")),
                Ok(Err(_)) => Err(anyhow!("{method}: yanıt kanalı kapandı")),
                Err(_) => {
                    pending.lock().remove(&id);
                    let cancel = json!({ "jsonrpc": "2.0", "method": "$/cancelRequest", "params": { "id": id } });
                    let _ = outgoing.send(cancel.to_string().into_bytes());
                    Err(anyhow!("{method}: zaman aşımı"))
                }
            }
        };
        let handle = crate::runtime::spawn(inner);
        async move { handle.await.and_then(|r| r) }
    }

    /// Tipli istek.
    pub fn request<R: Request>(
        &self,
        params: R::Params,
    ) -> impl std::future::Future<Output = Result<R::Result>> + Send + 'static + use<R>
    where
        R::Result: Send + 'static,
    {
        let params = serde_json::to_value(params).unwrap_or(Value::Null);
        let fut = self.request_raw(R::METHOD, params);
        async move {
            let value = fut.await?;
            serde_json::from_value::<R::Result>(value)
                .map_err(|e| anyhow!("{}: geçersiz yanıt: {e}", R::METHOD))
        }
    }

    pub fn notify_raw(&self, method: &str, params: Value) {
        let body = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let _ = self.outgoing.send(body.to_string().into_bytes());
    }

    pub fn notify<N: Notification>(&self, params: N::Params) {
        self.notify_raw(
            N::METHOD,
            serde_json::to_value(params).unwrap_or(Value::Null),
        );
    }

    pub fn shutdown(&self) {
        let fut = self.request_raw("shutdown", Value::Null);
        let outgoing = self.outgoing.clone();
        crate::runtime::handle().spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(2), fut).await;
            let body = json!({ "jsonrpc": "2.0", "method": "exit" });
            let _ = outgoing.send(body.to_string().into_bytes());
        });
    }
}

fn initialization_options(spec: &ServerSpec) -> Value {
    match spec.key {
        "php" => {
            let storage = crate::config::config_dir().join("intelephense");
            json!({ "storagePath": storage, "globalStoragePath": storage })
        }
        "typescript" => json!({ "preferences": { "includeCompletionsForModuleExports": true } }),
        _ => Value::Null,
    }
}

async fn read_message<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            if content_length.is_some() {
                break;
            }
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().ok();
            }
        }
    }
    let len = content_length.unwrap_or(0);
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

fn dispatch(
    spec: &'static ServerSpec,
    root: &Path,
    message: Value,
    pending: &Pending,
    outgoing: &mpsc::UnboundedSender<Vec<u8>>,
    events: &mpsc::UnboundedSender<LspEvent>,
) {
    let method = message.get("method").and_then(Value::as_str);
    let id = message.get("id").cloned();

    match (method, id) {
        // Sunucudan istemciye istek.
        (Some(method), Some(id)) => {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            let result = match method {
                "workspace/configuration" => {
                    let count = params
                        .get("items")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    Value::Array(vec![Value::Null; count])
                }
                "workspace/workspaceFolders" => {
                    let uri = path_to_uri(root);
                    json!([{ "uri": uri.as_str(), "name": root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }])
                }
                "workspace/applyEdit" => json!({ "applied": false }),
                _ => Value::Null,
            };
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result });
            let _ = outgoing.send(reply.to_string().into_bytes());
        }
        // Bildirim.
        (Some(method), None) => {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            match method {
                "textDocument/publishDiagnostics" => {
                    if let Ok(p) =
                        serde_json::from_value::<lsp_types::PublishDiagnosticsParams>(params)
                    {
                        if let Some(path) = uri_to_path(&p.uri) {
                            let _ = events.send(LspEvent::Diagnostics {
                                path,
                                diagnostics: p.diagnostics,
                            });
                        }
                    }
                }
                "$/progress" => {
                    let value = params.get("value").cloned().unwrap_or(Value::Null);
                    let kind = value.get("kind").and_then(Value::as_str).unwrap_or("");
                    let title = value
                        .get("title")
                        .or_else(|| value.get("message"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let _ = events.send(LspEvent::Progress {
                        server: spec.name,
                        title,
                        done: kind == "end",
                    });
                }
                "window/showMessage" => {
                    let kind = params.get("type").and_then(Value::as_i64).unwrap_or(4);
                    let text = params
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if kind <= 2 && !text.is_empty() {
                        let _ = events.send(LspEvent::Message {
                            server: spec.name,
                            error: kind == 1,
                            text,
                        });
                    }
                }
                _ => {}
            }
        }
        // Yanıt.
        (None, Some(id)) => {
            let Some(id) = id.as_i64() else { return };
            if let Some(sender) = pending.lock().remove(&id) {
                if let Some(error) = message.get("error") {
                    let text = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("bilinmeyen hata");
                    let _ = sender.send(Err(text.to_string()));
                } else {
                    let _ = sender.send(Ok(message.get("result").cloned().unwrap_or(Value::Null)));
                }
            }
        }
        (None, None) => {}
    }
}

pub type ClientFuture = Shared<BoxFuture<'static, Result<Arc<LspClient>, String>>>;

/// Proje başına dil sunucularını yönetir.
pub struct LspManager {
    clients: HashMap<(&'static str, PathBuf), ClientFuture>,
    events: mpsc::UnboundedSender<LspEvent>,
}

/// Bir sunucunun kullanıcıya gösterilecek durumu.
#[derive(Clone, Debug)]
pub enum ServerStatus {
    Starting,
    Ready,
    Missing { hint: &'static str },
    Failed(String),
}

impl LspManager {
    pub fn new(events: mpsc::UnboundedSender<LspEvent>) -> Self {
        Self {
            clients: HashMap::new(),
            events,
        }
    }

    /// Dosya için uygun sunucuyu (gerekirse başlatarak) döndürür.
    pub fn client_for(
        &mut self,
        language: LanguageInfo,
        root: &Path,
    ) -> Option<Result<ClientFuture, &'static ServerSpec>> {
        let key = language.server?;
        let spec = servers::spec(key)?;
        let map_key = (key, root.to_path_buf());
        if let Some(fut) = self.clients.get(&map_key) {
            return Some(Ok(fut.clone()));
        }
        let Some(executable) = crate::env::find_executable(spec.command) else {
            return Some(Err(spec));
        };
        let events = self.events.clone();
        let root = root.to_path_buf();
        let fut = crate::runtime::spawn(LspClient::start(spec, executable, root, events));
        let shared: ClientFuture = async move {
            match fut.await {
                Ok(Ok(client)) => Ok(client),
                Ok(Err(err)) => Err(format!("{err:#}")),
                Err(err) => Err(format!("{err:#}")),
            }
        }
        .boxed()
        .shared();
        self.clients.insert(map_key, shared.clone());
        Some(Ok(shared))
    }

    /// Kapanan sunucuyu unutur; bir sonraki dosya açılışında yeniden başlatılır.
    pub fn forget(&mut self, server_name: &str, root: &Path) {
        self.clients.retain(|(key, r), _| {
            !(r == root && servers::spec(key).is_some_and(|s| s.name == server_name))
        });
    }

    pub fn status(&self) -> Vec<(&'static str, ServerStatus)> {
        self.clients
            .iter()
            .map(|((key, _), fut)| {
                let name = servers::spec(key).map(|s| s.name).unwrap_or(key);
                let status = match fut.peek() {
                    None => ServerStatus::Starting,
                    Some(Ok(_)) => ServerStatus::Ready,
                    Some(Err(e)) => ServerStatus::Failed(e.clone()),
                };
                (name, status)
            })
            .collect()
    }

    /// Bir projenin tüm hazır istemcileri.
    pub fn ready_clients(&self) -> Vec<Arc<LspClient>> {
        self.clients
            .values()
            .filter_map(|f| f.peek().and_then(|r| r.as_ref().ok()).cloned())
            .collect()
    }

    pub fn shutdown_all(&mut self) {
        for client in self.ready_clients() {
            client.shutdown();
        }
        self.clients.clear();
    }
}

// --- URI yardımcıları -------------------------------------------------------

/// Dosya yolunu `file://` URI'sine çevirir (ASCII dışı karakterler yüzde kodlanır).
pub fn path_to_uri(path: &Path) -> Uri {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut s = String::from("file://");
    if !raw.starts_with('/') {
        s.push('/');
    }
    for b in raw.bytes() {
        let keep =
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':');
        if keep {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    Uri::from_str(&s).unwrap_or_else(|_| Uri::from_str("file:///").expect("geçerli URI"))
}

/// `file://` URI'sini dosya yoluna çevirir.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let s = uri.as_str();
    let rest = s.strip_prefix("file://")?;
    let decoded = percent_decode(rest);
    #[cfg(windows)]
    {
        let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
        return Some(PathBuf::from(trimmed.replace('/', "\\")));
    }
    #[cfg(not(windows))]
    Some(PathBuf::from(decoded))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_roundtrip_with_turkish_chars() {
        #[cfg(not(windows))]
        let (p, prefix) = (
            PathBuf::from("/Users/ali/Desktop/yıldırım/src/main.rs"),
            "file:///Users/ali/Desktop/y%C4%B1",
        );
        #[cfg(windows)]
        let (p, prefix) = (
            PathBuf::from(r"C:\Users\ali\Desktop\yıldırım\src\main.rs"),
            "file:///C:/Users/ali/Desktop/y%C4%B1",
        );
        let uri = path_to_uri(&p);
        assert!(uri.as_str().starts_with(prefix), "{}", uri.as_str());
        assert_eq!(uri_to_path(&uri).unwrap(), p);
    }
}
