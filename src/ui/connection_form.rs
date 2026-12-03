//! Bağlantı ekleme / düzenleme formu (bir diyalog içinde gösterilir).

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::form::{Field, Form};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _,
    PathPromptOptions, Render, SharedString, Styled as _, Window, div, px,
};

use crate::app_state::{AppState, flatten};
use crate::db::{ConnectionConfig, Driver, Environment, SslMode, test_connection};
use crate::runtime;

pub enum ConnectionFormEvent {
    Saved(ConnectionConfig),
}

pub struct ConnectionForm {
    id: String,
    is_new: bool,
    driver: Driver,
    ssl: SslMode,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    database: Entity<InputState>,
    group: Entity<InputState>,
    ssh_enabled: bool,
    ssh_host: Entity<InputState>,
    ssh_user: Entity<InputState>,
    ssh_port: Entity<InputState>,
    ssh_key: Entity<InputState>,
    ssh_sqlite: Entity<InputState>,
    environment: Environment,
    read_only: bool,
    testing: bool,
    test_result: Option<(bool, String)>,
}

impl EventEmitter<ConnectionFormEvent> for ConnectionForm {}

impl ConnectionForm {
    pub fn new(
        existing: Option<ConnectionConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_new = existing.is_none();
        let cfg = existing.unwrap_or_default();
        let input =
            |value: String, placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
                let placeholder = placeholder.to_string();
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .default_value(value)
                })
            };
        let name = input(cfg.name.clone(), "ör. Üretim veritabanı", window, cx);
        let host = input(cfg.host.clone(), "localhost", window, cx);
        let port = input(
            if cfg.port == 0 {
                String::new()
            } else {
                cfg.port.to_string()
            },
            "5432",
            window,
            cx,
        );
        let user = input(cfg.user.clone(), "postgres", window, cx);
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("parola")
                .default_value(cfg.password.clone())
        });
        let database = input(cfg.database.clone(), "", window, cx);
        let group = input(cfg.group.clone().unwrap_or_default(), "ör. Mağaza", window, cx);
        let ssh = cfg.ssh.clone().unwrap_or_default();
        let ssh_host = input(
            ssh.host.clone(),
            "ör. sunucum (~/.ssh/config) veya 1.2.3.4",
            window,
            cx,
        );
        let ssh_user = input(ssh.user.clone(), "(ssh yapılandırmasından)", window, cx);
        let ssh_port = input(
            if ssh.port == 0 {
                String::new()
            } else {
                ssh.port.to_string()
            },
            "22",
            window,
            cx,
        );
        let ssh_key = input(
            ssh.key_path.clone(),
            "~/.ssh/id_ed25519 (boşsa ssh-agent)",
            window,
            cx,
        );
        let ssh_sqlite = input(ssh.sqlite_command.clone(), "sqlite3", window, cx);
        let mut form = Self {
            id: cfg.id.clone(),
            is_new,
            driver: cfg.driver,
            ssl: cfg.ssl,
            name,
            host,
            port,
            user,
            password,
            database,
            group,
            ssh_enabled: cfg.ssh.as_ref().is_some_and(|s| s.is_set()),
            ssh_host,
            ssh_user,
            ssh_port,
            ssh_key,
            ssh_sqlite,
            environment: cfg.environment,
            read_only: cfg.read_only,
            testing: false,
            test_result: None,
        };
        form.update_placeholders(window, cx);
        form
    }

    fn update_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (user, db, port) = match self.driver {
            Driver::Postgres => ("postgres", "postgres", "5432"),
            Driver::MySql => ("root", "(isteğe bağlı)", "3306"),
            Driver::Sqlite => ("", "/yol/veritabani.db", ""),
            Driver::Redis => ("(isteğe bağlı, ACL)", "0", "6379"),
            Driver::MsSql => ("sa", "master", "1433"),
            Driver::RabbitMq => ("guest", "/", "15672 (yönetim API'si)"),
        };
        self.user
            .update(cx, |s, cx| s.set_placeholder(user, window, cx));
        self.database
            .update(cx, |s, cx| s.set_placeholder(db, window, cx));
        self.port
            .update(cx, |s, cx| s.set_placeholder(port, window, cx));
    }

    fn set_driver(&mut self, driver: Driver, window: &mut Window, cx: &mut Context<Self>) {
        let old_default = self.driver.default_port().to_string();
        let current_port = self.port.read(cx).value().to_string();
        if current_port.is_empty() || current_port == old_default {
            let new_port = if driver.default_port() == 0 {
                String::new()
            } else {
                driver.default_port().to_string()
            };
            self.port
                .update(cx, |s, cx| s.set_value(new_port, window, cx));
        }
        if matches!(driver, Driver::Redis | Driver::RabbitMq) && self.ssl == SslMode::Prefer {
            self.ssl = SslMode::Disable;
        }
        self.driver = driver;
        self.test_result = None;
        self.update_placeholders(window, cx);
        cx.notify();
    }

    pub fn to_config(&self, cx: &Context<Self>) -> ConnectionConfig {
        let value = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let port = value(&self.port)
            .trim()
            .parse()
            .unwrap_or(self.driver.default_port());
        ConnectionConfig {
            id: self.id.clone(),
            name: value(&self.name).trim().to_string(),
            driver: self.driver,
            host: value(&self.host).trim().to_string(),
            port,
            user: value(&self.user).trim().to_string(),
            password: value(&self.password),
            database: value(&self.database).trim().to_string(),
            ssl: self.ssl,
            read_only: self.read_only,
            environment: self.environment,
            group: Some(value(&self.group).trim().to_string()).filter(|g| !g.is_empty()),
            ssh: (self.ssh_enabled && !value(&self.ssh_host).trim().is_empty()).then(|| {
                crate::db::ssh::SshConfig {
                    host: value(&self.ssh_host).trim().to_string(),
                    port: value(&self.ssh_port).trim().parse().unwrap_or(0),
                    user: value(&self.ssh_user).trim().to_string(),
                    key_path: value(&self.ssh_key).trim().to_string(),
                    sqlite_command: value(&self.ssh_sqlite).trim().to_string(),
                }
            }),
            imported_from: None,
        }
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        let cfg = self.to_config(cx);
        self.testing = true;
        self.test_result = None;
        cx.notify();
        let fut = runtime::spawn(async move { test_connection(&cfg).await });
        cx.spawn(async move |this, cx| {
            let result = flatten(fut.await);
            this.update(cx, |this, cx| {
                this.testing = false;
                this.test_result = Some(match result {
                    Ok(version) => (true, version),
                    Err(err) => (false, format!("{err:#}")),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = self.to_config(cx);
        if cfg.driver == Driver::Sqlite && cfg.database.is_empty() {
            self.test_result = Some((false, "SQLite için dosya yolu gerekli.".into()));
            cx.notify();
            return;
        }
        let saved = cfg.clone();
        AppState::update_config(cx, move |config| {
            if let Some(existing) = config.connections.iter_mut().find(|c| c.id == cfg.id) {
                *existing = cfg;
            } else {
                config.connections.push(cfg);
            }
        });
        let db = AppState::db(cx);
        let id = saved.id.clone();
        // Ayarlar değiştiyse eski oturumlar geçersizdir.
        cx.background_spawn(runtime::spawn(
            async move { db.close_matching(&id, None).await },
        ))
        .detach();
        cx.emit(ConnectionFormEvent::Saved(saved));
        window.close_dialog(cx);
    }

    fn pick_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("SQLite veritabanı dosyası seçin".into()),
        });
        let database = self.database.clone();
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            cx.update(|window, cx| {
                database.update(cx, |s, cx| {
                    s.set_value(path.to_string_lossy().into_owned(), window, cx)
                });
            })
            .ok();
        })
        .detach();
    }
}

impl Render for ConnectionForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let driver = self.driver;
        let is_file = driver == Driver::Sqlite;

        let driver_buttons = h_flex()
            .gap_1()
            .flex_wrap()
            .children(Driver::ALL.iter().map(|d| {
                let d = *d;
                Button::new(SharedString::from(format!("driver-{d:?}")))
                    .small()
                    .label(d.label())
                    .icon(Icon::new(Lucide::Database))
                    .selected(d == driver)
                    .when_selected_primary(d == driver)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.set_driver(d, window, cx)),
                    )
            }));

        let ssl_buttons = h_flex().gap_1().children(SslMode::ALL.iter().map(|m| {
            let m = *m;
            Button::new(SharedString::from(format!("ssl-{m:?}")))
                .xsmall()
                .label(m.label())
                .selected(m == self.ssl)
                .when_selected_primary(m == self.ssl)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ssl = m;
                    cx.notify();
                }))
        }));

        let env_buttons = h_flex().gap_1().children(Environment::ALL.iter().map(|e| {
            let e = *e;
            Button::new(SharedString::from(format!("env-{e:?}")))
                .xsmall()
                .label(e.display())
                .selected(e == self.environment)
                .when_selected_primary(e == self.environment)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.environment = e;
                    if e.is_prod() {
                        this.read_only = true;
                    }
                    cx.notify();
                }))
        }));
        let read_only = self.read_only;

        let mut form = Form::new()
            .columns(2)
            .child(Field::new().label("Ad").child(Input::new(&self.name)))
            .child(Field::new().label("Proje").child(Input::new(&self.group)))
            .child(Field::new().label("Ortam").col_span(2).child(env_buttons))
            .child(
                Field::new().label_indent(false).col_span(2).child(
                    gpui_kit::component::switch::Switch::new("read-only")
                        .label("Salt okunur (yazma ifadelerini engelle)")
                        .checked(read_only)
                        .on_change(cx.listener(|this, value: &bool, _, cx| {
                            this.read_only = *value;
                            cx.notify();
                        })),
                ),
            );
        if is_file {
            form = form.child(
                Field::new().label("Dosya").col_span(2).child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.database)))
                        .child(Button::new("pick-file").small().label("Seç…").on_click(
                            cx.listener(|this, _, window, cx| this.pick_file(window, cx)),
                        )),
                ),
            );
        } else {
            form = form
                .child(Field::new().label("Sunucu").child(Input::new(&self.host)))
                .child(Field::new().label("Port").child(Input::new(&self.port)))
                .child(
                    Field::new()
                        .label("Kullanıcı")
                        .child(Input::new(&self.user)),
                )
                .child(
                    Field::new()
                        .label("Parola")
                        .child(Input::new(&self.password).mask_toggle()),
                )
                .child(
                    Field::new()
                        .label(match driver {
                            Driver::Redis => "Veritabanı numarası",
                            Driver::RabbitMq => "Sanal sunucu (vhost)",
                            _ => "Veritabanı",
                        })
                        .col_span(2)
                        .child(Input::new(&self.database)),
                )
                .child(
                    Field::new()
                        .label("SSL / TLS")
                        .col_span(2)
                        .child(ssl_buttons),
                );
        }

        let ssh_enabled = self.ssh_enabled;
        form = form.child(
            Field::new().label_indent(false).col_span(2).child(
                gpui_kit::component::switch::Switch::new("ssh-enabled")
                    .label(if is_file {
                        "Sunucudaki dosyaya SSH ile eriş (salt okunur)"
                    } else {
                        "SSH tüneli üzerinden bağlan"
                    })
                    .checked(ssh_enabled)
                    .on_change(cx.listener(|this, value: &bool, _, cx| {
                        this.ssh_enabled = *value;
                        cx.notify();
                    })),
            ),
        );
        if ssh_enabled {
            form = form
                .child(
                    Field::new()
                        .label("SSH sunucusu")
                        .child(Input::new(&self.ssh_host)),
                )
                .child(
                    Field::new()
                        .label("SSH kullanıcısı")
                        .child(Input::new(&self.ssh_user)),
                )
                .child(
                    Field::new()
                        .label("SSH portu")
                        .child(Input::new(&self.ssh_port)),
                )
                .child(
                    Field::new()
                        .label("Anahtar dosyası")
                        .child(Input::new(&self.ssh_key)),
                );
            if is_file {
                form = form.child(
                    Field::new()
                        .label("Sunucudaki sqlite komutu")
                        .col_span(2)
                        .child(Input::new(&self.ssh_sqlite)),
                );
            }
        }

        let status = match (&self.testing, &self.test_result) {
            (true, _) => Some((
                theme.muted_foreground,
                Lucide::LoaderCircle,
                "Bağlanılıyor…".to_string(),
            )),
            (false, Some((true, msg))) => Some((
                theme.success,
                Lucide::CircleCheck,
                format!("Bağlantı başarılı — {msg}"),
            )),
            (false, Some((false, msg))) => Some((theme.danger, Lucide::CircleX, msg.clone())),
            _ => None,
        };

        v_flex()
            .gap_4()
            .w_full()
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Sürücü"),
                    )
                    .child(driver_buttons),
            )
            .child(form)
            .children(status.map(|(color, icon, text)| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .p_2()
                    .rounded(theme.radius)
                    .bg(color.opacity(0.08))
                    .text_color(color)
                    .text_sm()
                    .child(Icon::new(icon).size_4().flex_shrink_0())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .max_h(px(120.))
                            .overflow_hidden()
                            .child(text),
                    )
            }))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("test")
                            .label("Bağlantıyı Test Et")
                            .icon(Icon::new(Lucide::PlugZap))
                            .loading(self.testing)
                            .disabled(self.testing)
                            .on_click(cx.listener(|this, _, _, cx| this.test(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel")
                            .ghost()
                            .label("İptal")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("save")
                            .primary()
                            .label(if self.is_new { "Ekle" } else { "Kaydet" })
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}

trait SelectedPrimary {
    fn when_selected_primary(self, selected: bool) -> Self;
}

impl SelectedPrimary for Button {
    fn when_selected_primary(self, selected: bool) -> Self {
        if selected {
            self.primary()
        } else {
            self.outline()
        }
    }
}
