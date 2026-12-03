//! Dosyaya git (Cmd+P): bulanık eşleşmeyle dosya adı araması.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, px,
};

use crate::project::{fuzzy_score, relative_display};
use crate::runtime;

pub enum QuickOpenEvent {
    Open(PathBuf),
}

pub struct QuickOpen {
    input: Entity<InputState>,
    root: PathBuf,
    files: Arc<Vec<PathBuf>>,
    matches: Vec<PathBuf>,
    selected: usize,
    loading: bool,
    _task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<QuickOpenEvent> for QuickOpen {}

impl QuickOpen {
    pub fn new(
        root: PathBuf,
        cached: Option<Arc<Vec<PathBuf>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Dosya adı yazın…"));
        input.update(cx, |s, cx| s.focus(window, cx));
        let sub =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.selected = 0;
                        this.refilter(cx);
                    }
                    InputEvent::PressEnter { .. } => this.confirm(window, cx),
                    _ => {}
                },
            );
        let mut this = Self {
            input,
            root: root.clone(),
            files: cached.clone().unwrap_or_default(),
            matches: Vec::new(),
            selected: 0,
            loading: cached.is_none(),
            _task: Task::ready(()),
            _subscriptions: vec![sub],
        };
        if cached.is_none() {
            let fut = runtime::spawn_blocking(move || crate::project::list_files(&root, 100_000));
            this._task = cx.spawn(async move |this, cx| {
                let files = fut.await.unwrap_or_default();
                this.update(cx, |this, cx| {
                    this.files = Arc::new(files);
                    this.loading = false;
                    this.refilter(cx);
                })
                .ok();
            });
        } else {
            this.refilter(cx);
        }
        this
    }

    pub fn files(&self) -> Arc<Vec<PathBuf>> {
        self.files.clone()
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_string();
        let root = self.root.clone();
        let mut scored: Vec<(i64, &PathBuf)> = self
            .files
            .iter()
            .filter_map(|p| {
                let rel = relative_display(Some(&root), p);
                fuzzy_score(&query, &rel).map(|s| (s, p))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        self.matches = scored
            .into_iter()
            .take(80)
            .map(|(_, p)| p.clone())
            .collect();
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.matches.get(self.selected).cloned() {
            cx.emit(QuickOpenEvent::Open(path));
            window.close_dialog(cx);
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "down" => {
                if !self.matches.is_empty() {
                    self.selected = (self.selected + 1) % self.matches.len();
                }
                cx.stop_propagation();
                cx.notify();
            }
            "up" => {
                if !self.matches.is_empty() {
                    self.selected = (self.selected + self.matches.len() - 1) % self.matches.len();
                }
                cx.stop_propagation();
                cx.notify();
            }
            _ => {}
        }
    }
}

impl Render for QuickOpen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let root = self.root.clone();
        v_flex()
            .gap_2()
            .w_full()
            .capture_key_down(cx.listener(Self::on_key))
            .child(Input::new(&self.input).prefix(Icon::new(Lucide::Search).size_4()))
            .child(
                v_flex()
                    .id("quick-open-list")
                    .max_h(px(380.))
                    .overflow_y_scroll()
                    .children(self.matches.iter().enumerate().map(|(ix, path)| {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let dir = relative_display(Some(&root), path.parent().unwrap_or(&root));
                        let selected = ix == self.selected;
                        let p = path.clone();
                        h_flex()
                            .id(SharedString::from(format!("qo-{ix}")))
                            .px_2()
                            .py_1()
                            .gap_2()
                            .rounded(theme.radius)
                            .cursor_pointer()
                            .text_sm()
                            .when_bg(selected, theme.list_active)
                            .hover(|s| s.bg(theme.list_hover))
                            .child(
                                Icon::new(Lucide::File)
                                    .size_4()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(div().child(name))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(dir),
                            )
                            .on_click(cx.listener(move |_, _, window, cx| {
                                cx.emit(QuickOpenEvent::Open(p.clone()));
                                window.close_dialog(cx);
                            }))
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if self.loading {
                        "Dosyalar taranıyor…".to_string()
                    } else {
                        format!("{} dosya · ↑↓ seç · Enter aç · Esc kapat", self.files.len())
                    }),
            )
    }
}

trait WhenBg {
    fn when_bg(self, on: bool, color: gpui_kit::Hsla) -> Self;
}

impl WhenBg for gpui_kit::Stateful<gpui_kit::Div> {
    fn when_bg(self, on: bool, color: gpui_kit::Hsla) -> Self {
        if on { self.bg(color) } else { self }
    }
}
