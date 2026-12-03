//! Açık bir belgeyi dil sunucusuna bağlar ve editörün LSP arayüzlerini uygular
//! (otomatik tamamlama, hover, tanıma git).

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use gpui_kit::component::input::{
    CompletionProvider, DefinitionProvider, HoverProvider, Rope, RopeExt,
};
use gpui_kit::{App, AppContext as _, Task, Window};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
};
use lsp_types::request::{Completion, Formatting, GotoDefinition, HoverRequest, References};
use lsp_types::{
    CompletionContext, CompletionParams, CompletionResponse, DidChangeTextDocumentParams,
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, DidSaveTextDocumentParams,
    DocumentFormattingParams, FormattingOptions, GotoDefinitionParams, GotoDefinitionResponse,
    Hover, HoverParams, Location, LocationLink, Position, Range, ReferenceContext, ReferenceParams,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentPositionParams, TextEdit, Uri, VersionedTextDocumentIdentifier,
};
use parking_lot::Mutex;

use super::{LspClient, path_to_uri};

struct SyncState {
    version: i32,
    last: Rope,
    closed: bool,
}

/// Dil sunucusunda açık olan bir belge.
pub struct DocumentLsp {
    pub client: Arc<LspClient>,
    pub uri: Uri,
    pub path: PathBuf,
    state: Mutex<SyncState>,
    trigger_chars: Vec<char>,
}

impl DocumentLsp {
    pub fn open(
        client: Arc<LspClient>,
        path: PathBuf,
        language_id: &str,
        text: &Rope,
    ) -> Arc<Self> {
        let uri = path_to_uri(&path);
        client.notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: language_id.to_string(),
                version: 1,
                text: text.to_string(),
            },
        });
        let trigger_chars = client
            .capabilities()
            .completion_provider
            .and_then(|c| c.trigger_characters)
            .unwrap_or_default()
            .iter()
            .filter_map(|s| s.chars().next())
            .collect();
        Arc::new(Self {
            client,
            uri,
            path,
            state: Mutex::new(SyncState {
                version: 1,
                last: text.clone(),
                closed: false,
            }),
            trigger_chars,
        })
    }

    /// Editördeki metin sunucuya en son gönderilenden farklıysa günceller.
    pub fn sync(&self, text: &Rope) {
        let mut state = self.state.lock();
        if state.closed || state.last == *text {
            return;
        }
        state.version += 1;
        state.last = text.clone();
        self.client
            .notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: self.uri.clone(),
                    version: state.version,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: text.to_string(),
                }],
            });
    }

    pub fn did_save(&self, text: &Rope) {
        self.sync(text);
        self.client
            .notify::<DidSaveTextDocument>(DidSaveTextDocumentParams {
                text_document: self.identifier(),
                text: None,
            });
    }

    pub fn close(&self) {
        let mut state = self.state.lock();
        if state.closed {
            return;
        }
        state.closed = true;
        self.client
            .notify::<DidCloseTextDocument>(DidCloseTextDocumentParams {
                text_document: self.identifier(),
            });
    }

    fn identifier(&self) -> TextDocumentIdentifier {
        TextDocumentIdentifier {
            uri: self.uri.clone(),
        }
    }

    fn position_params(&self, text: &Rope, offset: usize) -> TextDocumentPositionParams {
        TextDocumentPositionParams {
            text_document: self.identifier(),
            position: text.offset_to_position(offset),
        }
    }

    /// Belgeyi biçimlendirmek için sunucudan düzenlemeleri ister.
    pub fn format(
        &self,
        text: &Rope,
        tab_size: u32,
    ) -> impl std::future::Future<Output = Result<Vec<TextEdit>>> + Send + 'static + use<> {
        self.sync(text);
        let fut = self.client.request::<Formatting>(DocumentFormattingParams {
            text_document: self.identifier(),
            options: FormattingOptions {
                tab_size,
                insert_spaces: true,
                ..Default::default()
            },
            work_done_progress_params: Default::default(),
        });
        async move { Ok(fut.await?.unwrap_or_default()) }
    }

    /// İmlecin altındaki sembolün kullanıldığı yerler.
    pub fn references(
        &self,
        text: &Rope,
        offset: usize,
    ) -> impl std::future::Future<Output = Result<Vec<Location>>> + Send + 'static + use<> {
        self.sync(text);
        let fut = self.client.request::<References>(ReferenceParams {
            text_document_position: self.position_params(text, offset),
            context: ReferenceContext {
                include_declaration: true,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        });
        async move { Ok(fut.await?.unwrap_or_default()) }
    }

    /// Tanım konumları (editörün yerleşik akışı dışında, ör. kısayol ile).
    pub fn definition_locations(
        &self,
        text: &Rope,
        offset: usize,
    ) -> impl std::future::Future<Output = Result<Vec<LocationLink>>> + Send + 'static + use<> {
        self.sync(text);
        let origin = word_range(text, offset);
        let fut = self.client.request::<GotoDefinition>(GotoDefinitionParams {
            text_document_position_params: self.position_params(text, offset),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        });
        async move { Ok(definition_links(fut.await?, origin)) }
    }
}

impl Drop for DocumentLsp {
    fn drop(&mut self) {
        self.close();
    }
}

/// Editöre takılan LSP sağlayıcısı.
pub struct LspEditorProvider {
    pub doc: Arc<DocumentLsp>,
}

impl CompletionProvider for LspEditorProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        self.doc.sync(text);
        let prefix = word_prefix(text, offset);
        let fut = self.doc.client.request::<Completion>(CompletionParams {
            text_document_position: self.doc.position_params(text, offset),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: Some(trigger),
        });
        cx.background_spawn(async move {
            let response = fut.await?;
            let items = match response {
                None => Vec::new(),
                Some(CompletionResponse::Array(items)) => items,
                Some(CompletionResponse::List(list)) => list.items,
            };
            Ok(CompletionResponse::Array(rank_completions(items, &prefix)))
        })
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        let mut chars = new_text.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            return false;
        };
        ch.is_alphanumeric() || ch == '_' || self.doc.trigger_chars.contains(&ch)
    }
}

impl HoverProvider for LspEditorProvider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        self.doc.sync(text);
        let fut = self.doc.client.request::<HoverRequest>(HoverParams {
            text_document_position_params: self.doc.position_params(text, offset),
            work_done_progress_params: Default::default(),
        });
        cx.background_spawn(async move { fut.await })
    }
}

impl DefinitionProvider for LspEditorProvider {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<LocationLink>>> {
        let fut = self.doc.definition_locations(text, offset);
        cx.background_spawn(fut)
    }
}

fn word_range(text: &Rope, offset: usize) -> Option<Range> {
    let r = text
        .word_range(offset)
        .or_else(|| text.word_range(offset.saturating_sub(1)))?;
    Some(Range {
        start: text.offset_to_position(r.start),
        end: text.offset_to_position(r.end),
    })
}

fn definition_links(
    response: Option<GotoDefinitionResponse>,
    origin: Option<Range>,
) -> Vec<LocationLink> {
    let to_link = |loc: Location| LocationLink {
        origin_selection_range: origin,
        target_uri: loc.uri,
        target_range: loc.range,
        target_selection_range: loc.range,
    };
    match response {
        None => Vec::new(),
        Some(GotoDefinitionResponse::Scalar(loc)) => vec![to_link(loc)],
        Some(GotoDefinitionResponse::Array(locs)) => locs.into_iter().map(to_link).collect(),
        Some(GotoDefinitionResponse::Link(links)) => links
            .into_iter()
            .map(|mut l| {
                if l.origin_selection_range.is_none() {
                    l.origin_selection_range = origin;
                }
                l
            })
            .collect(),
    }
}

/// İmleçten geriye doğru yazılmakta olan kelime.
pub fn word_prefix(text: &Rope, offset: usize) -> String {
    let line_start = text.line_start_offset(text.offset_to_point(offset).row);
    let before = text.slice(line_start..offset).to_string();
    before
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

/// Sunucunun döndürdüğü (bazen binlerce) öğeyi yazılan öneke göre süzüp sıralar.
fn rank_completions(
    items: Vec<lsp_types::CompletionItem>,
    prefix: &str,
) -> Vec<lsp_types::CompletionItem> {
    let needle = prefix.trim_start_matches('$').to_lowercase();
    let mut scored: Vec<(u8, String, lsp_types::CompletionItem)> = items
        .into_iter()
        .filter_map(|item| {
            let key = item
                .filter_text
                .clone()
                .unwrap_or_else(|| item.label.clone());
            let key_lower = key.trim_start_matches('$').to_lowercase();
            let score = if needle.is_empty() {
                2
            } else if key_lower.starts_with(&needle) {
                if key
                    .trim_start_matches('$')
                    .starts_with(prefix.trim_start_matches('$'))
                {
                    0
                } else {
                    1
                }
            } else if is_subsequence(&needle, &key_lower) {
                3
            } else {
                return None;
            };
            let sort = item.sort_text.clone().unwrap_or_else(|| item.label.clone());
            Some((score, sort, item))
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(200)
        .map(|(_, _, item)| item)
        .collect()
}

fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}

/// LSP düzenlemelerini sondan başa doğru sıralar; böylece sırayla uygulandığında
/// önceki düzenlemeler sonrakilerin konumlarını bozmaz.
pub fn sort_edits_descending(mut edits: Vec<TextEdit>) -> Vec<TextEdit> {
    edits.sort_by(|a, b| {
        let key = |p: &Position| (p.line, p.character);
        key(&b.range.start).cmp(&key(&a.range.start))
    });
    edits
}
