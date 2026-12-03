//! Dosya konumları listesi: dosyalarda arama sonuçları, kullanımlar, sorunlar.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px, uniform_list,
};

use crate::app_state::flatten;
use crate::runtime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug)]
pub struct LocationEntry {
    pub path: PathBuf,
    /// 0 tabanlı satır ve sütun.
    pub line: u32,
    pub column: u32,
    pub text: String,
    pub severity: Option<Severity>,
}

pub enum LocationEvent {
    Open {
        path: PathBuf,
        line: u32,
        column: u32,
    },
}

/// Basit, sanal kaydırmalı konum listesi.
pub struct LocationList {
    pub entries: Vec<LocationEntry>,
    pub root: Option<PathBuf>,
    pub empty_text: SharedString,
    selected: Option<usize>,
}

impl EventEmitter<LocationEvent> for LocationList {}

impl LocationList {
    pub fn new(empty_text: impl Into<SharedString>) -> Self {
        Self {
            entries: Vec::new(),
            root: None,
            empty_text: empty_text.into(),
            selected: None,
        }
    }

    pub fn set_entries(
        &mut self,
        entries: Vec<LocationEntry>,
        root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.entries = entries;
        self.root = root;
        self.selected = None;
        cx.notify();
    }

    fn display_path(&self, path: &Path) -> String {
        crate::project::relative_display(self.root.as_deref(), path)
    }
}

fn severity_style(sev: Option<Severity>, cx: &gpui_kit::App) -> (Lucide, Hsla) {
    let theme = cx.theme();
    match sev {
        Some(Severity::Error) => (Lucide::CircleX, theme.danger),
        Some(Severity::Warning) => (Lucide::TriangleAlert, theme.warning),
        Some(Severity::Info) => (Lucide::Info, theme.info),
        None => (Lucide::FileText, theme.muted_foreground),
    }
}

impl Render for LocationList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.entries.is_empty() {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(self.empty_text.clone())
                .into_any_element();
        }
        let count = self.entries.len();
        uniform_list(
            "locations",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                let theme = cx.theme().clone();
                range
                    .map(|ix| {
                        let entry = &this.entries[ix];
                        let (icon, color) = severity_style(entry.severity, cx);
                        let file = entry
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let dir = this.display_path(entry.path.parent().unwrap_or(Path::new("")));
                        let selected = this.selected == Some(ix);
                        let (path, line, column) = (entry.path.clone(), entry.line, entry.column);
                        h_flex()
                            .id(ix)
                            .w_full()
                            .h(px(24.))
                            .px_2()
                            .gap_2()
                            .text_sm()
                            .cursor_pointer()
                            .when_selected_bg(selected, theme.list_active)
                            .hover(|s| s.bg(theme.list_hover))
                            .child(Icon::new(icon).size_3p5().text_color(color).flex_shrink_0())
                            .child(div().flex_shrink_0().child(format!("{file}:{}", line + 1)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(dir),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_color(theme.muted_foreground)
                                    .child(entry.text.trim().to_string()),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected = Some(ix);
                                cx.emit(LocationEvent::Open {
                                    path: path.clone(),
                                    line,
                                    column,
                                });
                                cx.notify();
                            }))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .into_any_element()
    }
}

trait SelectedBg {
    fn when_selected_bg(self, selected: bool, color: Hsla) -> Self;
}

impl SelectedBg for gpui_kit::Stateful<gpui_kit::Div> {
    fn when_selected_bg(self, selected: bool, color: Hsla) -> Self {
        if selected { self.bg(color) } else { self }
    }
}

/// Dosyalarda arama paneli.
pub struct SearchPanel {
    pub input: Entity<InputState>,
    pub list: Entity<LocationList>,
    root: Option<PathBuf>,
    case_sensitive: bool,
    regex: bool,
    status: SharedString,
    _task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<LocationEvent> for SearchPanel {}

impl SearchPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Projede ara… (Enter)"));
        let list = cx.new(|_| LocationList::new("Aramak için bir metin yazın ve Enter'a basın"));
        let subs = vec![
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.search(cx);
                }
            }),
            cx.subscribe(&list, |_, _, event: &LocationEvent, cx| {
                let LocationEvent::Open { path, line, column } = event;
                cx.emit(LocationEvent::Open {
                    path: path.clone(),
                    line: *line,
                    column: *column,
                });
            }),
        ];
        Self {
            input,
            list,
            root: None,
            case_sensitive: false,
            regex: false,
            status: "".into(),
            _task: Task::ready(()),
            _subscriptions: subs,
        }
    }

    pub fn set_root(&mut self, root: Option<PathBuf>) {
        self.root = root;
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn set_query(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |s, cx| s.set_value(query, window, cx));
    }

    pub fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_string();
        let Some(root) = self.root.clone() else {
            self.status = "Önce bir proje klasörü açın".into();
            cx.notify();
            return;
        };
        if query.trim().is_empty() {
            return;
        }
        let (regex, case) = (self.regex, self.case_sensitive);
        self.status = "Aranıyor…".into();
        cx.notify();
        let r2 = root.clone();
        let fut =
            runtime::spawn_blocking(move || crate::project::search(&r2, &query, regex, case, 5000));
        self._task = cx.spawn(async move |this, cx| {
            let result = flatten(fut.await);
            this.update(cx, |this, cx| {
                match result {
                    Ok(matches) => {
                        let n = matches.len();
                        this.status = if n >= 5000 {
                            "5000+ sonuç (ilk 5000 gösteriliyor)".into()
                        } else {
                            format!("{n} sonuç").into()
                        };
                        let entries = matches
                            .into_iter()
                            .map(|m| LocationEntry {
                                path: m.path,
                                line: m.line,
                                column: m.column,
                                text: m.line_text,
                                severity: None,
                            })
                            .collect();
                        this.list
                            .update(cx, |l, cx| l.set_entries(entries, Some(root), cx));
                    }
                    Err(err) => this.status = format!("Hata: {err:#}").into(),
                }
                cx.notify();
            })
            .ok();
        });
    }
}

impl Render for SearchPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .p_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div().flex_1().child(
                            Input::new(&self.input)
                                .small()
                                .prefix(Icon::new(Lucide::Search).size_3p5()),
                        ),
                    )
                    .child(
                        Button::new("case")
                            .xsmall()
                            .label("Aa")
                            .tooltip("Büyük/küçük harf duyarlı")
                            .selected(self.case_sensitive)
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.case_sensitive = !this.case_sensitive;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("regex")
                            .xsmall()
                            .label(".*")
                            .tooltip("Düzenli ifade")
                            .selected(self.regex)
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.regex = !this.regex;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .px_2()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.status.clone()),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.list.clone()))
    }
}
