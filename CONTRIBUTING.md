# Yıldırım'a katkıda bulunmak

Katkılarınız için teşekkürler! Hata bildirimleri, özellik önerileri, belgeler, çeviriler ve kod katkıları memnuniyetle karşılanır.

## Başlarken

```sh
git clone https://github.com/Ozdal97/yildirim
cd yildirim
cargo run            # geliştirme derlemesi
cargo test           # birim testleri + SQLite entegrasyon testi
```

`rust-toolchain.toml` doğru Rust sürümünü otomatik kurar (GPUI güncel bir derleyici ister). İlk derleme birkaç dakika sürer.

## Veritabanı entegrasyon testleri

PostgreSQL, MySQL, SQL Server, Redis ve RabbitMQ testleri yalnızca `YILDIRIM_IT=1` tanımlıysa çalışır ve aşağıdaki geçici konteynerleri bekler:

```sh
docker run -d --rm --name y-pg     -e POSTGRES_PASSWORD=yildirim -e POSTGRES_DB=testdb -p 127.0.0.1:55432:5432 postgres:16-alpine
docker run -d --rm --name y-mysql  -e MYSQL_ROOT_PASSWORD=yildirim -e MYSQL_DATABASE=testdb -p 127.0.0.1:53306:3306 mysql:8.4
docker run -d --rm --name y-redis  -p 127.0.0.1:56379:6379 redis:8
docker run -d --rm --name y-rabbit -p 127.0.0.1:55672:15672 rabbitmq:3-management
docker run -d --rm --name y-mssql  --platform linux/amd64 -e ACCEPT_EULA=Y -e 'MSSQL_SA_PASSWORD=Yildirim!2026' -p 127.0.0.1:51433:1433 mcr.microsoft.com/mssql/server:2022-latest

YILDIRIM_IT=1 cargo test db::
```

## Arayüzü betikle sürmek ve ekran görüntüsü almak

Arayüz değişikliklerini elle tıklamadan denemek için yerleşik bir otomasyon betiği vardır. `snap` adımı için `snapshot` özelliğiyle derleyin:

```sh
YILDIRIM_CONFIG_DIR=/tmp/yildirim-test \
YILDIRIM_AUTOMATION='wait 800;; project ./ornek;; open src/main.rs;; wait 5000;; snap /tmp/a.png;; quit' \
cargo run --features snapshot
```

Desteklenen adımlar: `wait <ms>`, `snap <png>`, `quit`, `project <klasör>`, `open <dosya>`, `goto <satır:sütun>`, `console <bağlantı>|<veritabanı>`, `type <metin>` (`\n` satır sonu), `run`, `table <bağlantı>|<veritabanı>|<şema>|<tablo>`, `rkey <bağlantı>|<db>|<anahtar>`, `dbexpand <etiket/yolu>`, `panel project|db`, `bottom problems|search|usages`, `search <metin>`, `complete`, `format`, `usages`, `save`, `close`, `newconn`, `quickopen`, `theme light|dark`. Ayrıntılar: `src/ui/workspace.rs` sonundaki `automation_step`.

`YILDIRIM_CONFIG_DIR`, gerçek ayarlarınıza dokunmadan ayrı bir ayar klasörü kullanmanızı sağlar. Dil sunucusu günlükleri için `YILDIRIM_LSP_LOG=1` tanımlayın.

## Kod düzeni

- Arayüz [GPUI Kit](https://gpui-kit.com) bileşenleriyle yazılır. Yeni bir API kullanmadan önce kaynağındaki imzaya bakın, tahmin etmeyin.
- Veritabanı ve LSP G/Ç işleri `runtime::spawn` ile tokio üzerinde çalışır. Sonuçlar GPUI görevlerinde `await` edilip `entity.update` ile arayüze aktarılır.
- Yeni bir veritabanı sürücüsü eklemek için:
  1. `src/db/<sürücü>.rs` dosyasında `connect` ve `execute` yazın (değerleri `Option<String>` olarak döndürün).
  2. `Driver` ve `Session` enum'larına ekleyin.
  3. `introspect.rs` içine katalog sorgularını yazın.
  4. `src/db/tests.rs` içine bir entegrasyon testi ekleyin.
- Kullanıcıya görünen metinler Türkçedir. Çok dillilik (i18n) katkılarına açığız.
- Göndermeden önce `cargo fmt`, `cargo clippy` ve `cargo test` çalıştırın.

## Pull request

1. Bir issue açın ya da var olan bir issue'yu üstlendiğinizi yazın.
2. Küçük ve odaklı değişiklikler gönderin. Arayüz değişikliklerine ekran görüntüsü ekleyin.
3. CI'ın (macOS + Windows derlemesi, entegrasyon testleri) geçtiğinden emin olun.
