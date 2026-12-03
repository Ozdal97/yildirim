//! Kod editörü sekmesi (PhpStorm / WebStorm / GoLand tarafı).

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::input::{
    Editor, EditorState, Input, InputEvent, InputState, Position, RopeExt as _, TabSize,
};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Task, Window, div, px,
};

use crate::lsp::provider::{DocumentLsp, LspEditorProvider, sort_edits_descending};
use crate::lsp::{LanguageInfo, LspClient, language_for_path, uri_to_path};

pub enum FileEditorEvent {
    DirtyChanged,
    OpenLocation {
        path: PathBuf,
        line: u32,
        column: u32,
    },
    Status(SharedString),
}

pub struct FileEditor {
    pub path: PathBuf,
    pub editor: Entity<EditorState>,
    pub language: LanguageInfo,
    dirty: bool,
    saved: gpui_kit::component::input::Rope,
    disk_mtime: Option<SystemTime>,
    pub lsp: Option<Arc<DocumentLsp>>,
    pub lsp_note: Option<SharedString>,
    /// Alt çubukta gösterilen (proje köküne göre) yol.
    pub display_path: SharedString,
    diagnostics: (usize, usize),
    _sync_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FileEditorEvent> for FileEditor {}

impl FileEditor {
    pub fn new(path: PathBuf, text: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let language = language_for_path(&path);
        let tab = match language.lsp_id {
            "go" | "makefile" => TabSize {
                tab_size: 4,
                hard_tabs: true,
            },
            "php" | "python" | "rust" | "java" => TabSize {
                tab_size: 4,
                hard_tabs: false,
            },
            _ => TabSize {
                tab_size: 2,
                hard_tabs: false,
            },
        };
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language.highlight.to_string())
                .line_number(true)
                .indent_guides(true)
                .tab_size(tab)
                .soft_wrap(false)
                .default_value(text)
        });
        let saved = editor.read(cx).text().clone();

        let sub = cx.subscribe(
            &editor,
            |this: &mut Self, editor, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    let dirty = *editor.read(cx).text() != this.saved;
                    if dirty != this.dirty {
                        this.dirty = dirty;
                        cx.emit(FileEditorEvent::DirtyChanged);
                    }
                    this.schedule_lsp_sync(cx);
                    cx.notify();
                }
            },
        );

        Self {
            disk_mtime: std::fs::metadata(&path).and_then(|m| m.modified()).ok(),
            display_path: path.to_string_lossy().into_owned().into(),
            path,
            editor,
            language,
            dirty: false,
            saved,
            lsp: None,
            lsp_note: None,
            diagnostics: (0, 0),
            _sync_task: Task::ready(()),
            _subscriptions: vec![sub],
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn title(&self) -> SharedString {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into()
    }

    /// Dil sunucusunu bu belgeye bağlar.
    pub fn attach_lsp(&mut self, client: Arc<LspClient>, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().clone();
        let doc = DocumentLsp::open(
            client.clone(),
            self.path.clone(),
            self.language.lsp_id,
            &text,
        );
        let provider = Rc::new(LspEditorProvider { doc: doc.clone() });
        let weak = cx.entity().downgrade();
        let my_path = self.path.clone();
        self.editor.update(cx, |state, cx| {
            let lsp = state.lsp_mut();
            lsp.completion_provider = Some(provider.clone());
            lsp.hover_provider = Some(provider.clone());
            lsp.definition_provider = Some(provider);
            lsp.show_document = Some(Rc::new(move |params, _window, cx| {
                let Some(path) = uri_to_path(&params.uri) else {
                    return false;
                };
                if path == my_path {
                    return false;
                }
                let (line, column) = params
                    .selection
                    .map(|r| (r.start.line, r.start.character))
                    .unwrap_or((0, 0));
                weak.update(cx, |_, cx| {
                    cx.emit(FileEditorEvent::OpenLocation { path, line, column })
                })
                .ok();
                true
            }));
            cx.notify();
        });
        self.lsp = Some(doc);
        self.lsp_note = Some(client.spec.name.into());
        cx.notify();
    }

    pub fn set_lsp_note(&mut self, note: Option<SharedString>, cx: &mut Context<Self>) {
        self.lsp_note = note;
        cx.notify();
    }

    fn schedule_lsp_sync(&mut self, cx: &mut Context<Self>) {
        if self.lsp.is_none() {
            return;
        }
        self._sync_task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            this.update(cx, |this, cx| {
                if let Some(doc) = &this.lsp {
                    doc.sync(this.editor.read(cx).text());
                }
            })
            .ok();
        });
    }

    pub fn set_diagnostics(
        &mut self,
        diagnostics: Vec<lsp_types::Diagnostic>,
        cx: &mut Context<Self>,
    ) {
        let errors = diagnostics
            .iter()
            .filter(|d| d.severity == Some(lsp_types::DiagnosticSeverity::ERROR))
            .count();
        let warnings = diagnostics
            .iter()
            .filter(|d| d.severity == Some(lsp_types::DiagnosticSeverity::WARNING))
            .count();
        self.diagnostics = (errors, warnings);
        self.editor.update(cx, |state, cx| {
            if let Some(set) = state.diagnostics_mut() {
                set.clear();
                set.extend(diagnostics);
            }
            cx.notify();
        });
        cx.notify();
    }

    pub fn save(&mut self, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let text = self.editor.read(cx).text().clone();
        std::fs::write(&self.path, text.to_string())?;
        self.disk_mtime = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        self.saved = text.clone();
        if let Some(doc) = &self.lsp {
            doc.did_save(&text);
        }
        if self.dirty {
            self.dirty = false;
            cx.emit(FileEditorEvent::DirtyChanged);
        }
        cx.notify();
        Ok(())
    }

    /// Dosya diskte değiştiyse ve kaydedilmemiş değişiklik yoksa yeniden yükler.
    pub fn reload_if_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mtime = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        if mtime.is_none() || mtime == self.disk_mtime || self.dirty {
            return;
        }
        let Ok(text) = crate::project::read_text_file(&self.path) else {
            return;
        };
        self.disk_mtime = mtime;
        if *self.editor.read(cx).text() == text.as_str() {
            return;
        }
        let cursor = self.editor.read(cx).cursor_position();
        self.editor.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_cursor_position(cursor, window, cx);
        });
        self.saved = self.editor.read(cx).text().clone();
        if let Some(doc) = &self.lsp {
            doc.sync(&self.saved);
        }
        cx.notify();
    }

    pub fn go_to(&mut self, line: u32, column: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |state, cx| {
            state.set_cursor_position(Position::new(line, column), window, cx);
            state.focus(window, cx);
        });
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Kodu biçimlendirir: LSP varsa sunucuyla, yoksa dile özgü yerleşik biçimlendiriciyle.
    pub fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(doc) = self.lsp.clone() {
            let text = self.editor.read(cx).text().clone();
            let fut = doc.format(&text, 4);
            let editor = self.editor.clone();
            cx.spawn_in(window, async move |this, cx| {
                match cx.background_spawn(fut).await {
                    Ok(edits) if !edits.is_empty() => {
                        let edits = sort_edits_descending(edits);
                        editor
                            .update_in(cx, |state, window, cx| {
                                state.apply_lsp_edits(&edits, window, cx)
                            })
                            .ok();
                    }
                    Ok(_) => {}
                    Err(err) => {
                        this.update(cx, |_, cx| {
                            cx.emit(FileEditorEvent::Status(
                                format!("Biçimlendirilemedi: {err:#}").into(),
                            ))
                        })
                        .ok();
                    }
                }
            })
            .detach();
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        let formatted = match self.language.lsp_id {
            "json" => serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| serde_json::to_string_pretty(&v).ok()),
            "sql" => Some(crate::ui::sql_console::format_sql(&text)),
            _ => None,
        };
        if let Some(formatted) = formatted {
            self.editor
                .update(cx, |state, cx| state.replace_all(formatted, window, cx));
        } else {
            cx.emit(FileEditorEvent::Status(
                "Bu dil için biçimlendirici yok (dil sunucusu kurulu değil)".into(),
            ));
        }
    }

    /// İmlecin altındaki sembolün kullanımlarını bulur.
    pub fn references(
        &self,
        cx: &gpui_kit::App,
    ) -> Option<
        impl std::future::Future<Output = anyhow::Result<Vec<lsp_types::Location>>>
        + Send
        + 'static
        + use<>,
    > {
        let doc = self.lsp.as_ref()?;
        let state = self.editor.read(cx);
        Some(doc.references(state.text(), state.cursor()))
    }

    pub fn word_at_cursor(&self, cx: &gpui_kit::App) -> String {
        let state = self.editor.read(cx);
        let selected = state.selected_value().to_string();
        if !selected.is_empty() && !selected.contains('\n') {
            return selected;
        }
        state.text().word_at(state.cursor())
    }

    pub fn go_to_line_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("satır[:sütun]"));
        input.update(cx, |s, cx| s.focus(window, cx));
        let editor = self.editor.clone();
        let pos = editor.read(cx).cursor_position();
        let hint = format!("Şu an: {}:{}", pos.line + 1, pos.character + 1);
        window.open_dialog(cx, move |dialog, _, _| {
            let input2 = input.clone();
            let editor = editor.clone();
            dialog
                .title("Satıra Git")
                .w(px(360.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(Input::new(&input))
                        .child(div().text_xs().child(hint.clone())),
                )
                .on_ok(move |_, window, cx| {
                    let query = input2.read(cx).value().to_string();
                    let mut parts = query.split(':').map(|s| s.trim().parse::<u32>().ok());
                    let Some(Some(line)) = parts.next() else {
                        return false;
                    };
                    let column = parts.next().flatten().unwrap_or(1);
                    editor.update(cx, |state, cx| {
                        state.set_cursor_position(
                            Position::new(line.saturating_sub(1), column.saturating_sub(1)),
                            window,
                            cx,
                        );
                    });
                    true
                })
        });
    }
}

impl Drop for FileEditor {
    fn drop(&mut self) {
        if let Some(doc) = &self.lsp {
            doc.close();
        }
    }
}

impl Render for FileEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let state = self.editor.read(cx);
        let pos = state.cursor_position();
        let (errors, warnings) = self.diagnostics;
        let lsp_label: SharedString = match &self.lsp_note {
            Some(n) => n.clone(),
            None if self.language.server.is_some() => "LSP yok".into(),
            None => "".into(),
        };

        v_flex()
            .size_full()
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.editor)
                        .bordered(false)
                        .h_full()
                        .font_family(theme.mono_font_family.clone())
                        .text_size(px(13.)),
                ),
            )
            .child(
                h_flex()
                    .h(px(22.))
                    .px_2()
                    .gap_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(self.display_path.clone()),
                    )
                    .when_some_diag(errors, warnings, theme.danger, theme.warning)
                    .child(div().child(format!("{}:{}", pos.line + 1, pos.character + 1)))
                    .child(div().child(self.language.display))
                    .child(div().child("UTF-8"))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Icon::new(Lucide::Zap).size_3())
                            .child(lsp_label),
                    ),
            )
    }
}

trait DiagBadge {
    fn when_some_diag(
        self,
        errors: usize,
        warnings: usize,
        err: gpui_kit::Hsla,
        warn: gpui_kit::Hsla,
    ) -> Self;
}

impl DiagBadge for gpui_kit::Div {
    fn when_some_diag(
        self,
        errors: usize,
        warnings: usize,
        err: gpui_kit::Hsla,
        warn: gpui_kit::Hsla,
    ) -> Self {
        let mut this = self;
        if errors > 0 {
            this = this.child(
                h_flex()
                    .gap_1()
                    .text_color(err)
                    .child(Icon::new(Lucide::CircleX).size_3())
                    .child(errors.to_string()),
            );
        }
        if warnings > 0 {
            this = this.child(
                h_flex()
                    .gap_1()
                    .text_color(warn)
                    .child(Icon::new(Lucide::TriangleAlert).size_3())
                    .child(warnings.to_string()),
            );
        }
        this
    }
}
