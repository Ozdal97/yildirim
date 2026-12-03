//! Veritabanı gezgini (DataGrip'teki "Database Explorer").

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::tree::{TreeEvent, TreeItem, TreeState, tree};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Hsla, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Window, div, px, rgb,
};

use crate::app_state::{AppState, flatten};
use crate::db::{ConnectionConfig, DbObject, Driver, Environment, ObjectKind, TableDetails};
use crate::runtime;
use futures::FutureExt as _;

pub enum DbPanelEvent {
    NewConnection,
    OpenProject(std::path::PathBuf),
    EditConnection(String),
    OpenConsole {
        conn_id: String,
        database: Option<String>,
        schema: Option<String>,
        sql: Option<String>,
    },
    OpenTable {
        conn_id: String,
        database: Option<String>,
        schema: String,
        table: String,
        kind: ObjectKind,
    },
    OpenRedisKey {
        conn_id: String,
        database: String,
        key: String,
    },
}

#[derive(Clone, Debug)]
enum NodeKind {
    Connection {
        conn: String,
    },
    Database {
        conn: String,
        db: String,
    },
    Schema {
        conn: String,
        db: String,
        schema: String,
    },
    Group {
        conn: String,
        db: String,
        schema: String,
        kind: ObjectKind,
    },
    Object {
        conn: String,
        db: String,
        schema: String,
        object: DbObject,
    },
    Folder,
    Column {
        primary: bool,
    },
    Index,
    ForeignKey,
    Message {
        error: bool,
    },
    Project {
        name: String,
        path: Option<std::path::PathBuf>,
    },
    Code {
        path: std::path::PathBuf,
    },
}

struct Node {
    label: String,
    detail: Option<String>,
    kind: NodeKind,
    /// `None` = henüz yüklenmedi.
    children: Option<Vec<String>>,
    expandable: bool,
}

pub struct DbPanel {
    tree: Entity<TreeState>,
    nodes: HashMap<String, Node>,
    roots: Vec<String>,
    expanded: HashSet<String>,
    connected: HashSet<String>,
    next_id: u64,
    active_project: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DbPanelEvent> for DbPanel {}

fn driver_color(driver: Driver) -> Hsla {
    match driver {
        Driver::Postgres => rgb(0x5b8def).into(),
        Driver::MySql => rgb(0xf29111).into(),
        Driver::Sqlite => rgb(0x3fb6a8).into(),
        Driver::Redis => rgb(0xe5534b).into(),
        Driver::MsSql => rgb(0xb06fd8).into(),
        Driver::RabbitMq => rgb(0xff7a1a).into(),
    }
}

impl DbPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx));
        let sub = cx.subscribe_in(
            &tree,
            window,
            |this: &mut Self, _, event: &TreeEvent, _window, cx| match event {
                TreeEvent::Expanded(id) => {
                    let id = id.to_string();
                    this.expanded.insert(id.clone());
                    if this
                        .nodes
                        .get(&id)
                        .is_some_and(|n| n.children.is_none() && n.expandable)
                    {
                        this.load(id, cx);
                    }
                }
                TreeEvent::Collapsed(id) => {
                    this.expanded.remove(id.as_ref());
                }
            },
        );
        let mut panel = Self {
            tree,
            nodes: HashMap::new(),
            roots: Vec::new(),
            expanded: HashSet::new(),
            connected: HashSet::new(),
            next_id: 0,
            active_project: None,
            _subscriptions: vec![sub],
        };
        panel.reload_connections(cx);
        panel
    }

    fn new_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}#{}", self.next_id)
    }

    /// Bağlantı listesini ayarlardan yeniden kurar (genişletilmiş durumlar korunur).
    pub fn reload_connections(&mut self, cx: &mut Context<Self>) {
        let config = &AppState::get(cx).config;
        let connections = config.connections.clone();
        let projects = config.projects.clone();

        // 1) Bağlantı düğümlerini güncelle / ekle (açık alt ağaçlar korunur).
        let mut wanted = HashSet::new();
        for conn in &connections {
            let id = format!("conn:{}", conn.id);
            wanted.insert(id.clone());
            if let Some(node) = self.nodes.get_mut(&id) {
                node.label = conn.display_name();
                node.detail = Some(conn.driver.label().into());
            } else {
                self.nodes.insert(
                    id,
                    Node {
                        label: conn.display_name(),
                        detail: Some(conn.driver.label().into()),
                        kind: NodeKind::Connection {
                            conn: conn.id.clone(),
                        },
                        children: None,
                        expandable: true,
                    },
                );
            }
        }
        let stale: Vec<String> = self
            .nodes
            .iter()
            .filter(|(id, n)| {
                matches!(n.kind, NodeKind::Connection { .. }) && !wanted.contains(*id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            self.remove_subtree(&id);
        }
        // 2) Proje düğümlerini yeniden kur (bağlantı düğümlerine dokunmadan).
        let old_projects: Vec<String> = self
            .nodes
            .iter()
            .filter(|(_, n)| matches!(n.kind, NodeKind::Project { .. } | NodeKind::Code { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        for id in old_projects {
            self.nodes.remove(&id);
        }

        let mut groups: std::collections::BTreeMap<
            String,
            (Option<std::path::PathBuf>, Vec<ConnectionConfig>),
        > = Default::default();
        for p in &projects {
            groups.entry(p.name.clone()).or_default().0 = p.path.clone();
        }
        let mut ungrouped = Vec::new();
        for c in &connections {
            match &c.group {
                Some(g) => groups.entry(g.clone()).or_default().1.push(c.clone()),
                None => ungrouped.push(c.clone()),
            }
        }
        let mut names: Vec<String> = groups.keys().cloned().collect();
        if let Some(active) = &self.active_project {
            if let Some(pos) = names.iter().position(|n| n == active) {
                let n = names.remove(pos);
                names.insert(0, n);
            }
        }
        self.roots.clear();
        for name in names {
            let (path, mut conns) = groups.remove(&name).unwrap_or_default();
            conns.sort_by(|a, b| {
                a.environment
                    .cmp(&b.environment)
                    .then(a.display_name().cmp(&b.display_name()))
            });
            let mut children = Vec::new();
            if let Some(path) = &path {
                let code_id = format!("code:{name}");
                self.nodes.insert(
                    code_id.clone(),
                    Node {
                        label: "Kod".into(),
                        detail: Some(path.to_string_lossy().into_owned()),
                        kind: NodeKind::Code { path: path.clone() },
                        children: Some(Vec::new()),
                        expandable: false,
                    },
                );
                children.push(code_id);
            }
            let count = conns.len();
            children.extend(conns.iter().map(|c| format!("conn:{}", c.id)));
            let pid = format!("proj:{name}");
            self.nodes.insert(
                pid.clone(),
                Node {
                    label: name.clone(),
                    detail: Some(format!("{count} bağlantı")),
                    kind: NodeKind::Project {
                        name: name.clone(),
                        path,
                    },
                    children: Some(children),
                    expandable: true,
                },
            );
            self.roots.push(pid);
        }
        self.roots
            .extend(ungrouped.iter().map(|c| format!("conn:{}", c.id)));
        self.rebuild(cx);
    }

    /// Projeyi gezginde en üste alır ve açar.
    pub fn focus_project(&mut self, name: &str, cx: &mut Context<Self>) {
        self.active_project = Some(name.to_string());
        self.expanded.insert(format!("proj:{name}"));
        self.reload_connections(cx);
    }

    fn remove_subtree(&mut self, id: &str) {
        if let Some(node) = self.nodes.remove(id) {
            for child in node.children.unwrap_or_default() {
                self.remove_subtree(&child);
            }
        }
        self.expanded.remove(id);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let items: Vec<TreeItem> = self.roots.iter().map(|id| self.build_item(id)).collect();
        let selected = self.tree.read(cx).selected_item().map(|i| i.id.clone());
        self.tree.update(cx, |tree, cx| {
            tree.set_items(items, cx);
            if let Some(id) = selected {
                let ix = tree.index_of(&id);
                tree.set_selected_index(ix, cx);
            }
        });
        cx.notify();
    }

    fn build_item(&self, id: &str) -> TreeItem {
        let Some(node) = self.nodes.get(id) else {
            return TreeItem::new(id.to_string(), "?");
        };
        let mut item =
            TreeItem::new(id.to_string(), node.label.clone()).expanded(self.expanded.contains(id));
        if node.expandable {
            match &node.children {
                None => {
                    item =
                        item.child(TreeItem::new(format!("{id}/…"), "Yükleniyor…").disabled(true))
                }
                Some(children) if children.is_empty() => {
                    item = item.child(TreeItem::new(format!("{id}/boş"), "(boş)").disabled(true))
                }
                Some(children) => {
                    item = item.children(children.iter().map(|c| self.build_item(c)));
                }
            }
        }
        item
    }

    fn set_children(
        &mut self,
        parent: &str,
        children: Vec<(String, Node)>,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.nodes.get_mut(parent).and_then(|n| n.children.take()) {
            for c in old {
                self.remove_subtree(&c);
            }
        }
        let ids: Vec<String> = children.iter().map(|(id, _)| id.clone()).collect();
        for (id, node) in children {
            self.nodes.insert(id, node);
        }
        if let Some(node) = self.nodes.get_mut(parent) {
            node.children = Some(ids);
        }
        self.rebuild(cx);
    }

    fn set_error(&mut self, parent: &str, error: String, cx: &mut Context<Self>) {
        let id = self.new_id("err");
        let msg = Node {
            label: error.lines().next().unwrap_or("Hata").to_string(),
            detail: None,
            kind: NodeKind::Message { error: true },
            children: Some(Vec::new()),
            expandable: false,
        };
        self.set_children(parent, vec![(id, msg)], cx);
    }

    fn connection_of(&self, id: &str) -> Option<String> {
        match &self.nodes.get(id)?.kind {
            NodeKind::Connection { conn }
            | NodeKind::Database { conn, .. }
            | NodeKind::Schema { conn, .. }
            | NodeKind::Group { conn, .. }
            | NodeKind::Object { conn, .. } => Some(conn.clone()),
            _ => None,
        }
    }

    /// Bir düğümün çocuklarını arka planda yükler.
    fn load(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        let kind = node.kind.clone();
        let Some(conn_id) = self.connection_of(&id) else {
            return;
        };
        let Some(cfg) = AppState::connection(cx, &conn_id) else {
            return;
        };
        let cfg_for_error = cfg.clone();
        let db = AppState::db(cx);
        let driver = cfg.driver;

        let session_db = |name: &str| -> Option<String> {
            driver.session_per_database().then(|| name.to_string())
        };

        let fut = match kind.clone() {
            NodeKind::Connection { .. } => runtime::spawn(async move {
                let s = db.session(&cfg, None, "meta").await?;
                Ok(LoadedData::Databases(s.list_databases().await?))
            })
            .boxed(),
            NodeKind::Database { db: name, .. } => {
                let sdb = session_db(&name);
                runtime::spawn(async move {
                    let s = db.session(&cfg, sdb.as_deref(), "meta").await?;
                    if driver.has_schemas() {
                        Ok(LoadedData::Schemas(s.list_schemas().await?))
                    } else {
                        Ok(LoadedData::Objects(s.list_objects(&name).await?))
                    }
                })
                .boxed()
            }
            NodeKind::Schema {
                db: name, schema, ..
            } => {
                let sdb = session_db(&name);
                runtime::spawn(async move {
                    let s = db.session(&cfg, sdb.as_deref(), "meta").await?;
                    Ok(LoadedData::Objects(s.list_objects(&schema).await?))
                })
                .boxed()
            }
            NodeKind::Object {
                db: name,
                schema,
                object,
                ..
            } => {
                let sdb = session_db(&name);
                runtime::spawn(async move {
                    let s = db.session(&cfg, sdb.as_deref(), "meta").await?;
                    Ok(LoadedData::Details(
                        s.table_details(&schema, &object.name).await?,
                    ))
                })
                .boxed()
            }
            _ => return,
        };

        cx.spawn(async move |this, cx| {
            let result = flatten(fut.await);
            this.update(cx, |this, cx| {
                let loaded = match result {
                    Ok(l) => l,
                    Err(err) => {
                        this.connected.remove(&conn_id);
                        let explained =
                            crate::db::explain_error(&cfg_for_error, &format!("{err:#}"));
                        this.set_error(&id, explained, cx);
                        return;
                    }
                };
                this.connected.insert(conn_id.clone());
                let children = this.children_from(&id, &kind, driver, loaded);
                this.set_children(&id, children, cx);
            })
            .ok();
        })
        .detach();
    }

    fn children_from(
        &mut self,
        parent: &str,
        kind: &NodeKind,
        driver: Driver,
        loaded: LoadedData,
    ) -> Vec<(String, Node)> {
        let mut out = Vec::new();
        match (kind, loaded) {
            (NodeKind::Connection { conn }, LoadedData::Databases(dbs)) => {
                for name in dbs {
                    let id = format!("{parent}/db:{name}");
                    out.push((
                        id,
                        Node {
                            label: name.clone(),
                            detail: None,
                            kind: NodeKind::Database {
                                conn: conn.clone(),
                                db: name,
                            },
                            children: None,
                            expandable: true,
                        },
                    ));
                }
            }
            (NodeKind::Database { conn, db }, LoadedData::Schemas(schemas)) => {
                for schema in schemas {
                    let id = format!("{parent}/s:{schema}");
                    out.push((
                        id,
                        Node {
                            label: schema.clone(),
                            detail: None,
                            kind: NodeKind::Schema {
                                conn: conn.clone(),
                                db: db.clone(),
                                schema,
                            },
                            children: None,
                            expandable: true,
                        },
                    ));
                }
            }
            (NodeKind::Database { conn, db }, LoadedData::Objects(objects)) => {
                if driver == Driver::Redis {
                    for object in objects {
                        out.push(self.object_node(parent, conn, db, db, object));
                    }
                } else {
                    out = self.grouped(parent, conn, db, db, objects);
                }
            }
            (NodeKind::Schema { conn, db, schema }, LoadedData::Objects(objects)) => {
                out = self.grouped(parent, conn, db, schema, objects);
            }
            (NodeKind::Object { .. }, LoadedData::Details(details)) => {
                let cols: Vec<(String, Node)> = details
                    .columns
                    .iter()
                    .map(|c| {
                        let mut detail = c.data_type.clone();
                        if !c.nullable {
                            detail.push_str(" · NOT NULL");
                        }
                        if let Some(d) = &c.default {
                            detail.push_str(&format!(" · = {d}"));
                        }
                        (
                            format!("{parent}/col:{}", c.name),
                            Node {
                                label: c.name.clone(),
                                detail: Some(detail),
                                kind: NodeKind::Column {
                                    primary: c.primary_key,
                                },
                                children: Some(Vec::new()),
                                expandable: false,
                            },
                        )
                    })
                    .collect();
                out.push(self.folder(parent, "sütunlar", cols));
                if !details.indexes.is_empty() {
                    let idx = details
                        .indexes
                        .iter()
                        .map(|i| {
                            (
                                format!("{parent}/idx:{}", i.name),
                                Node {
                                    label: i.name.clone(),
                                    detail: Some(format!(
                                        "{}{}",
                                        if i.unique { "UNIQUE · " } else { "" },
                                        i.definition
                                    )),
                                    kind: NodeKind::Index,
                                    children: Some(Vec::new()),
                                    expandable: false,
                                },
                            )
                        })
                        .collect();
                    out.push(self.folder(parent, "indeksler", idx));
                }
                if !details.foreign_keys.is_empty() {
                    let fks = details
                        .foreign_keys
                        .iter()
                        .map(|f| {
                            (
                                format!("{parent}/fk:{}", f.name),
                                Node {
                                    label: f.name.clone(),
                                    detail: Some(f.definition.clone()),
                                    kind: NodeKind::ForeignKey,
                                    children: Some(Vec::new()),
                                    expandable: false,
                                },
                            )
                        })
                        .collect();
                    out.push(self.folder(parent, "yabancı anahtarlar", fks));
                }
            }
            _ => {}
        }
        out
    }

    fn folder(
        &mut self,
        parent: &str,
        label: &str,
        children: Vec<(String, Node)>,
    ) -> (String, Node) {
        let id = format!("{parent}/f:{label}");
        let ids = children.iter().map(|(id, _)| id.clone()).collect();
        let count = children.len();
        for (cid, node) in children {
            self.nodes.insert(cid, node);
        }
        (
            id,
            Node {
                label: label.to_string(),
                detail: Some(count.to_string()),
                kind: NodeKind::Folder,
                children: Some(ids),
                expandable: true,
            },
        )
    }

    fn object_node(
        &self,
        parent: &str,
        conn: &str,
        db: &str,
        schema: &str,
        object: DbObject,
    ) -> (String, Node) {
        let id = format!("{parent}/o:{}:{}", object.name, object.detail);
        let expandable = object.kind.is_relation();
        let detail = match object.kind {
            ObjectKind::Routine | ObjectKind::Key | ObjectKind::Queue | ObjectKind::Exchange => {
                Some(object.detail.clone()).filter(|d| !d.is_empty())
            }
            _ => None,
        };
        (
            id,
            Node {
                label: object.name.clone(),
                detail,
                kind: NodeKind::Object {
                    conn: conn.into(),
                    db: db.into(),
                    schema: schema.into(),
                    object,
                },
                children: if expandable { None } else { Some(Vec::new()) },
                expandable,
            },
        )
    }

    fn grouped(
        &mut self,
        parent: &str,
        conn: &str,
        db: &str,
        schema: &str,
        objects: Vec<DbObject>,
    ) -> Vec<(String, Node)> {
        let mut out = Vec::new();
        let is_queue_broker = objects
            .iter()
            .any(|o| matches!(o.kind, ObjectKind::Queue | ObjectKind::Exchange));
        let kinds: &[ObjectKind] = if is_queue_broker {
            &[ObjectKind::Queue, ObjectKind::Exchange]
        } else {
            &[
                ObjectKind::Table,
                ObjectKind::View,
                ObjectKind::MaterializedView,
                ObjectKind::Routine,
            ]
        };
        for &kind in kinds {
            let members: Vec<(String, Node)> = objects
                .iter()
                .filter(|o| o.kind == kind)
                .cloned()
                .map(|o| self.object_node(parent, conn, db, schema, o))
                .collect();
            if members.is_empty() && !matches!(kind, ObjectKind::Table | ObjectKind::Queue) {
                continue;
            }
            let id = format!("{parent}/g:{}", kind.group_label());
            let ids = members.iter().map(|(id, _)| id.clone()).collect();
            let count = members.len();
            for (mid, node) in members {
                self.nodes.insert(mid, node);
            }
            out.push((
                id,
                Node {
                    label: kind.group_label().to_string(),
                    detail: Some(count.to_string()),
                    kind: NodeKind::Group {
                        conn: conn.into(),
                        db: db.into(),
                        schema: schema.into(),
                        kind,
                    },
                    children: Some(ids),
                    expandable: true,
                },
            ));
        }
        out
    }

    /// Etiket yolunu (ör. ["Yerel PG", "testdb", "public", "tablolar"]) izleyerek düğümleri açar.
    /// Henüz yüklenmemiş bir düğüme gelince yüklemeyi başlatır ve durur.
    pub fn expand_by_labels(&mut self, labels: &[String], cx: &mut Context<Self>) {
        let mut level: Vec<String> = self.roots.clone();
        for label in labels {
            let Some(id) = level
                .iter()
                .find(|id| self.nodes.get(*id).is_some_and(|n| &n.label == label))
                .cloned()
            else {
                return;
            };
            self.expanded.insert(id.clone());
            match self.nodes.get(&id).and_then(|n| n.children.clone()) {
                Some(children) => level = children,
                None => {
                    self.rebuild(cx);
                    self.load(id, cx);
                    return;
                }
            }
        }
        self.rebuild(cx);
    }

    /// Düğümü (ve altını) yeniden yükler.
    pub fn refresh_node(&mut self, id: &str, cx: &mut Context<Self>) {
        let target = match self.nodes.get(id).map(|n| &n.kind) {
            Some(NodeKind::Group { .. }) | Some(NodeKind::Folder) => self.parent_of(id),
            _ => Some(id.to_string()),
        };
        let Some(target) = target else { return };
        if let Some(children) = self.nodes.get_mut(&target).and_then(|n| n.children.take()) {
            for c in children {
                self.remove_subtree(&c);
            }
        }
        self.expanded.insert(target.clone());
        self.rebuild(cx);
        self.load(target, cx);
    }

    fn parent_of(&self, id: &str) -> Option<String> {
        self.nodes
            .iter()
            .find(|(_, n)| {
                n.children
                    .as_ref()
                    .is_some_and(|c| c.iter().any(|x| x == id))
            })
            .map(|(pid, _)| pid.clone())
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        AppState::reload_projects(cx);
        self.reload_connections(cx);
        for root in self.roots.clone() {
            if self.expanded.contains(&root) {
                self.refresh_node(&root, cx);
            }
        }
    }

    pub fn disconnect(&mut self, conn_id: &str, cx: &mut Context<Self>) {
        let db = AppState::db(cx);
        let id = conn_id.to_string();
        cx.background_spawn(runtime::spawn(
            async move { db.close_matching(&id, None).await },
        ))
        .detach();
        self.connected.remove(conn_id);
        let root = format!("conn:{conn_id}");
        if let Some(children) = self.nodes.get_mut(&root).and_then(|n| n.children.take()) {
            for c in children {
                self.remove_subtree(&c);
            }
        }
        self.expanded.remove(&root);
        self.rebuild(cx);
    }

    fn delete_connection(&mut self, conn_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = AppState::connection(cx, &conn_id)
            .map(|c| c.display_name())
            .unwrap_or_default();
        let view = cx.entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let conn_id = conn_id.clone();
            alert
                .title(format!("“{name}” bağlantısı silinsin mi?"))
                .description("Veritabanındaki veriler etkilenmez; yalnızca kayıtlı bağlantı ayarı kaldırılır.")
                .show_cancel(true)
                .cancel_text("Vazgeç")
                .ok_text("Sil")
                .on_ok(move |_, _, cx| {
                    let conn_id = conn_id.clone();
                    view.update(cx, |panel, cx| {
                        panel.disconnect(&conn_id, cx);
                        AppState::update_config(cx, |c| c.connections.retain(|x| x.id != conn_id));
                        panel.reload_connections(cx);
                    });
                    true
                })
        });
    }

    fn duplicate_connection(&mut self, conn_id: &str, cx: &mut Context<Self>) {
        if let Some(mut cfg) = AppState::connection(cx, conn_id) {
            cfg.id = uuid::Uuid::new_v4().to_string();
            cfg.name = format!("{} (kopya)", cfg.display_name());
            AppState::update_config(cx, |c| c.connections.push(cfg));
            self.reload_connections(cx);
        }
    }

    fn activate(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        if let NodeKind::Code { path } = &node.kind {
            cx.emit(DbPanelEvent::OpenProject(path.clone()));
            return;
        }
        if let NodeKind::Object {
            conn,
            db,
            schema,
            object,
        } = &node.kind
        {
            let cfg = AppState::connection(cx, conn);
            let driver = cfg.map(|c| c.driver).unwrap_or(Driver::Postgres);
            match object.kind {
                ObjectKind::Key | ObjectKind::Queue => cx.emit(DbPanelEvent::OpenRedisKey {
                    conn_id: conn.clone(),
                    database: db.clone(),
                    key: object.name.clone(),
                }),
                ObjectKind::Routine | ObjectKind::Exchange => {}
                kind => cx.emit(DbPanelEvent::OpenTable {
                    conn_id: conn.clone(),
                    database: if driver == Driver::Sqlite {
                        None
                    } else {
                        Some(db.clone())
                    },
                    schema: schema.clone(),
                    table: object.name.clone(),
                    kind,
                }),
            }
        }
    }

    fn open_ddl(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(NodeKind::Object {
            conn,
            db,
            schema,
            object,
        }) = self.nodes.get(id).map(|n| n.kind.clone())
        else {
            return;
        };
        let Some(cfg) = AppState::connection(cx, &conn) else {
            return;
        };
        let dbm = AppState::db(cx);
        let driver = cfg.driver;
        let sdb = driver.session_per_database().then(|| db.clone());
        let (schema2, name, kind) = (schema.clone(), object.name.clone(), object.kind);
        let fut = runtime::spawn(async move {
            let s = dbm.session(&cfg, sdb.as_deref(), "meta").await?;
            s.object_ddl(&schema2, &name, kind).await
        });
        cx.spawn(async move |this, cx| {
            let ddl = flatten(fut.await).unwrap_or_else(|e| format!("-- DDL alınamadı: {e:#}"));
            this.update(cx, |_, cx| {
                cx.emit(DbPanelEvent::OpenConsole {
                    conn_id: conn,
                    database: if driver == Driver::Sqlite {
                        None
                    } else {
                        Some(db)
                    },
                    schema: Some(schema),
                    sql: Some(ddl),
                })
            })
            .ok();
        })
        .detach();
    }

    fn console_target(&self, id: &str) -> Option<(String, Option<String>, Option<String>)> {
        match &self.nodes.get(id)?.kind {
            NodeKind::Connection { conn } => Some((conn.clone(), None, None)),
            NodeKind::Database { conn, db } => Some((conn.clone(), Some(db.clone()), None)),
            NodeKind::Schema { conn, db, schema }
            | NodeKind::Group {
                conn, db, schema, ..
            }
            | NodeKind::Object {
                conn, db, schema, ..
            } => Some((conn.clone(), Some(db.clone()), Some(schema.clone()))),
            _ => None,
        }
    }

    fn build_menu(
        view: Entity<Self>,
        id: String,
        menu: gpui_kit::component::menu::PopupMenu,
        cx: &App,
    ) -> gpui_kit::component::menu::PopupMenu {
        let panel = view.read(cx);
        let Some(node) = panel.nodes.get(&id) else {
            return menu;
        };
        let kind = node.kind.clone();
        let label = node.label.clone();
        let target = panel.console_target(&id);
        let mut menu = menu;

        if let Some((conn, db, schema)) = target.clone() {
            let v = view.clone();
            menu = menu.item(
                PopupMenuItem::new("Yeni Konsol")
                    .icon(Icon::new(Lucide::SquareTerminal))
                    .on_click(move |_, _, cx| {
                        let (conn, db, schema) = (conn.clone(), db.clone(), schema.clone());
                        v.update(cx, |_, cx| {
                            let db = if AppState::connection(cx, &conn)
                                .is_some_and(|c| c.driver == Driver::Sqlite)
                            {
                                None
                            } else {
                                db
                            };
                            cx.emit(DbPanelEvent::OpenConsole {
                                conn_id: conn,
                                database: db,
                                schema,
                                sql: None,
                            })
                        });
                    }),
            );
        }

        if let NodeKind::Object {
            conn,
            db,
            schema,
            object,
        } = &kind
        {
            let driver = AppState::connection(cx, conn)
                .map(|c| c.driver)
                .unwrap_or(Driver::Postgres);
            if object.kind.is_relation() {
                let (v, i) = (view.clone(), id.clone());
                menu = menu.item(
                    PopupMenuItem::new("Veriyi Aç")
                        .icon(Icon::new(Lucide::Table))
                        .on_click(move |_, _, cx| {
                            let i = i.clone();
                            v.update(cx, |p, cx| p.activate(&i, cx));
                        }),
                );
                let target = driver.qualified(
                    Some(schema.as_str()).filter(|_| driver.has_schemas()),
                    &object.name,
                );
                let select = if driver == Driver::MsSql {
                    format!("SELECT TOP 100 *\nFROM {target};")
                } else {
                    format!("SELECT *\nFROM {target}\nLIMIT 100;")
                };
                let (v, conn2, db2, schema2) =
                    (view.clone(), conn.clone(), db.clone(), schema.clone());
                menu = menu.item(PopupMenuItem::new("SELECT ile Konsolda Aç").on_click(
                    move |_, _, cx| {
                        let ev = DbPanelEvent::OpenConsole {
                            conn_id: conn2.clone(),
                            database: if driver == Driver::Sqlite {
                                None
                            } else {
                                Some(db2.clone())
                            },
                            schema: Some(schema2.clone()),
                            sql: Some(select.clone()),
                        };
                        v.update(cx, |_, cx| cx.emit(ev));
                    },
                ));
            }
            if matches!(object.kind, ObjectKind::Key | ObjectKind::Queue) {
                let (v, i) = (view.clone(), id.clone());
                menu = menu.item(
                    PopupMenuItem::new("Değeri Aç")
                        .icon(Icon::new(Lucide::Eye))
                        .on_click(move |_, _, cx| {
                            let i = i.clone();
                            v.update(cx, |p, cx| p.activate(&i, cx));
                        }),
                );
            } else if object.kind != ObjectKind::Exchange {
                let (v, i) = (view.clone(), id.clone());
                menu = menu.item(
                    PopupMenuItem::new("DDL Göster")
                        .icon(Icon::new(Lucide::FileCode))
                        .on_click(move |_, _, cx| {
                            let i = i.clone();
                            v.update(cx, |p, cx| p.open_ddl(&i, cx));
                        }),
                );
            }
        }

        let name = label.clone();
        menu = menu.separator().item(
            PopupMenuItem::new("Adı Kopyala")
                .icon(Icon::new(Lucide::Copy))
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                }),
        );

        if !matches!(
            kind,
            NodeKind::Column { .. }
                | NodeKind::Index
                | NodeKind::ForeignKey
                | NodeKind::Message { .. }
        ) {
            let (v, i) = (view.clone(), id.clone());
            menu = menu.item(
                PopupMenuItem::new("Yenile")
                    .icon(Icon::new(Lucide::RefreshCw))
                    .on_click(move |_, _, cx| {
                        let i = i.clone();
                        v.update(cx, |p, cx| p.refresh_node(&i, cx));
                    }),
            );
        }

        if let NodeKind::Connection { conn } = &kind {
            let connected = panel.connected.contains(conn);
            let c1 = conn.clone();
            let c2 = conn.clone();
            let c3 = conn.clone();
            let c4 = conn.clone();
            let (v1, v2, v3, v4) = (view.clone(), view.clone(), view.clone(), view.clone());
            menu = menu
                .separator()
                .item(
                    PopupMenuItem::new("Bağlantıyı Düzenle…")
                        .icon(Icon::new(Lucide::Settings))
                        .on_click(move |_, _, cx| {
                            let c = c1.clone();
                            v1.update(cx, |_, cx| cx.emit(DbPanelEvent::EditConnection(c)));
                        }),
                )
                .item(PopupMenuItem::new("Çoğalt").on_click(move |_, _, cx| {
                    let c = c2.clone();
                    v2.update(cx, |p, cx| p.duplicate_connection(&c, cx));
                }))
                .item(
                    PopupMenuItem::new("Bağlantıyı Kes")
                        .icon(Icon::new(Lucide::Unplug))
                        .disabled(!connected)
                        .on_click(move |_, _, cx| {
                            let c = c3.clone();
                            v3.update(cx, |p, cx| p.disconnect(&c, cx));
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Bağlantıyı Sil…")
                        .icon(Icon::new(Lucide::Trash))
                        .danger()
                        .on_click(move |_, window, cx| {
                            let c = c4.clone();
                            v4.update(cx, |p, cx| p.delete_connection(c, window, cx));
                        }),
                );
        }
        menu
    }

    fn render_row(&self, ix: usize, id: &str, depth: usize, expanded: bool, cx: &App) -> ListItem {
        let theme = cx.theme();
        let node = self.nodes.get(id);
        let (label, detail, icon, icon_color, bold) = match node {
            None => {
                let placeholder = id.ends_with("/…");
                (
                    if placeholder {
                        "Yükleniyor…".to_string()
                    } else {
                        "(boş)".to_string()
                    },
                    None,
                    if placeholder {
                        Lucide::LoaderCircle
                    } else {
                        Lucide::Minus
                    },
                    theme.muted_foreground,
                    false,
                )
            }
            Some(node) => {
                let muted = theme.muted_foreground;
                let (icon, color, bold) = match &node.kind {
                    NodeKind::Connection { conn } => {
                        let driver = AppState::connection(cx, conn)
                            .map(|c| c.driver)
                            .unwrap_or(Driver::Postgres);
                        (Lucide::Database, driver_color(driver), true)
                    }
                    NodeKind::Project { .. } => (Lucide::FolderKanban, rgb(0xf5c518).into(), true),
                    NodeKind::Code { .. } => (Lucide::FolderCode, rgb(0x87a9d6).into(), false),
                    NodeKind::Database { .. } => (Lucide::Database, muted, false),
                    NodeKind::Schema { .. } => (Lucide::Layers, muted, false),
                    NodeKind::Group { .. } | NodeKind::Folder => (
                        if expanded {
                            Lucide::FolderOpen
                        } else {
                            Lucide::Folder
                        },
                        muted,
                        false,
                    ),
                    NodeKind::Object { object, .. } => match object.kind {
                        ObjectKind::Table => (Lucide::Table, rgb(0x5b8def).into(), false),
                        ObjectKind::View | ObjectKind::MaterializedView => {
                            (Lucide::Eye, rgb(0x9b7bd4).into(), false)
                        }
                        ObjectKind::Routine => (Lucide::Sigma, rgb(0x3fb6a8).into(), false),
                        ObjectKind::Queue => (Lucide::Inbox, rgb(0xff7a1a).into(), false),
                        ObjectKind::Exchange => (Lucide::Network, rgb(0xff7a1a).into(), false),
                        ObjectKind::Key => (
                            match object.detail.as_str() {
                                "hash" => Lucide::Hash,
                                "list" => Lucide::List,
                                "set" => Lucide::Braces,
                                "zset" => Lucide::ArrowDownUp,
                                "stream" => Lucide::Workflow,
                                _ => Lucide::Type,
                            },
                            rgb(0xe5534b).into(),
                            false,
                        ),
                    },
                    NodeKind::Column { primary: true } => {
                        (Lucide::Key, rgb(0xe5b33b).into(), false)
                    }
                    NodeKind::Column { primary: false } => (Lucide::Columns2, muted, false),
                    NodeKind::Index => (Lucide::ListTree, muted, false),
                    NodeKind::ForeignKey => (Lucide::Link, muted, false),
                    NodeKind::Message { error: true } => {
                        (Lucide::TriangleAlert, theme.danger, false)
                    }
                    NodeKind::Message { error: false } => (Lucide::Info, muted, false),
                };
                (node.label.clone(), node.detail.clone(), icon, color, bold)
            }
        };
        let connected_dot = match node.map(|n| &n.kind) {
            Some(NodeKind::Connection { conn }) if self.connected.contains(conn) => {
                Some(theme.success)
            }
            _ => None,
        };
        let is_error = matches!(
            node.map(|n| &n.kind),
            Some(NodeKind::Message { error: true })
        );
        let conn_cfg = match node.map(|n| &n.kind) {
            Some(NodeKind::Connection { conn }) => AppState::connection(cx, conn),
            _ => None,
        };
        let env_badge = conn_cfg.as_ref().and_then(|c| {
            let color: Hsla = match c.environment {
                Environment::Local => rgb(0x3fb950).into(),
                Environment::Test => rgb(0xd29922).into(),
                Environment::Prod => rgb(0xf85149).into(),
                Environment::Unspecified => return None,
            };
            Some(
                div()
                    .flex_shrink_0()
                    .px_1()
                    .rounded(px(3.))
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::BOLD)
                    .text_color(color)
                    .bg(color.opacity(0.15))
                    .child(c.environment.label()),
            )
        });
        let lock = conn_cfg.as_ref().filter(|c| c.read_only).map(|_| {
            Icon::new(Lucide::Lock)
                .size_3()
                .text_color(theme.muted_foreground)
        });
        let ssh_badge = conn_cfg
            .as_ref()
            .filter(|c| c.ssh.as_ref().is_some_and(|s| s.is_set()))
            .map(|_| {
                div()
                    .flex_shrink_0()
                    .px_1()
                    .rounded(px(3.))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .border_1()
                    .border_color(theme.border)
                    .child("SSH")
            });

        ListItem::new(ix)
            .w_full()
            .py(px(1.))
            .pl(px(14.) * depth + px(6.))
            .pr_2()
            .child(
                h_flex()
                    .gap_1p5()
                    .min_w_0()
                    .child(Icon::new(icon).size_4().text_color(icon_color))
                    .child(
                        div()
                            .flex_shrink_0()
                            .when_bold(bold)
                            .when_error(is_error, theme.danger)
                            .child(label),
                    )
                    .children(env_badge)
                    .children(lock)
                    .children(ssh_badge)
                    .children(connected_dot.map(|c| div().size(px(6.)).rounded_full().bg(c)))
                    .children(detail.map(|d| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(d)
                    })),
            )
    }
}

enum LoadedData {
    Databases(Vec<String>),
    Schemas(Vec<String>),
    Objects(Vec<DbObject>),
    Details(TableDetails),
}

trait RowStyle {
    fn when_bold(self, bold: bool) -> Self;
    fn when_error(self, error: bool, color: Hsla) -> Self;
}

impl RowStyle for gpui_kit::Div {
    fn when_bold(self, bold: bool) -> Self {
        if bold {
            self.font_weight(gpui_kit::FontWeight::SEMIBOLD)
        } else {
            self
        }
    }
    fn when_error(self, error: bool, color: Hsla) -> Self {
        if error { self.text_color(color) } else { self }
    }
}

impl Render for DbPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let view = cx.entity();
        let view_for_menu = cx.entity();
        let empty = self.roots.is_empty();

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .text_color(theme.sidebar_foreground)
            .child(
                h_flex()
                    .h(px(34.))
                    .px_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.sidebar_border)
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Veritabanı"),
                    )
                    .child(
                        Button::new("db-add")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Plus))
                            .tooltip("Yeni bağlantı")
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(DbPanelEvent::NewConnection)),
                            ),
                    )
                    .child(
                        Button::new("db-console")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::SquareTerminal))
                            .tooltip("Seçili bağlantıda yeni konsol")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let selected =
                                    this.tree.read(cx).selected_item().map(|i| i.id.to_string());
                                let target =
                                    selected.and_then(|id| this.console_target(&id)).or_else(
                                        || this.roots.first().and_then(|r| this.console_target(r)),
                                    );
                                if let Some((conn, db, schema)) = target {
                                    cx.emit(DbPanelEvent::OpenConsole {
                                        conn_id: conn,
                                        database: db,
                                        schema,
                                        sql: None,
                                    });
                                }
                            })),
                    )
                    .child(
                        Button::new("db-refresh")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::RefreshCw))
                            .tooltip("Yenile")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_all(cx))),
                    ),
            )
            .child(if empty {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_4()
                    .child(
                        Icon::new(Lucide::Database)
                            .size_8()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Henüz bağlantı yok"),
                    )
                    .child(
                        Button::new("db-empty-add")
                            .primary()
                            .small()
                            .icon(Icon::new(Lucide::Plus))
                            .label("Bağlantı Ekle")
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(DbPanelEvent::NewConnection)),
                            ),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        tree(&self.tree, move |ix, entry, _selected, _window, cx| {
                            let id = entry.item().id.to_string();
                            let panel = view.read(cx);
                            let item =
                                panel.render_row(ix, &id, entry.depth(), entry.is_expanded(), cx);
                            let view = view.clone();
                            let id2 = id.clone();
                            item.on_click(move |event, _window, cx| {
                                if event.click_count() >= 2 {
                                    let id = id2.clone();
                                    view.update(cx, |p, cx| p.activate(&id, cx));
                                }
                            })
                        })
                        .context_menu(move |_ix, entry, menu, _window, cx| {
                            DbPanel::build_menu(
                                view_for_menu.clone(),
                                entry.item().id.to_string(),
                                menu,
                                cx,
                            )
                        })
                        .text_sm()
                        .p_1(),
                    )
                    .into_any_element()
            })
    }
}

/// Bir bağlantı ayarını panelde göstermeye uygun kısa açıklama.
pub fn connection_summary(cfg: &ConnectionConfig) -> SharedString {
    match cfg.driver {
        Driver::Sqlite => cfg.database.clone().into(),
        _ => format!("{}@{}:{}", cfg.user, cfg.host, cfg.port).into(),
    }
}
