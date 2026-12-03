//! Tokio çalışma zamanı köprüsü.
//!
//! GPUI kendi yürütücüsünü kullanır; veritabanı sürücüleri ve LSP süreçleri ise
//! tokio ister. Tüm G/Ç işleri bu tek, paylaşılan tokio çalışma zamanında koşar ve
//! sonuçları GPUI görevlerinden `await` edilebilen bir future olarak döner.

use std::future::Future;
use std::sync::LazyLock;

use anyhow::anyhow;

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("yildirim-io")
        .enable_all()
        .build()
        .expect("tokio çalışma zamanı başlatılamadı")
});

/// Bir future'ı tokio üzerinde çalıştırır; dönen future herhangi bir yürütücüden
/// (ör. GPUI) beklenebilir.
pub fn spawn<F>(future: F) -> impl Future<Output = anyhow::Result<F::Output>> + Send + 'static
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let handle = RUNTIME.spawn(future);
    async move {
        handle
            .await
            .map_err(|e| anyhow!("arka plan görevi çöktü: {e}"))
    }
}

/// Engelleyici bir işi tokio'nun blocking havuzunda çalıştırır.
pub fn spawn_blocking<F, T>(f: F) -> impl Future<Output = anyhow::Result<T>> + Send + 'static
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let handle = RUNTIME.spawn_blocking(f);
    async move {
        handle
            .await
            .map_err(|e| anyhow!("arka plan görevi çöktü: {e}"))
    }
}

/// Tokio bağlamına ihtiyaç duyan senkron kod için çalışma zamanı tutamacı.
pub fn handle() -> tokio::runtime::Handle {
    RUNTIME.handle().clone()
}
