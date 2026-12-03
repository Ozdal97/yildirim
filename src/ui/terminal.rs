//! Entegre terminal: Alacritty'nin terminal çekirdeği (PTY + VT ayrıştırıcı),
//! GPUI ile çizilir. macOS/Linux'ta giriş kabuğu, Windows'ta ConPTY kullanılır.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use alacritty_terminal::event::{Event as TermEvent, EventListener, Notify, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg, Notifier};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape, NamedColor, Rgb};
use futures::StreamExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{
    App, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable, Font, FontStyle, FontWeight,
    Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _,
    Pixels, Render, ScrollWheelEvent, SharedString, StrikethroughStyle, Styled as _, StyledText,
    Task, TextRun, UnderlineStyle, Window, canvas, div, px, rgb,
};

pub enum TerminalEvent {
    TitleChanged,
    Exited,
}

#[derive(Clone)]
struct Listener(futures::channel::mpsc::UnboundedSender<TermEvent>);

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        let _ = self.0.unbounded_send(event);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GridSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

const FONT_SIZE: f32 = 13.0;
const LINE_HEIGHT: f32 = 18.0;

pub struct TerminalView {
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    focus_handle: FocusHandle,
    pub title: SharedString,
    pub exited: bool,
    size: Rc<Cell<GridSize>>,
    scroll_remainder: f32,
    _events: Task<()>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Başlatılmış PTY ve terminal durumu (görünüm oluşturulmadan önce).
pub struct PtyParts {
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    rx: futures::channel::mpsc::UnboundedReceiver<TermEvent>,
    size: GridSize,
    number: usize,
}

/// Kabuğu bir PTY içinde başlatır.
pub fn spawn_pty(cwd: Option<PathBuf>, number: usize) -> anyhow::Result<PtyParts> {
    let (tx, rx) = futures::channel::mpsc::unbounded::<TermEvent>();
    let listener = Listener(tx);
    let size = GridSize {
        cols: 120,
        rows: 30,
    };
    let term = Arc::new(FairMutex::new(Term::new(
        TermConfig::default(),
        &size,
        listener.clone(),
    )));

    let mut env = HashMap::new();
    env.insert("TERM".to_string(), "xterm-256color".to_string());
    env.insert("COLORTERM".to_string(), "truecolor".to_string());
    env.insert("TERM_PROGRAM".to_string(), "Yildirim".to_string());
    env.insert("PATH".to_string(), crate::env::path_env().to_string());
    if std::env::var_os("LANG").is_none() {
        // Finder'dan açılan uygulamalarda LANG boştur; Türkçe karakterler için UTF-8 şart.
        env.insert("LANG".to_string(), "en_US.UTF-8".to_string());
    }
    let shell = crate::env::default_shell();
    #[cfg(unix)]
    let args = vec!["-l".to_string()];
    #[cfg(not(unix))]
    let args = Vec::new();
    let options = tty::Options {
        shell: Some(tty::Shell::new(shell, args)),
        working_directory: cwd.filter(|p| p.is_dir()).or_else(dirs::home_dir),
        drain_on_exit: true,
        env,
        ..Default::default()
    };
    let window_size = WindowSize {
        num_lines: 30,
        num_cols: 120,
        cell_width: 8,
        cell_height: LINE_HEIGHT as u16,
    };
    let pty = tty::new(&options, window_size, number as u64)?;
    let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)?;
    let sender = event_loop.channel();
    let _io_thread = event_loop.spawn();
    Ok(PtyParts {
        term,
        sender,
        rx,
        size,
        number,
    })
}

impl TerminalView {
    pub fn from_parts(parts: PtyParts, cx: &mut Context<Self>) -> Self {
        let PtyParts {
            term,
            sender,
            mut rx,
            size,
            number,
        } = parts;
        // PTY olaylarını toplayıp kare başına bir kez yeniden çiz.
        let events = cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(Some(more)) = rx.try_next() {
                    batch.push(more);
                }
                let alive = this
                    .update(cx, |this, cx| {
                        for event in batch {
                            this.handle_event(event, cx);
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        Self {
            term,
            sender,
            focus_handle: cx.focus_handle(),
            title: format!("Terminal {number}").into(),
            exited: false,
            size: Rc::new(Cell::new(size)),
            scroll_remainder: 0.0,
            _events: events,
        }
    }

    fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        Notifier(self.sender.clone()).notify(bytes);
    }

    fn handle_event(&mut self, event: TermEvent, cx: &mut Context<Self>) {
        match event {
            TermEvent::PtyWrite(text) => self.write(text.into_bytes()),
            TermEvent::Title(title) => {
                self.title = title.into();
                cx.emit(TerminalEvent::TitleChanged);
            }
            TermEvent::ClipboardStore(_, text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text))
            }
            TermEvent::ClipboardLoad(_, format) => {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|c| c.text())
                    .unwrap_or_default();
                self.write(format(&text).into_bytes());
            }
            TermEvent::ColorRequest(index, format) => {
                let color = self.term.lock().colors()[index].unwrap_or_else(|| default_rgb(index));
                self.write(format(color).into_bytes());
            }
            TermEvent::TextAreaSizeRequest(format) => {
                let s = self.size.get();
                let ws = WindowSize {
                    num_lines: s.rows as u16,
                    num_cols: s.cols as u16,
                    cell_width: 8,
                    cell_height: LINE_HEIGHT as u16,
                };
                self.write(format(ws).into_bytes());
            }
            TermEvent::ChildExit(_) | TermEvent::Exit => {
                self.exited = true;
                cx.emit(TerminalEvent::Exited);
            }
            _ => {}
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

    /// Kabuğa metin gönderir (ör. "Terminalde çalıştır" eylemleri için).
    pub fn send_text(&mut self, text: &str) {
        self.term.lock().scroll_display(Scroll::Bottom);
        self.write(text.as_bytes().to_vec());
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            return;
        };
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if bracketed {
            self.write(format!("\x1b[200~{text}\x1b[201~").into_bytes());
        } else {
            self.write(text.into_bytes());
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let m = &ks.modifiers;

        if m.platform {
            match ks.key.as_str() {
                "v" => self.paste(cx),
                "k" => {
                    let mut term = self.term.lock();
                    term.grid_mut().clear_history();
                    drop(term);
                    self.write(b"\x0c".to_vec());
                }
                // Diğer Cmd kısayolları uygulamaya (sekme kapatma vb.) kalsın.
                _ => return,
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }

        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
        let modifier_code = 1 + (m.shift as u8) + 2 * (m.alt as u8) + 4 * (m.control as u8);
        let arrow = |c: char| -> Vec<u8> {
            if modifier_code > 1 {
                format!("\x1b[1;{modifier_code}{c}").into_bytes()
            } else if app_cursor {
                format!("\x1bO{c}").into_bytes()
            } else {
                format!("\x1b[{c}").into_bytes()
            }
        };
        let tilde = |n: u8| -> Vec<u8> {
            if modifier_code > 1 {
                format!("\x1b[{n};{modifier_code}~").into_bytes()
            } else {
                format!("\x1b[{n}~").into_bytes()
            }
        };

        let bytes: Option<Vec<u8>> = match ks.key.as_str() {
            "enter" => Some(if m.alt {
                b"\x1b\r".to_vec()
            } else {
                b"\r".to_vec()
            }),
            "backspace" => Some(if m.alt {
                b"\x1b\x7f".to_vec()
            } else if m.control {
                b"\x08".to_vec()
            } else {
                b"\x7f".to_vec()
            }),
            "tab" => Some(if m.shift {
                b"\x1b[Z".to_vec()
            } else {
                b"\t".to_vec()
            }),
            "escape" => Some(b"\x1b".to_vec()),
            "up" => Some(arrow('A')),
            "down" => Some(arrow('B')),
            // macOS Terminal alışkanlığı: Option+←/→ kelime atlar.
            "right" if m.alt && !m.shift && !m.control => Some(b"\x1bf".to_vec()),
            "left" if m.alt && !m.shift && !m.control => Some(b"\x1bb".to_vec()),
            "right" => Some(arrow('C')),
            "left" => Some(arrow('D')),
            "home" => Some(arrow('H')),
            "end" => Some(arrow('F')),
            "pageup" => Some(tilde(5)),
            "pagedown" => Some(tilde(6)),
            "delete" => Some(tilde(3)),
            "insert" => Some(tilde(2)),
            "f1" => Some(b"\x1bOP".to_vec()),
            "f2" => Some(b"\x1bOQ".to_vec()),
            "f3" => Some(b"\x1bOR".to_vec()),
            "f4" => Some(b"\x1bOS".to_vec()),
            "f5" => Some(tilde(15)),
            "f6" => Some(tilde(17)),
            "f7" => Some(tilde(18)),
            "f8" => Some(tilde(19)),
            "f9" => Some(tilde(20)),
            "f10" => Some(tilde(21)),
            "f11" => Some(tilde(23)),
            "f12" => Some(tilde(24)),
            "space" if m.control => Some(vec![0]),
            key if m.control && key.chars().count() == 1 => {
                let c = key.chars().next().unwrap_or(' ').to_ascii_lowercase();
                match c {
                    'a'..='z' => Some(vec![c as u8 - b'a' + 1]),
                    '[' | '3' => Some(vec![0x1b]),
                    '\\' | '4' => Some(vec![0x1c]),
                    ']' | '5' => Some(vec![0x1d]),
                    '6' => Some(vec![0x1e]),
                    '/' | '-' | '7' => Some(vec![0x1f]),
                    '@' | '2' => Some(vec![0]),
                    _ => None,
                }
            }
            _ => ks.key_char.as_ref().map(|t| t.as_bytes().to_vec()),
        };

        if let Some(bytes) = bytes {
            self.term.lock().scroll_display(Scroll::Bottom);
            self.write(bytes);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn on_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.pixel_delta(px(LINE_HEIGHT)).y;
        self.scroll_remainder += f32::from(delta) / LINE_HEIGHT;
        let lines = self.scroll_remainder.trunc() as i32;
        if lines != 0 {
            self.scroll_remainder -= lines as f32;
            self.term.lock().scroll_display(Scroll::Delta(lines));
            cx.notify();
        }
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        // PTY olay döngüsünü kapat; kabuk süreci SIGHUP ile sonlanır.
        let _ = self.sender.send(Msg::Shutdown);
    }
}

// --- Renkler --------------------------------------------------------------

const ANSI: [u32; 16] = [
    0x1e1f22, 0xf75464, 0x5fb865, 0xe5b33b, 0x548af7, 0xc77dbb, 0x2aacb8, 0xbcbec4, // normal
    0x6f737a, 0xff7a85, 0x8ad48f, 0xf2c55c, 0x7aa6ff, 0xdf9ed2, 0x56c7d2, 0xffffff, // parlak
];

fn default_rgb(index: usize) -> Rgb {
    let hex = match index {
        0..=15 => ANSI[index],
        16..=231 => {
            let i = index - 16;
            let level = |v: usize| if v == 0 { 0 } else { 55 + v as u32 * 40 };
            (level(i / 36) << 16) | (level((i / 6) % 6) << 8) | level(i % 6)
        }
        232..=255 => {
            let v = 8 + (index as u32 - 232) * 10;
            (v << 16) | (v << 8) | v
        }
        256 => 0xdfe1e5, // ön plan
        257 => 0x1e1f22, // arka plan
        _ => 0xdfe1e5,
    };
    Rgb {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: hex as u8,
    }
}

fn to_hsla(c: Rgb) -> Hsla {
    rgb(((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32).into()
}

fn resolve(
    color: AnsiColor,
    colors: &alacritty_terminal::term::color::Colors,
    fg: Hsla,
    bg: Hsla,
) -> Hsla {
    match color {
        AnsiColor::Spec(rgb) => to_hsla(rgb),
        AnsiColor::Indexed(i) => {
            to_hsla(colors[i as usize].unwrap_or_else(|| default_rgb(i as usize)))
        }
        AnsiColor::Named(named) => match named {
            NamedColor::Foreground | NamedColor::BrightForeground => {
                colors[named].map(to_hsla).unwrap_or(fg)
            }
            NamedColor::Background => colors[named].map(to_hsla).unwrap_or(bg),
            NamedColor::DimForeground => fg.opacity(0.7),
            NamedColor::Cursor => fg,
            other => {
                let idx = other as usize;
                let (base, dim) = if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize)
                    .contains(&idx)
                {
                    (idx - NamedColor::DimBlack as usize, true)
                } else {
                    (idx.min(15), false)
                };
                let c = to_hsla(colors[base].unwrap_or_else(|| default_rgb(base)));
                if dim { c.opacity(0.7) } else { c }
            }
        },
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let dark = theme.is_dark();
        let default_fg: Hsla = if dark {
            rgb(0xdfe1e5).into()
        } else {
            rgb(0x1f2328).into()
        };
        let default_bg: Hsla = if dark {
            rgb(0x1e1f22).into()
        } else {
            rgb(0xffffff).into()
        };
        let cursor_color: Hsla = rgb(0xf5c518).into();
        let focused = self.focus_handle.is_focused(window);

        let font = Font {
            family: theme.mono_font_family.clone(),
            ..Font::default()
        };
        let font_id = window.text_system().resolve_font(&font);
        let cell_width = window
            .text_system()
            .layout_width(font_id, px(FONT_SIZE), 'm');

        // Görünür ızgarayı satır satır metin + renk koşularına çevir.
        let rows = self.size.get().rows;
        let mut lines: Vec<(String, Vec<TextRun>)> = vec![(String::new(), Vec::new()); rows];
        {
            let term = self.term.lock();
            let content = term.renderable_content();
            let offset = content.display_offset as i32;
            let cursor = content.cursor;
            let colors = content.colors;
            let show_cursor = cursor.shape != CursorShape::Hidden && content.display_offset == 0;
            for indexed in content.display_iter {
                let row = indexed.point.line.0 + offset;
                if row < 0 || row as usize >= rows {
                    continue;
                }
                let cell = &indexed.cell;
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let mut fg = resolve(cell.fg, colors, default_fg, default_bg);
                let mut bg = resolve(cell.bg, colors, default_fg, default_bg);
                if cell.flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if cell.flags.contains(Flags::DIM) {
                    fg = fg.opacity(0.7);
                }
                if cell.flags.contains(Flags::HIDDEN) {
                    fg = bg;
                }
                let is_cursor = show_cursor && indexed.point == cursor.point;
                if is_cursor {
                    if focused {
                        fg = default_bg;
                        bg = cursor_color;
                    } else {
                        bg = cursor_color.opacity(0.35);
                    }
                }
                let mut text = String::new();
                text.push(if cell.c == '\0' || cell.c == '\t' {
                    ' '
                } else {
                    cell.c
                });
                if let Some(extra) = cell.zerowidth() {
                    text.extend(extra.iter());
                }
                let cell_font = Font {
                    weight: if cell.flags.contains(Flags::BOLD) {
                        FontWeight::BOLD
                    } else {
                        FontWeight::NORMAL
                    },
                    style: if cell.flags.contains(Flags::ITALIC) {
                        FontStyle::Italic
                    } else {
                        FontStyle::Normal
                    },
                    ..font.clone()
                };
                let background = (bg != default_bg).then_some(bg);
                let underline =
                    cell.flags
                        .intersects(Flags::ALL_UNDERLINES)
                        .then(|| UnderlineStyle {
                            thickness: px(1.),
                            color: Some(fg),
                            wavy: cell.flags.contains(Flags::UNDERCURL),
                        });
                let strikethrough =
                    cell.flags
                        .contains(Flags::STRIKEOUT)
                        .then(|| StrikethroughStyle {
                            thickness: px(1.),
                            color: Some(fg),
                        });

                let (line, runs) = &mut lines[row as usize];
                line.push_str(&text);
                match runs.last_mut() {
                    Some(last)
                        if last.color == fg
                            && last.background_color == background
                            && last.font == cell_font
                            && last.underline == underline
                            && last.strikethrough == strikethrough =>
                    {
                        last.len += text.len();
                    }
                    _ => runs.push(TextRun {
                        len: text.len(),
                        font: cell_font,
                        color: fg,
                        background_color: background,
                        underline,
                        strikethrough,
                    }),
                }
            }
        }

        // Kapladığı alana göre sütun/satır sayısını güncelle.
        let size_cell = self.size.clone();
        let term = self.term.clone();
        let sender = self.sender.clone();
        let entity = cx.entity().downgrade();
        let measure = canvas(
            move |bounds, _window, cx| {
                let cols = ((f32::from(bounds.size.width) - 8.0) / f32::from(cell_width))
                    .floor()
                    .max(10.0) as usize;
                let rows = (f32::from(bounds.size.height) / LINE_HEIGHT)
                    .floor()
                    .max(3.0) as usize;
                let new = GridSize { cols, rows };
                if new != size_cell.get() {
                    size_cell.set(new);
                    term.lock().resize(new);
                    let _ = sender.send(Msg::Resize(WindowSize {
                        num_lines: rows as u16,
                        num_cols: cols as u16,
                        cell_width: f32::from(cell_width) as u16,
                        cell_height: LINE_HEIGHT as u16,
                    }));
                    if let Some(entity) = entity.upgrade() {
                        cx.defer(move |cx| entity.update(cx, |_, cx| cx.notify()));
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        div()
            .id("terminal")
            .track_focus(&self.focus_handle)
            .key_context("Terminal")
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(default_bg)
            .text_color(default_fg)
            .font_family(theme.mono_font_family.clone())
            .text_size(px(FONT_SIZE))
            .line_height(px(LINE_HEIGHT))
            .px_1()
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                }),
            )
            .child(measure)
            .children(lines.into_iter().map(|(text, runs)| {
                div()
                    .h(px(LINE_HEIGHT))
                    .whitespace_nowrap()
                    .child(StyledText::new(text).with_runs(runs))
            }))
    }
}
