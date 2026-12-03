<p align="center">
  <img src="assets/icon.png" width="112" alt="Yıldırım" />
</p>

<h1 align="center">Yıldırım</h1>

<p align="center">
  <b>Veritabanı istemcisi + çok dilli kod editörü, tek uygulamada.</b><br/>
  DataGrip'in veritabanı araçları ile PhpStorm / WebStorm / GoLand'in kod deneyimini birleştiren,<br/>
  tamamen <b>Rust</b> ile yazılmış, yerel (native) bir macOS ve Windows uygulaması.
</p>

<p align="center">
  <a href="#kurulum">Kurulum</a> ·
  <a href="#özellikler">Özellikler</a> ·
  <a href="#kısayollar">Kısayollar</a> ·
  <a href="CONTRIBUTING.md">Katkıda bulun</a> ·
  <a href="#english">English</a>
</p>

![SQL konsolu](docs/screenshots/console.png)

## Neden Yıldırım?

- **Tek pencere:** Kodunu yazarken ayrı bir veritabanı aracına geçmene gerek yok. Proje ağacı, editör, SQL konsolu ve tablo verisi yan yana.
- **Gerçekten yerel:** Arayüz, [Zed](https://zed.dev) editörünün GPU hızlandırmalı çizim motoru [GPUI](https://www.gpui.rs) ile çizilir. Electron yok, web görünümü yok. Hızlı açılır, az bellek kullanır.
- **Saf Rust:** Veritabanı sürücülerinden dil sunucusu istemcisine kadar her şey Rust.
- **Açık kaynak:** MIT veya Apache-2.0 lisansı. Katkılarınızı bekliyoruz.

## Özellikler

### Veritabanı (DataGrip tarafı)

| Sürücü | Gezgin | Konsol | Tablo düzenleme | Notlar |
|---|---|---|---|---|
| **PostgreSQL** | veritabanı → şema → tablo/görünüm/rutin → sütun/indeks/FK | SQL, iptal | ✓ | SSL (prefer/require), DDL üretimi |
| **MySQL / MariaDB** | veritabanı → tablo/görünüm/rutin | SQL, iptal (`KILL QUERY`) | ✓ | SSL, `SHOW CREATE` |
| **SQL Server** | veritabanı → şema → tablo/görünüm/prosedür | T-SQL, `GO` ayırıcı | ✓ (`OFFSET … FETCH`) | TLS, Unicode (`N''`) |
| **SQLite** | tablo/görünüm | SQL, iptal | ✓ | dosya seçici |
| **Redis** | db0…db15 → anahtarlar (türe göre) | Redis komutları | — | hash/list/set/zset/stream görüntüleyici, TTL |
| **RabbitMQ** | vhost → kuyruklar / exchange'ler | `queues`, `get`, `publish`, `purge`… | — | yönetim API'si (15672), mesajlara kuyruktan düşürmeden bakma |

- **SQL konsolu:** `⌘↵` imleçteki ifadeyi, `⌘⇧↵` tümünü çalıştırır; çoklu sonuç sekmeleri, çıktı günlüğü, sorgu geçmişi, SQL biçimlendirme
- **Şemaya duyarlı otomatik tamamlama:** tablolar, sütunlar, `takma_ad.` çözümleme, anahtar sözcükler
- **Sanal kaydırmalı sonuç ızgarası:** sıralama, NULL gösterimi, hücre/satır/tümünü CSV, TSV, JSON veya `INSERT` olarak kopyalama, CSV/JSON dışa aktarma
- **Tablo düzenleyici:** `WHERE` / `ORDER BY` filtresi, sayfalama, toplam satır sayısı, hücre düzenleme, satır ekleme/silme. Değişiklikler önizlenip **tek bir işlemde (transaction)** gönderilir.
- **DDL görüntüleme**, `SELECT` şablonu, bağlantı test etme, bağlantıyı çoğaltma

### Projeler ve ortamlar

Her proje (ör. **Mağaza**) gezginde bir klasördür: **Kod** (proje klasörü) + ortamlarına göre sıralanmış veritabanları:

- 🟢 **LOCAL** — docker / localhost
- 🟡 **TEST** — test, staging, QA
- 🔴 **PROD** — canlı ortam; varsayılan olarak **salt okunur**

Projeler arayüzden (bağlantı formundaki *Proje* ve *Ortam* alanları) ya da `~/Library/Application Support/Yildirim/projeler/<proje>.json` dosyasıyla tanımlanır (Windows: `%APPDATA%\Yildirim\projeler`). Her proje kendi dosyasındadır; araçlar ve betikler birbirinin ayarını ezmeden proje ekleyebilir:

```json
{
  "name": "Mağaza",
  "path": "/Users/ben/kod/magaza",
  "connections": [
    { "name": "Mağaza yerel", "environment": "local", "driver": "Postgres",
      "host": "localhost", "port": 5432, "user": "postgres", "password": "…", "database": "magaza" },
    { "name": "Mağaza test", "environment": "test", "driver": "MySql",
      "host": "test.ornek.com", "port": 3306, "user": "app", "password": "…", "database": "magaza" },
    { "name": "Mağaza canlı", "environment": "prod", "driver": "Postgres", "ssl": "Require",
      "host": "db.ornek.com", "port": 5432, "user": "readonly", "password": "…", "database": "magaza" }
  ]
}
```

`driver`: `Postgres`, `MySql`, `MsSql`, `Sqlite`, `Redis`, `RabbitMq` · `environment`: `local`, `test`, `prod` · `ssl`: `Disable`, `Prefer`, `Require`. Prod bağlantılar `"read_only": false` yazılmadıkça salt okunurdur. Sürücü adları küçük harfle de yazılabilir (`postgres`, `mysql`, `sqlite`…).

**SSH üzerinden erişim.** Yalnızca sunucu üzerinden erişilebilen (bastion, iç ağ, `127.0.0.1`'e bağlı) veritabanları için bağlantıya `ssh` ekleyin. Sistemin `ssh` istemcisi kullanıldığı için `~/.ssh/config` takma adları, anahtarlar ve ssh-agent olduğu gibi çalışır:

```json
{ "name": "Mağaza canlı", "environment": "prod", "driver": "MySql",
  "host": "127.0.0.1", "port": 3306, "user": "…", "password": "…", "database": "magaza",
  "ssh": { "host": "magaza-sunucu", "user": "deploy", "key_path": "~/.ssh/id_ed25519" } }
```

`host`/`port`, SSH sunucusundan görülen veritabanı adresidir. **SQLite + `ssh`**: `database` sunucudaki dosya yoludur; sorgular sunucuda `sqlite3 -readonly` ile çalışır, hiçbir şey yazılamaz (başka bir komut için `"sqlite_command"`). SSH etkileşimsizdir (`BatchMode`); anahtar parolalıysa ssh-agent'a ekleyin, yeni sunucuları bir kez terminalden `ssh <sunucu>` ile onaylayın.

### Canlı sunucu güvenliği

- **Salt okunur mod:** PostgreSQL ve MySQL'de oturum sunucu tarafında salt okunur açılır; ayrıca tüm sürücülerde yazma ifadeleri (`UPDATE`, `DELETE`, `DROP`, `WITH … DELETE`, `EXPLAIN ANALYZE DELETE`, Redis `SET`/`DEL`/`FLUSHDB`, RabbitMQ `purge`/`publish`…) uygulama tarafında engellenir; tablo düzenleme kapanır.
- **Canlıda yazma onayı:** salt okunur olmayan bir prod bağlantısında konsoldan `INSERT`/`UPDATE`/`DELETE` gibi bir yazma ifadesi çalıştırılınca önce ifadeler gösterilip onay istenir (varsayılan düğme *Vazgeç*); okuma sorguları sorulmadan çalışır. Tablo düzenlemelerinin gönderim penceresi de **CANLI** diye işaretlenir.
- **Bağlantı yönetimi:** gezgin/tablo oturumları 10 dakika boşta kalırsa kapatılır; konsol sekmesi kapanınca çalışan sorgu **iptal edilip** bağlantı kapatılır; uygulama kapanırken bağlantılar sunucuya haber verilerek (`COM_QUIT`, `Terminate`) kapatılır.
- **Kopan bağlantılar:** TCP keepalive (60 sn) açıktır; kopan oturum bir sonraki istekte otomatik yeniden açılır.
- **SSH tüneli:** oturumla birlikte açılır ve kapanır; arkada süreç bırakmaz. Canlıya bağlanmak için mümkünse yalnız `SELECT` yetkili ayrı bir kullanıcı kullanın.
- Tablo değişiklikleri önizlenir ve tek bir işlemde (transaction) gönderilir; hata olursa tümü geri alınır.

### Kod (PhpStorm / WebStorm / GoLand tarafı)

- Tree-sitter ile sözdizimi renklendirme: Go, PHP, TypeScript/TSX, JavaScript, Rust, Python, SQL, HTML, CSS, JSON, YAML, TOML, Markdown, Bash
- **Dil sunucusu (LSP) desteği:** otomatik tamamlama, üzerine gelince belge gösterme (hover), `⌘`-tık ile tanıma gitme (başka dosyaya da), hata/uyarı işaretleri, **Sorunlar** paneli, kullanımları bulma, kod biçimlendirme

  | Dil | Dil sunucusu | Kurulum |
  |---|---|---|
  | Go | gopls | `go install golang.org/x/tools/gopls@latest` |
  | PHP | intelephense | `npm install -g intelephense` |
  | TypeScript / JavaScript | typescript-language-server | `npm install -g typescript-language-server typescript` |
  | Rust | rust-analyzer | `rustup component add rust-analyzer` |
  | Python | pyright | `npm install -g pyright` |
  | HTML / CSS / JSON | vscode-langservers-extracted | `npm install -g vscode-langservers-extracted` |

  Sunucu kurulu değilse Yıldırım kurulum komutunu gösterir. Kurulu sunucular giriş kabuğunun `PATH`'inden bulunur (`~/go/bin` dahil).
- Proje ağacı: git durumuna göre renklendirme, yeni dosya/klasör, yeniden adlandırma, çöp kutusuna taşıma, Finder'da gösterme
- `⌘P` ile bulanık dosya arama, `⌘⇧F` ile projede metin/regex arama
- **Entegre terminal** (`Ctrl+\``): Alacritty çekirdeği, 256 renk / truecolor, birden çok terminal, proje klasöründe açılır
- Diskte değişen dosyaları otomatik yeniden yükleme, kaydedilmemiş değişiklik uyarısı
- Açık ve koyu tema

![LSP ve sorunlar paneli](docs/screenshots/lsp.png)

![SQL Server gezgini ve tablo düzenleyici](docs/screenshots/mssql.png)

## Kurulum

### Hazır paketler

GitHub Actions her derlemede macOS (`.dmg`) ve Windows (`.exe`) paketlerini üretir. Bunları **Actions → son çalışma → Artifacts** bölümünden indirebilirsiniz.

### Kaynaktan derleme

Gereksinimler: [rustup](https://rustup.rs). Doğru Rust sürümü `rust-toolchain.toml` sayesinde otomatik kurulur. macOS'ta Xcode komut satırı araçları da gerekir.

```sh
git clone https://github.com/Ozdal97/yildirim
cd yildirim
cargo run --release              # çalıştır
script/bundle-macos.sh --dmg     # macOS: dist/Yıldırım.app ve .dmg üret
```

Windows'ta `cargo build --release` komutu `target\release\yildirim.exe` dosyasını üretir.

## Kısayollar

macOS'ta `⌘`, Windows'ta `Ctrl` kullanılır.

| Kısayol | Eylem |
|---|---|
| `⌘O` | Klasör aç |
| `⌘P` / `⌘⇧O` | Dosyaya git |
| `⌘⇧F` | Dosyalarda ara |
| `⌘S` / `⌘⌥S` | Kaydet / tümünü kaydet |
| `⌘W` | Sekmeyi kapat |
| `⌘↵` / `⌘⇧↵` | İfadeyi / tümünü çalıştır |
| `⌘.` | Sorguyu iptal et |
| `⌘⌥L` / `⇧⌥F` | Kodu / SQL'i biçimlendir |
| `⌘`-tık | Tanıma git |
| `⌥F7` / `⇧F12` | Kullanımları bul |
| `⌘L` / `Ctrl+G` | Satıra git |
| `⌘1` / `⌘2` / `⌘J` | Proje / Veritabanı / alt panel |
| `⌘⇧N` | Yeni konsol |
| `Ctrl+\`` / `⌥F12` | Terminal aç/kapat |
| `Ctrl+⇧+\`` | Yeni terminal |
| `F5` | Yenile |

## Mimari

```
src/
├── db/            Sürücüler (tokio-postgres, mysql_async, tiberius, rusqlite, redis, RabbitMQ HTTP)
│   ├── introspect.rs   Şema keşfi ve DDL
│   ├── guard.rs        Salt okunur bağlantılarda yazma denetimi
│   └── split.rs        SQL ifadelerini bölme (tırnak, yorum, $$, GO)
├── lsp/           JSON-RPC dil sunucusu istemcisi ve editör sağlayıcıları
├── ui/            GPUI görünümleri (çalışma alanı, paneller, konsol, ızgara, terminal…)
├── project.rs     Dosya ağacı, arama, git
├── runtime.rs     GPUI ↔ tokio köprüsü
└── config.rs      Ayarlar ve sorgu geçmişi
```

Ayarlar macOS'ta `~/Library/Application Support/Yildirim`, Windows'ta `%APPDATA%\Yildirim` altında tutulur.

## Bilinen kısıtlar ve yol haritası

- Bağlantı parolaları ayar/proje dosyalarında (yalnızca kullanıcının okuyabileceği izinlerle) saklanır. **Sistem anahtar zincirine (Keychain / Credential Manager) taşınacak — öncelikli.**
- Henüz yok: git arayüzü (diff/commit), hata ayıklayıcı, yeniden adlandırma (rename) refactoring, terminalde fareyle seçim/kopyalama
- SQL Server ve Redis'te çalışan sorgu iptal edilemiyor
- Planlanan sürücüler: MongoDB, ClickHouse, Oracle, Kafka
- Windows derlemesi CI'da üretiliyor, gerçek kullanımda daha fazla test edilmesi gerekiyor

Bu maddelerden birini üstlenmek isterseniz bir issue açın. Ayrıntılar için [CONTRIBUTING.md](CONTRIBUTING.md).

## Lisans

[MIT](LICENSE-MIT) veya [Apache-2.0](LICENSE-APACHE), hangisini isterseniz. Yıldırım, Apache-2.0 lisanslı [GPUI](https://github.com/zed-industries/zed) ve [GPUI Kit](https://github.com/longbridge/gpui-kit) üzerine kuruludur.

Yıldırım bağımsız bir açık kaynak projedir. JetBrains'in veya ürünlerinin (DataGrip, PhpStorm, WebStorm, GoLand) bir parçası değildir ve onlarla bağlantısı yoktur.

---

## English

**Yıldırım** ("lightning" in Turkish) is a native, GPU-accelerated database client and polyglot code editor written entirely in Rust on top of GPUI. It combines a DataGrip-style database workflow (PostgreSQL, MySQL/MariaDB, SQL Server, SQLite, Redis, RabbitMQ: explorer, query console, schema-aware completion, editable data grid, DDL) with an LSP-powered code editor for Go, PHP, TypeScript/JavaScript, Rust and Python in a single window, on macOS and Windows.

Build with `cargo run --release` (the toolchain is pinned in `rust-toolchain.toml`). The UI is currently in Turkish; contributions are welcome, including translations. See [CONTRIBUTING.md](CONTRIBUTING.md). Dual-licensed under MIT or Apache-2.0.
