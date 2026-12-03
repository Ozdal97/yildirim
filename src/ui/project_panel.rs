//! Proje paneli: dosya ağacı.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::tree::{TreeEvent, TreeItem, TreeState, tree};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Hsla, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Window, div, px, rgb,
};

use crate::project::{DirEntryInfo, GitState};
use crate::runtime;

pub enum ProjectEvent {
    OpenFile(PathBuf),
    Renamed { from: PathBuf, to: PathBuf },
    Deleted(PathBuf),
    OpenFolder,
}

pub struct ProjectPanel {
    pub root: Option<PathBuf>,
    tree: Entity<TreeState>,
    children: HashMap<PathBuf, Vec<DirEntryInfo>>,
    expanded: HashSet<PathBuf>,
    git: HashMap<PathBuf, GitState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ProjectEvent> for ProjectPanel {}

/// Dosya uzantısına göre ikon ve renk.
pub fn file_icon(path: &Path) -> (Lucide, Hsla) {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "go" => (Lucide::FileCode, rgb(0x00add8).into()),
        "php" => (Lucide::FileCode, rgb(0x8892bf).into()),
        "ts" | "tsx" | "mts" => (Lucide::FileCode, rgb(0x3178c6).into()),
        "js" | "jsx" | "mjs" | "cjs" => (Lucide::FileCode, rgb(0xe8c547).into()),
        "rs" => (Lucide::FileCode, rgb(0xdea584).into()),
        "py" => (Lucide::FileCode, rgb(0x4b8bbe).into()),
        "vue" | "svelte" => (Lucide::FileCode, rgb(0x41b883).into()),
        "html" | "htm" => (Lucide::FileCode, rgb(0xe44d26).into()),
        "css" | "scss" | "sass" | "less" => (Lucide::FileCode, rgb(0x563d7c).into()),
        "json" | "jsonc" => (Lucide::FileBraces, rgb(0xcbcb41).into()),
        "yaml" | "yml" | "toml" | "ini" | "env" => (Lucide::FileCog, rgb(0x9b9b9b).into()),
        "md" | "mdx" | "txt" => (Lucide::FileText, rgb(0x9b9b9b).into()),
        "sql" => (Lucide::Database, rgb(0xe5b33b).into()),
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" => {
            (Lucide::FileImage, rgb(0xa074c4).into())
        }
        "lock" => (Lucide::FileLock, rgb(0x9b9b9b).into()),
        "sh" | "bash" | "zsh" => (Lucide::FileTerminal, rgb(0x89e051).into()),
        _ => (Lucide::File, rgb(0x9b9b9b).into()),
    }
}

impl ProjectPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx));
        let sub = cx.subscribe_in(
            &tree,
            window,
            |this: &mut Self, _, event: &TreeEvent, _, cx| match event {
                TreeEvent::Expanded(id) => {
                    let path = PathBuf::from(id.as_ref());
                    this.expanded.insert(path.clone());
                    if !this.children.contains_key(&path) {
                        this.load_dir(path, cx);
                    }
                }
                TreeEvent::Collapsed(id) => {
                    this.expanded.remove(&PathBuf::from(id.as_ref()));
                }
            },
        );
        Self {
            root: None,
            tree,
            children: HashMap::new(),
            expanded: HashSet::new(),
            git: HashMap::new(),
            _subscriptions: vec![sub],
        }
    }

    pub fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.root = root.clone();
        self.children.clear();
        self.expanded.clear();
        self.git.clear();
        if let Some(root) = root {
            self.expanded.insert(root.clone());
            self.load_dir(root, cx);
            self.refresh_git(cx);
        }
        self.rebuild(cx);
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = self.children.keys().cloned().collect();
        for dir in dirs {
            if dir.exists() {
                self.load_dir(dir, cx);
            } else {
                self.children.remove(&dir);
            }
        }
        self.refresh_git(cx);
    }

    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let fut = runtime::spawn_blocking(move || crate::project::git_status(&root));
        cx.spawn(async move |this, cx| {
            let git = fut.await.unwrap_or_default();
            this.update(cx, |this, cx| {
                this.git = git;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn load_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let d = dir.clone();
        let fut = runtime::spawn_blocking(move || crate::project::read_dir_sorted(&d));
        cx.spawn(async move |this, cx| {
            let entries = crate::app_state::flatten(fut.await.map(|r| r)).unwrap_or_default();
            this.update(cx, |this, cx| {
                this.children.insert(dir, entries);
                this.rebuild(cx);
            })
            .ok();
        })
        .detach();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let items: Vec<TreeItem> = match &self.root {
            Some(root) => self
                .children
                .get(root)
                .map(|entries| entries.iter().map(|e| self.build_item(e)).collect())
                .unwrap_or_default(),
            None => Vec::new(),
        };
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

    fn build_item(&self, entry: &DirEntryInfo) -> TreeItem {
        let id = entry.path.to_string_lossy().into_owned();
        let mut item = TreeItem::new(id.clone(), entry.name.clone());
        if entry.is_dir {
            item = item.expanded(self.expanded.contains(&entry.path));
            match self.children.get(&entry.path) {
                Some(children) if !children.is_empty() => {
                    item = item.children(children.iter().map(|c| self.build_item(c)));
                }
                Some(_) => {
                    item = item.child(TreeItem::new(format!("{id}/∅"), "(boş)").disabled(true))
                }
                None => item = item.child(TreeItem::new(format!("{id}/…"), "…").disabled(true)),
            }
        }
        item
    }

    /// Bir dosyayı ağaçta görünür yapar ve seçer.
    pub fn reveal(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if !path.starts_with(&root) {
            return;
        }
        let mut dir = path.parent();
        let mut to_load = Vec::new();
        while let Some(d) = dir {
            if !d.starts_with(&root) {
                break;
            }
            self.expanded.insert(d.to_path_buf());
            if !self.children.contains_key(d) {
                to_load.push(d.to_path_buf());
            }
            dir = d.parent();
        }
        for d in to_load {
            self.load_dir(d, cx);
        }
        self.rebuild(cx);
        let id: SharedString = path.to_string_lossy().into_owned().into();
        self.tree.update(cx, |tree, cx| {
            let ix = tree.index_of(&id);
            tree.set_selected_index(ix, cx);
            if let Some(ix) = ix {
                tree.scroll_to_item(ix, gpui_kit::ScrollStrategy::Center);
            }
        });
    }

    fn entry_info(&self, path: &Path) -> Option<&DirEntryInfo> {
        self.children
            .get(path.parent()?)?
            .iter()
            .find(|e| e.path == path)
    }

    fn prompt_name(
        &mut self,
        title: &str,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_ok: impl Fn(String, &mut Self, &mut Context<Self>) + 'static,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial.clone()));
        input.update(cx, |s, cx| s.focus(window, cx));
        let view = cx.entity();
        let title = title.to_string();
        let on_ok = std::rc::Rc::new(on_ok);
        window.open_dialog(cx, move |dialog, _, _| {
            let input2 = input.clone();
            let view = view.clone();
            let on_ok = on_ok.clone();
            dialog
                .title(title.clone())
                .w(px(420.))
                .child(Input::new(&input))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Tamam")
                        .cancel_text("İptal")
                        .show_cancel(true)
                        .cancel_text("Vazgeç"),
                )
                .on_ok(move |_, _, cx| {
                    let name = input2.read(cx).value().trim().to_string();
                    if name.is_empty() || name.contains('/') && name.starts_with('/') {
                        return false;
                    }
                    let on_ok = on_ok.clone();
                    view.update(cx, |this, cx| on_ok(name, this, cx));
                    true
                })
        });
    }

    fn target_dir(&self, path: &Path) -> PathBuf {
        match self.entry_info(path) {
            Some(e) if e.is_dir => path.to_path_buf(),
            _ => path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| path.to_path_buf()),
        }
    }

    fn new_file(&mut self, at: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.target_dir(&at);
        self.prompt_name(
            "Yeni Dosya",
            String::new(),
            window,
            cx,
            move |name, this, cx| {
                let path = dir.join(&name);
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if !path.exists() {
                    if let Err(err) = std::fs::write(&path, "") {
                        eprintln!("dosya oluşturulamadı: {err}");
                        return;
                    }
                }
                this.load_dir(path.parent().unwrap_or(&dir).to_path_buf(), cx);
                cx.emit(ProjectEvent::OpenFile(path));
            },
        );
    }

    fn new_folder(&mut self, at: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.target_dir(&at);
        self.prompt_name(
            "Yeni Klasör",
            String::new(),
            window,
            cx,
            move |name, this, cx| {
                let _ = std::fs::create_dir_all(dir.join(&name));
                this.expanded.insert(dir.clone());
                this.load_dir(dir.clone(), cx);
            },
        );
    }

    fn rename(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.prompt_name(
            "Yeniden Adlandır",
            name,
            window,
            cx,
            move |new_name, this, cx| {
                let to = path.with_file_name(&new_name);
                if to == path {
                    return;
                }
                if to.exists() {
                    eprintln!("hedef zaten var: {}", to.display());
                    return;
                }
                if std::fs::rename(&path, &to).is_ok() {
                    if let Some(parent) = path.parent() {
                        this.load_dir(parent.to_path_buf(), cx);
                    }
                    cx.emit(ProjectEvent::Renamed {
                        from: path.clone(),
                        to,
                    });
                }
            },
        );
    }

    fn delete(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let view = cx.entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let path = path.clone();
            alert
                .title(format!("“{name}” çöp kutusuna taşınsın mı?"))
                .description("Çöp kutusundan geri alabilirsiniz.")
                .show_cancel(true)
                .cancel_text("Vazgeç")
                .ok_text("Çöpe Taşı")
                .on_ok(move |_, _, cx| {
                    let path = path.clone();
                    view.update(cx, |this, cx| {
                        if trash::delete(&path).is_ok() {
                            if let Some(parent) = path.parent() {
                                this.load_dir(parent.to_path_buf(), cx);
                            }
                            cx.emit(ProjectEvent::Deleted(path));
                        }
                    });
                    true
                })
        });
    }

    fn build_menu(
        view: Entity<Self>,
        path: PathBuf,
        menu: gpui_kit::component::menu::PopupMenu,
        cx: &App,
    ) -> gpui_kit::component::menu::PopupMenu {
        let root = view.read(cx).root.clone();
        let p = path.clone();
        let rel = crate::project::relative_display(root.as_deref(), &path);
        let abs = path.to_string_lossy().into_owned();
        let (v1, v2, v3, v4, v5) = (
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
        );
        let (p1, p2, p3, p4, p5) = (p.clone(), p.clone(), p.clone(), p.clone(), p.clone());
        menu.item(
            PopupMenuItem::new("Yeni Dosya…")
                .icon(Icon::new(Lucide::FilePlus))
                .on_click(move |_, window, cx| {
                    let p = p1.clone();
                    v1.update(cx, |this, cx| this.new_file(p, window, cx));
                }),
        )
        .item(
            PopupMenuItem::new("Yeni Klasör…")
                .icon(Icon::new(Lucide::FolderPlus))
                .on_click(move |_, window, cx| {
                    let p = p2.clone();
                    v2.update(cx, |this, cx| this.new_folder(p, window, cx));
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Yeniden Adlandır…")
                .icon(Icon::new(Lucide::Pencil))
                .on_click(move |_, window, cx| {
                    let p = p3.clone();
                    v3.update(cx, |this, cx| this.rename(p, window, cx));
                }),
        )
        .item(
            PopupMenuItem::new("Çöp Kutusuna Taşı…")
                .icon(Icon::new(Lucide::Trash))
                .danger()
                .on_click(move |_, window, cx| {
                    let p = p4.clone();
                    v4.update(cx, |this, cx| this.delete(p, window, cx));
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Yolu Kopyala")
                .icon(Icon::new(Lucide::Copy))
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(abs.clone()));
                }),
        )
        .item(
            PopupMenuItem::new("Göreli Yolu Kopyala").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(rel.clone()));
            }),
        )
        .item(
            PopupMenuItem::new(if cfg!(target_os = "macos") {
                "Finder'da Göster"
            } else {
                "Dosya Gezgininde Göster"
            })
            .on_click(move |_, _, cx| {
                cx.reveal_path(&p5);
            }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Yenile")
                .icon(Icon::new(Lucide::RefreshCw))
                .on_click(move |_, _, cx| {
                    v5.update(cx, |this, cx| this.refresh(cx));
                }),
        )
    }
}

impl Render for ProjectPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let view = cx.entity();
        let view_for_menu = cx.entity();
        let title = self
            .root
            .as_ref()
            .and_then(|r| r.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Proje".into());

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
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when_root(self.root.is_some(), |row| {
                        row.child(
                            Button::new("proj-new-file")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::FilePlus))
                                .tooltip("Yeni dosya")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(root) = this.root.clone() {
                                        let target = this
                                            .tree
                                            .read(cx)
                                            .selected_item()
                                            .map(|i| PathBuf::from(i.id.as_ref()))
                                            .unwrap_or(root);
                                        this.new_file(target, window, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("proj-refresh")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::RefreshCw))
                                .tooltip("Yenile")
                                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                        )
                    }),
            )
            .child(match &self.root {
                None => v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_4()
                    .child(
                        Icon::new(Lucide::FolderOpen)
                            .size_8()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Açık klasör yok"),
                    )
                    .child(
                        Button::new("proj-open")
                            .primary()
                            .small()
                            .label("Klasör Aç")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ProjectEvent::OpenFolder))),
                    )
                    .into_any_element(),
                Some(_) => div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        tree(&self.tree, move |ix, entry, _selected, _window, cx| {
                            let id = entry.item().id.clone();
                            let path = PathBuf::from(id.as_ref());
                            let panel = view.read(cx);
                            let theme = cx.theme();
                            let placeholder = entry.is_disabled();
                            let is_dir = entry.is_folder()
                                || panel.entry_info(&path).is_some_and(|e| e.is_dir);
                            let (icon, icon_color) = if is_dir {
                                (
                                    if entry.is_expanded() {
                                        Lucide::FolderOpen
                                    } else {
                                        Lucide::Folder
                                    },
                                    rgb(0x87a9d6).into(),
                                )
                            } else {
                                file_icon(&path)
                            };
                            let label_color = match panel.git.get(&path) {
                                Some(GitState::Modified) => Some(rgb(0x6897bb).into()),
                                Some(GitState::Added) | Some(GitState::Untracked) => {
                                    Some(rgb(0x629755).into())
                                }
                                Some(GitState::Deleted) => Some(theme.muted_foreground),
                                Some(GitState::Conflict) => Some(theme.danger),
                                None => None,
                            };
                            let view = view.clone();
                            ListItem::new(ix)
                                .w_full()
                                .py(px(1.))
                                .pl(px(14.) * entry.depth() + px(6.))
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .min_w_0()
                                        .when_root(!placeholder, |row| {
                                            row.child(
                                                Icon::new(icon).size_4().text_color(icon_color),
                                            )
                                        })
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(label_color.unwrap_or(if placeholder {
                                                    theme.muted_foreground
                                                } else {
                                                    theme.sidebar_foreground
                                                }))
                                                .child(entry.item().label.clone()),
                                        ),
                                )
                                .on_click(move |_, _, cx| {
                                    if !is_dir && !placeholder {
                                        let path = path.clone();
                                        view.update(cx, |_, cx| {
                                            cx.emit(ProjectEvent::OpenFile(path))
                                        });
                                    }
                                })
                        })
                        .context_menu(move |_ix, entry, menu, _window, cx| {
                            ProjectPanel::build_menu(
                                view_for_menu.clone(),
                                PathBuf::from(entry.item().id.as_ref()),
                                menu,
                                cx,
                            )
                        })
                        .text_sm()
                        .p_1(),
                    )
                    .into_any_element(),
            })
    }
}

trait WhenRoot: Sized {
    fn when_root(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }
}

impl WhenRoot for gpui_kit::Div {}
