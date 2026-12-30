use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Galley, Id, Pos2, Rect, ScrollArea, Sense, Stroke,
    TextBuffer, TextEdit, TextFormat, Ui,
    text::{ByteIndex, LayoutJob, LayoutSection},
    vec2,
};

use crate::{json::Location, search::ResultSearch};

pub const INK: Color32 = Color32::from_rgb(37, 44, 68);
pub const MUTED: Color32 = Color32::from_rgb(92, 104, 132);
pub const LINE: Color32 = Color32::from_rgb(221, 226, 238);
pub const ACCENT: Color32 = Color32::from_rgb(66, 75, 181);
pub const ERROR: Color32 = Color32::from_rgb(163, 49, 64);
const GUTTER: Color32 = Color32::from_rgb(246, 248, 253);
const KEY: Color32 = Color32::from_rgb(63, 69, 165);
const STRING: Color32 = Color32::from_rgb(15, 112, 89);
const SCALAR: Color32 = Color32::from_rgb(148, 77, 21);
pub const DEFAULT_CODE_SIZE: u8 = 13;
const MATCH: Color32 = Color32::from_rgb(255, 242, 193);
const ACTIVE_MATCH: Color32 = Color32::from_rgb(255, 204, 108);
const INPUT_GUTTER: f32 = 61.0;
const OUTPUT_GUTTER: f32 = 76.0;
const DEFER_WRAP_DURING_DRAG_BYTES: usize = 32 * 1024;
const MAX_INPUT_HIGHLIGHT_BYTES: usize = 128 * 1024;
const REFLOW_CHUNK_BYTES: usize = 8 * 1024;
const REFLOW_FRAME_BUDGET: Duration = Duration::from_millis(6);
const MAX_OUTPUT_ROW_BYTES: usize = 1024;

#[derive(Default)]
pub struct CodeLayout {
    current: Option<Arc<Galley>>,
    reflow: Option<Reflow>,
    code_size: u8,
}

impl CodeLayout {
    fn layout(
        &mut self,
        ui: &Ui,
        text: &str,
        wrap_width: f32,
        dragging: bool,
        jump: bool,
        code_size: u8,
    ) -> Arc<Galley> {
        let ppp = ui.pixels_per_point();
        // egui 的排版缓存使用整数宽度。统一缓存键也能避免半像素变化时反复生成排版任务。
        let wrap_width = wrap_width.floor().max(1.0);
        if let Some(galley) = &self.current
            && galley.job.text == text
            && galley.pixels_per_point == ppp
        {
            if self.code_size == code_size && (dragging || galley.job.wrap.max_width == wrap_width)
            {
                self.reflow = None;
                return galley.clone();
            }
            // 只给已有完整排版的大文档分帧换行。文字有更新或需要跳转时立即拿到准确的光标位置。
            if !jump && text.len() > MAX_INPUT_HIGHLIGHT_BYTES {
                if self
                    .reflow
                    .as_ref()
                    .is_none_or(|job| job.width != wrap_width || job.code_size != code_size)
                {
                    self.reflow = Some(Reflow::new(wrap_width, code_size));
                }
                if let Some(job) = &mut self.reflow {
                    match job.advance(ui, text) {
                        Ok(Some(reflowed)) => {
                            self.current = Some(reflowed.clone());
                            self.code_size = code_size;
                            self.reflow = None;
                            return reflowed;
                        }
                        Ok(None) => {
                            ui.ctx().request_repaint();
                            return galley.clone();
                        }
                        Err(()) => {}
                    }
                }
            }
        }
        self.reflow = None;
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(input_job(text, wrap_width, code_size)));
        self.current = Some(galley.clone());
        self.code_size = code_size;
        galley
    }
}

fn input_job(text: &str, wrap_width: f32, code_size: u8) -> LayoutJob {
    let mut job = if text.len() > MAX_INPUT_HIGHLIGHT_BYTES {
        LayoutJob::simple_format(text.to_owned(), code_format(INK, code_size))
    } else {
        highlighted(text, code_size)
    };
    set_wrap(&mut job, wrap_width);
    job
}

fn set_wrap(job: &mut LayoutJob, width: f32) {
    // 长路径和无空格的 JSON 字符串也要在栏内换行。
    job.wrap.max_width = width;
    job.wrap.break_anywhere = true;
    job.keep_trailing_whitespace = true;
}

struct Reflow {
    width: f32,
    code_size: u8,
    offset: usize,
    parts: Vec<Arc<Galley>>,
    soft_seams: Vec<usize>,
    row_count: usize,
    last_frame: Option<u64>,
}

impl Reflow {
    fn new(width: f32, code_size: u8) -> Self {
        Self {
            width,
            code_size,
            offset: 0,
            parts: Vec::new(),
            soft_seams: Vec::new(),
            row_count: 0,
            last_frame: None,
        }
    }

    fn advance(&mut self, ui: &Ui, text: &str) -> Result<Option<Arc<Galley>>, ()> {
        let frame = ui.ctx().cumulative_frame_nr();
        if self.last_frame == Some(frame) {
            return Ok(None);
        }
        self.last_frame = Some(frame);
        let start = Instant::now();
        loop {
            let rest = &text[self.offset..];
            if rest.len() <= REFLOW_CHUNK_BYTES {
                self.parts.push(self.layout_part(ui, rest));
                let job = Arc::new(input_job(text, self.width, self.code_size));
                let mut galley = Galley::concat(job, &self.parts, ui.pixels_per_point());
                // concat 默认给每个接缝加换行，软换行处不能计入额外的字符或行号。
                for &row in &self.soft_seams {
                    galley.rows[row].ends_with_newline = false;
                }
                return Ok(Some(Arc::new(galley)));
            }

            let limit = rest.floor_char_boundary(REFLOW_CHUNK_BYTES);
            let probe = &rest[..limit];
            let (end, hard_break) = self.split_at_row(ui, probe).ok_or(())?;
            let part = self.layout_part(ui, &rest[..end]);
            self.row_count += part.rows.len();
            if !hard_break {
                self.soft_seams.push(self.row_count - 1);
            }
            self.parts.push(part);
            self.offset += end + usize::from(hard_break);

            if start.elapsed() >= REFLOW_FRAME_BUDGET {
                return Ok(None);
            }
        }
    }

    fn split_at_row(&self, ui: &Ui, probe: &str) -> Option<(usize, bool)> {
        if let Some(newline) = probe.rfind('\n')
            && newline >= probe.len() / 2
        {
            return Some((newline, true));
        }

        // 使用 egui 算出的完整视觉行。复杂字形的段落无法安全拆分时，交回 egui 整段排版。
        let preview = self.layout_part(ui, probe);
        let (last, completed) = preview.rows.split_last()?;
        if completed.is_empty() {
            return None;
        }
        let end = if probe.is_ascii() {
            probe.len().checked_sub(last.glyphs.len())?
        } else {
            let count = probe.chars().count().checked_sub(last.glyphs.len())?;
            probe.char_indices().nth(count)?.0
        };
        if end == 0 || end >= probe.len() {
            return None;
        }
        if probe.as_bytes()[end - 1] == b'\n' {
            Some((end - 1, true))
        } else if probe[..end].chars().next_back().is_some_and(simple_glyph)
            && probe[end..].starts_with(simple_glyph)
        {
            Some((end, false))
        } else {
            None
        }
    }

    fn layout_part(&self, ui: &Ui, text: &str) -> Arc<Galley> {
        // 大文档使用同一套纯文本样式，分段边界无需保存高亮状态。
        let mut job = LayoutJob::simple_format(text.to_owned(), code_format(INK, self.code_size));
        set_wrap(&mut job, self.width);
        ui.fonts_mut(|fonts| fonts.layout_job(job))
    }
}

fn simple_glyph(character: char) -> bool {
    // ASCII 和基本汉字通常独立排字。组合标记、变体选择符和其他复杂文字交给整段排版。
    character.is_ascii() || matches!(character, '\u{4e00}'..='\u{9fff}')
}

fn code_row_height(code_size: u8) -> f32 {
    f32::from(code_size) + 8.0
}

fn code_format(color: Color32, code_size: u8) -> TextFormat {
    TextFormat {
        font_id: FontId::monospace(f32::from(code_size)),
        line_height: Some(code_row_height(code_size)),
        color,
        ..Default::default()
    }
}

// 高亮只用于显示。字符串转义和语法是否合法由处理模块判定。
fn highlighted(text: &str, code_size: u8) -> LayoutJob {
    let bytes = text.as_bytes();
    let mut job = LayoutJob::default();
    let mut plain = 0;
    let mut start = 0;
    while start < bytes.len() {
        let (end, color) = match bytes[start] {
            b'"' => {
                let end = quoted_end(bytes, start);
                let key =
                    bytes[end..].iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b':');
                (end, if key { KEY } else { STRING })
            }
            b'-' | b'0'..=b'9' => {
                let length = bytes[start + 1..]
                    .iter()
                    .take_while(|byte| {
                        matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                    })
                    .count();
                (start + 1 + length, SCALAR)
            }
            b't' if bytes[start..].starts_with(b"true") => (start + 4, SCALAR),
            b'f' if bytes[start..].starts_with(b"false") => (start + 5, SCALAR),
            b'n' if bytes[start..].starts_with(b"null") => (start + 4, SCALAR),
            _ => {
                start += 1;
                continue;
            }
        };
        if plain < start {
            job.append(&text[plain..start], 0.0, code_format(INK, code_size));
        }
        job.append(&text[start..end], 0.0, code_format(color, code_size));
        plain = end;
        start = end;
    }
    if plain < text.len() {
        job.append(&text[plain..], 0.0, code_format(INK, code_size));
    }
    if job.sections.is_empty() {
        return LayoutJob::simple_format(text.to_owned(), code_format(INK, code_size));
    }
    job
}

fn quoted_end(bytes: &[u8], start: usize) -> usize {
    let mut cursor = start + 1;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' => cursor += 2,
            b'"' => return cursor + 1,
            _ => cursor += 1,
        }
    }
    bytes.len()
}

struct OutputRow {
    bytes: Range<usize>,
    line: usize,
    continuation: bool,
    split_line: bool,
}

#[derive(Default)]
pub struct FoldedOutput {
    source: String,
    rows: Vec<OutputRow>,
    visible: Vec<usize>,
    ranges: BTreeMap<usize, usize>,
    collapsed: BTreeSet<usize>,
    widest_rendered: Option<(u8, f32)>,
}

impl FoldedOutput {
    pub fn new(source: String) -> Self {
        let mut output = Self {
            source,
            ..Default::default()
        };
        let mut openings = Vec::new();
        let mut offset = 0;
        for (index, line) in output.source.split('\n').enumerate() {
            let first = output.rows.len();
            let split_line = line.len() > MAX_OUTPUT_ROW_BYTES;
            let mut start = 0;

            // 超长单行按 UTF-8 字符边界分成视觉续行，避免一次布局数兆字节的字形。
            loop {
                let end = line.floor_char_boundary((start + MAX_OUTPUT_ROW_BYTES).min(line.len()));
                output.rows.push(OutputRow {
                    bytes: offset + start..offset + end,
                    line: index + 1,
                    continuation: start > 0,
                    split_line,
                });
                if end == line.len() {
                    break;
                }
                start = end;
            }
            offset += line.len() + 1;

            // 格式化结果的结构边界各占一行，引号内的括号不会被识别成折叠点。
            let trimmed = line.trim();
            if trimmed.starts_with(['}', ']'])
                && let Some(opening) = openings.pop()
                && first > opening + 1
            {
                output.ranges.insert(opening, first);
            }
            if trimmed.ends_with(['{', '[']) {
                openings.push(first);
            }
        }
        output.rebuild_visible();
        output
    }

    pub fn full_text(&self) -> &str {
        &self.source
    }

    pub fn toggle(&mut self, index: usize) {
        if self.ranges.contains_key(&index) {
            if !self.collapsed.remove(&index) {
                self.collapsed.insert(index);
            }
            self.rebuild_visible();
        }
    }

    fn rebuild_visible(&mut self) {
        self.visible.clear();
        let mut start = 0;
        // 折叠只更新行索引，所有字节始终从完整结果中读取，复制无需重组文本。
        for &first in &self.collapsed {
            if first >= start {
                self.visible.extend(start..=first);
                start = self.ranges[&first] + 1;
            }
        }
        self.visible.extend(start..self.rows.len());
    }

    fn row_text(&self, index: usize) -> Cow<'_, str> {
        let text = &self.source[self.rows[index].bytes.clone()];
        if self.collapsed.contains(&index) {
            let end = &self.rows[self.ranges[&index]];
            let closing = self.source[end.bytes.clone()].trim_start();
            Cow::Owned(format!("{text} … {closing}"))
        } else {
            Cow::Borrowed(text)
        }
    }

    fn reveal(&mut self, hit: &Range<usize>) -> Option<(usize, usize)> {
        let row_at = |byte| {
            self.rows
                .partition_point(|row| row.bytes.start <= byte)
                .saturating_sub(1)
        };
        let first = row_at(hit.start);
        let last = row_at(hit.end.saturating_sub(1));
        let folded = self.collapsed.len();
        // 只展开遮住这条命中的折叠项，其他折叠状态由用户控制。
        self.collapsed
            .retain(|opening| *opening > last || self.ranges[opening] < first);
        if self.collapsed.len() != folded {
            self.rebuild_visible();
        }
        self.visible
            .binary_search(&first)
            .ok()
            .map(|display| (display, first))
    }

    fn row_job(&self, index: usize, search: &ResultSearch, code_size: u8) -> LayoutJob {
        let row = &self.rows[index];
        let text = self.row_text(index);
        let mut job = if row.split_line {
            LayoutJob::simple_format(text.into_owned(), code_format(INK, code_size))
        } else {
            highlighted(&text, code_size)
        };
        job.keep_trailing_whitespace = true;
        if !self.collapsed.contains(&index) && search.hits_in(row.bytes.clone()).next().is_some() {
            highlight_matches(&mut job, row.bytes.start, search);
        }
        job
    }
}

fn highlight_matches(job: &mut LayoutJob, row_start: usize, search: &ResultSearch) {
    // 按原有语法着色区间补充匹配背景，保留文本和前景颜色。
    for section in std::mem::take(&mut job.sections) {
        let range = section.byte_range.start.0..section.byte_range.end.0;
        let mut push = |range: Range<usize>, format| {
            job.sections.push(LayoutSection {
                leading_space: 0.0,
                wrap_indent: section.wrap_indent,
                byte_range: ByteIndex(range.start)..ByteIndex(range.end),
                format,
            });
        };
        let mut start = range.start;
        for (hit, active) in search.hits_in(row_start + range.start..row_start + range.end) {
            let hit = hit.start - row_start..hit.end - row_start;
            if start < hit.start {
                push(start..hit.start, section.format.clone());
            }
            let mut format = section.format.clone();
            format.background = if active { ACTIVE_MATCH } else { MATCH };
            start = hit.end;
            push(hit, format);
        }
        if start < range.end {
            push(start..range.end, section.format);
        }
    }
}

pub struct EditorOptions {
    pub id: Id,
    pub size: egui::Vec2,
    pub hint: &'static str,
    pub error: Option<Location>,
    pub jump: Option<Location>,
    pub code_size: u8,
}

pub fn input_editor(
    ui: &mut Ui,
    text: &mut String,
    layout: &mut CodeLayout,
    options: EditorOptions,
) -> bool {
    let (rect, _) = ui.allocate_exact_size(options.size, Sense::hover());
    // 固定滚动区的视口。拖动收窄时，旧排版的宽度不能反过来撑开输入栏。
    let mut viewport = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(Align::Min)),
    );
    viewport.shrink_clip_rect(rect);
    ScrollArea::vertical()
        .id_salt(options.id.with("scroll"))
        .auto_shrink([false, false])
        .max_width(options.size.x)
        .max_height(options.size.y)
        .show(&mut viewport, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (gutter, _) = ui.allocate_exact_size(vec2(INPUT_GUTTER, 0.0), Sense::hover());
                // 拖动期间只复用相同文本和缩放比例的排版；栏宽在松手后重新计算。
                let dragging =
                    text.len() >= DEFER_WRAP_DURING_DRAG_BYTES && ui.ctx().dragged_id().is_some();
                let mut layouter = |ui: &Ui, buffer: &dyn TextBuffer, wrap_width: f32| {
                    layout.layout(
                        ui,
                        buffer.as_str(),
                        wrap_width,
                        dragging,
                        options.jump.is_some(),
                        options.code_size,
                    )
                };
                let editor = TextEdit::multiline(text)
                    .id(options.id)
                    .font(FontId::monospace(f32::from(options.code_size)))
                    .desired_width(ui.available_width().max(1.0))
                    .min_size(vec2(0.0, options.size.y - 2.0))
                    .desired_rows(1)
                    .hint_text(options.hint)
                    .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(12, 8)))
                    .layouter(&mut layouter)
                    .show(ui);

                let rect = Rect::from_min_max(
                    gutter.left_top(),
                    Pos2::new(gutter.right(), editor.response.rect.bottom()),
                );
                paint_gutter(ui, rect);
                let clip = ui.clip_rect();
                let row_top = |row: &egui::epaint::text::PlacedRow| editor.galley_pos.y + row.pos.y;
                let rows = &editor.galley.rows;
                let first = rows.partition_point(|row| row_top(row) + row.size.y < clip.top());
                // 软换行只改变屏幕上的行数，诊断和行号仍按输入中的换行符计算。
                let mut logical_line = 1 + rows[..first]
                    .iter()
                    .filter(|row| row.ends_with_newline)
                    .count();
                for (index, row) in rows.iter().enumerate().skip(first) {
                    let top = row_top(row);
                    if top > clip.bottom() {
                        break;
                    }
                    let is_error = options
                        .error
                        .is_some_and(|error| error.line == logical_line);
                    if is_error {
                        ui.painter().rect_filled(
                            Rect::from_min_size(
                                Pos2::new(rect.left(), top),
                                vec2(rect.width(), row.size.y),
                            ),
                            0.0,
                            Color32::from_rgb(251, 230, 233),
                        );
                    }
                    if index == 0 || rows[index - 1].ends_with_newline {
                        paint_line_number(
                            ui,
                            Pos2::new(rect.right() - 8.0, top + row.size.y / 2.0),
                            logical_line,
                            if is_error { ERROR } else { MUTED },
                        );
                    }
                    logical_line += usize::from(row.ends_with_newline);
                }
                if let Some(location) = options.jump {
                    let cursor = egui::text::CCursor::new(location.char_index);
                    let rect = editor
                        .galley
                        .pos_from_cursor(cursor)
                        .translate(editor.galley_pos.to_vec2());
                    ui.scroll_to_rect(rect, Some(Align::Center));
                }
                editor.response.changed()
            })
            .inner
        })
        .inner
}

pub fn output_editor(
    ui: &mut Ui,
    output: &mut FoldedOutput,
    search: &mut ResultSearch,
    options: EditorOptions,
) -> Option<usize> {
    let code_size = options.code_size;
    let row_height = code_row_height(code_size);
    let mut widest = output
        .widest_rendered
        .filter(|(size, _)| *size == code_size)
        .map_or(0.0, |(_, width)| width);
    let target = search.take_reveal().and_then(|hit| {
        let (display, index) = output.reveal(&hit)?;
        Some((display, index, hit.start))
    });
    let scroll = ui
        .allocate_ui_with_layout(options.size, egui::Layout::top_down(Align::Min), |ui| {
            ui.set_min_size(options.size);
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.spacing_mut().interact_size.y = row_height;

            let mut area = ScrollArea::both()
                .id_salt(options.id.with("scroll"))
                .auto_shrink([false, false])
                .max_width(options.size.x)
                .max_height(options.size.y);
            if let Some((display, index, byte)) = target {
                let row = &output.rows[index];
                let char_index = output.source[row.bytes.start..byte].chars().count();
                let job = output.row_job(index, search, code_size);
                let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
                let x = galley
                    .pos_from_cursor(egui::text::CCursor::new(char_index))
                    .min
                    .x;
                // 先设置滚动偏移，让虚拟列表本帧就创建命中行。横向也要带出长行深处的命中。
                area = area
                    .vertical_scroll_offset(
                        ((display as f32 + 0.5) * row_height - options.size.y / 2.0).max(0.0),
                    )
                    .horizontal_scroll_offset(
                        (OUTPUT_GUTTER + 12.0 + x - options.size.x * 0.3).max(0.0),
                    );
            }
            if output.visible.is_empty() {
                return area.show(ui, |ui| {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(OUTPUT_GUTTER + 12.0);
                        ui.label(egui::RichText::new(options.hint).color(MUTED));
                    });
                    None
                });
            }
            // 保留所有行的索引，只创建滚动窗口中的文本控件和字形。
            area.show_rows(ui, row_height, output.visible.len(), |ui, range| {
                let mut toggle = None;
                for display_index in range {
                    let index = output.visible[display_index];
                    let row = &output.rows[index];
                    ui.push_id(index, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let (gutter, _) = ui.allocate_exact_size(
                                vec2(OUTPUT_GUTTER, row_height),
                                Sense::hover(),
                            );
                            paint_gutter(ui, gutter);
                            if row.continuation {
                                ui.painter().text(
                                    Pos2::new(gutter.right() - 24.0, gutter.center().y),
                                    Align2::RIGHT_CENTER,
                                    "↳",
                                    FontId::monospace(11.0),
                                    MUTED,
                                );
                            } else {
                                paint_line_number(
                                    ui,
                                    Pos2::new(gutter.right() - 24.0, gutter.center().y),
                                    row.line,
                                    MUTED,
                                );
                            }
                            if output.ranges.contains_key(&index)
                                && fold_button(
                                    ui,
                                    gutter,
                                    row.line,
                                    output.collapsed.contains(&index),
                                )
                            {
                                toggle = Some(index);
                            }
                            ui.add_space(12.0);
                            let response = ui.add(
                                egui::Label::new(output.row_job(index, search, code_size))
                                    .wrap_mode(egui::TextWrapMode::Extend)
                                    .selectable(true),
                            );
                            widest = widest.max(response.rect.right() - gutter.left() + 12.0);
                        });
                    });
                }
                // 滚过较宽行后维持横向滚动范围，避免换到短行时把视口拉回左端。
                ui.set_min_width(widest);
                toggle
            })
        })
        .inner;
    output.widest_rendered = Some((code_size, widest));
    scroll.inner
}

fn paint_gutter(ui: &Ui, rect: Rect) {
    ui.painter().rect_filled(rect, 0.0, GUTTER);
    ui.painter()
        .vline(rect.right(), rect.y_range(), Stroke::new(1.0, LINE));
}

fn paint_line_number(ui: &Ui, anchor: Pos2, line: usize, color: Color32) {
    ui.painter().text(
        anchor,
        Align2::RIGHT_CENTER,
        line,
        FontId::monospace(11.0),
        color,
    );
}

fn fold_button(ui: &Ui, row: Rect, line: usize, collapsed: bool) -> bool {
    let bounds = Rect::from_center_size(
        Pos2::new(row.right() - 13.0, row.center().y),
        vec2(20.0, row.height()),
    );
    let label = if collapsed { "展开" } else { "折叠" };
    let response = ui.interact(bounds, ui.scope_id().with("fold"), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{label}第 {line} 行"))
    });
    let color = if response.hovered() { ACCENT } else { MUTED };
    let center = bounds.center();
    let points = if collapsed {
        [
            center + vec2(-2.0, -3.0),
            center + vec2(2.0, 0.0),
            center + vec2(-2.0, 3.0),
        ]
    } else {
        [
            center + vec2(-3.0, -1.0),
            center + vec2(0.0, 2.0),
            center + vec2(3.0, -1.0),
        ]
    };
    ui.painter()
        .add(egui::Shape::line(points.to_vec(), Stroke::new(1.4, color)));
    response.on_hover_text(label).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_input_wraps_continuous_text_without_adding_logical_lines() {
        let ctx = egui::Context::default();
        let mut layout = CodeLayout::default();
        let source = format!("\"{}\"\ntrue", "abcdef中🙂".repeat(40));
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let wide = layout.layout(ui, &source, 560.0, false, false, DEFAULT_CODE_SIZE);
            let narrow = layout.layout(ui, &source, 70.0, false, false, DEFAULT_CODE_SIZE);
            assert!(narrow.rows.len() > wide.rows.len());
            assert!(narrow.size().x <= 70.0);
            assert_eq!(
                narrow
                    .rows
                    .iter()
                    .filter(|row| row.ends_with_newline)
                    .count(),
                1
            );
            assert_eq!(narrow.job.text, source);
        });
        frame.textures_delta.clear();
    }

    #[test]
    fn caches_drag_frames_and_reflows_at_the_final_width() {
        let ctx = egui::Context::default();
        let mut layout = CodeLayout::default();
        let source = format!("\"{}\"", "abc中🙂".repeat(5_000));
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let initial = layout.layout(ui, &source, 400.6, false, false, DEFAULT_CODE_SIZE);
            let same_width = layout.layout(ui, &source, 400.2, false, false, DEFAULT_CODE_SIZE);
            let dragging = layout.layout(ui, &source, 250.0, true, false, DEFAULT_CODE_SIZE);
            assert!(Arc::ptr_eq(&initial, &same_width));
            assert!(Arc::ptr_eq(&initial, &dragging));

            let released = layout.layout(ui, &source, 250.0, false, false, DEFAULT_CODE_SIZE);
            assert_eq!(released.job.wrap.max_width, 250.0);
            assert!(released.rows.len() > initial.rows.len());
            assert_eq!(released.job.text, source);

            let updated = layout.layout(ui, "[42]", 180.0, true, false, DEFAULT_CODE_SIZE);
            assert_eq!(updated.job.text, "[42]");
        });
        frame.textures_delta.clear();
    }

    #[test]
    fn cooperative_reflow_keeps_hard_line_breaks_and_cursor_indices() {
        let ctx = egui::Context::default();
        let source = format!(
            "[\n  \"中文🙂{}\",\n  \"{}\"\n]\n",
            "abcdef0123456789".repeat(8_000),
            "分段换行".repeat(2_000)
        );
        let mut reflow = Reflow::new(282.0, DEFAULT_CODE_SIZE);
        let mut result = None;
        for _ in 0..64 {
            let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                result = reflow.advance(ui, &source).expect("source has safe breaks");
            });
            frame.textures_delta.clear();
            if result.is_some() {
                break;
            }
        }
        let result = result.expect("reflow finished");
        assert!(!reflow.soft_seams.is_empty());
        assert_eq!(result.text(), source);
        assert_eq!(result.end().index.0, source.chars().count());
        assert_eq!(
            result
                .rows
                .iter()
                .filter(|row| row.ends_with_newline)
                .count(),
            4
        );
        let mut reconstructed = String::new();
        let mut char_index = 0;
        for (index, row) in result.rows.iter().enumerate() {
            assert!(row.size.x <= result.job.effective_wrap_width() + 0.5);
            if reflow
                .soft_seams
                .binary_search(&(index.saturating_sub(1)))
                .is_ok()
            {
                let cursor = egui::text::CCursor::new(char_index);
                let pos = result.pos_from_cursor(cursor).center();
                assert_eq!(result.cursor_from_pos(pos.to_vec2()).index, cursor.index);
            }
            reconstructed.push_str(&row.text());
            if row.ends_with_newline {
                reconstructed.push('\n');
            }
            char_index += row.char_count_including_newline().0;
        }
        assert_eq!(reconstructed, source);
    }

    fn visible_text(output: &FoldedOutput) -> String {
        output
            .visible
            .iter()
            .map(|&index| output.row_text(index))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn folds_only_structural_lines_and_keeps_original_output() {
        let source = "{\n  \"a\": [\n    \"{\",\n    \"[\",\n    2\n  ],\n  \"b\": {}\n}";
        let mut output = FoldedOutput::new(source.into());
        output.toggle(1);
        assert_eq!(visible_text(&output), "{\n  \"a\": [ … ],\n  \"b\": {}\n}");
        assert_eq!(output.rows[output.visible[2]].line, 7);
        output.toggle(0);
        assert_eq!(visible_text(&output), "{ … }");
        output.toggle(0);
        assert!(visible_text(&output).contains("[ … ],"));
        output.toggle(1);
        assert_eq!(visible_text(&output), source);
        assert_eq!(output.full_text(), source);
    }

    #[test]
    fn reveal_unfolds_only_the_matching_branch_and_highlights_the_original_bytes() {
        let source = "{\n  \"a\": {\n    \"nested\": [\n      \"中文🙂\"\n    ]\n  },\n  \"b\": {\n    \"other\": true\n  }\n}";
        let mut output = FoldedOutput::new(source.into());
        for opening in [1, 2, 6] {
            output.toggle(opening);
        }
        let mut search = ResultSearch::default();
        search.query = "中文🙂".into();
        search.rebuild(output.full_text());

        let hit = search.take_reveal().unwrap();
        assert_eq!(output.reveal(&hit), Some((3, 3)));
        assert_eq!(output.collapsed.iter().copied().collect::<Vec<_>>(), [6]);
        assert_eq!(output.full_text(), source);
        let job = output.row_job(3, &search, 20);
        let active = job
            .sections
            .iter()
            .find(|section| section.format.background == ACTIVE_MATCH)
            .unwrap();
        assert_eq!(
            &job.text[active.byte_range.start.0..active.byte_range.end.0],
            "中文🙂"
        );
        assert_eq!(active.format.color, STRING);
        assert_eq!(active.format.font_id.size, 20.0);
        assert_eq!(active.format.line_height, Some(code_row_height(20)));
    }

    #[test]
    fn changing_code_size_reflows_cached_input_at_the_same_width() {
        let ctx = egui::Context::default();
        let mut layout = CodeLayout::default();
        let text = format!("\"{}\"", "abcdefghij".repeat(10));
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let small = layout.layout(ui, &text, 180.0, false, false, DEFAULT_CODE_SIZE);
            let large = layout.layout(ui, &text, 180.0, false, false, 24);
            assert!(small.rows.len() < large.rows.len());
            assert_eq!(large.job.sections[0].format.font_id.size, 24.0);
            assert_eq!(large.text(), text);
        });
        frame.textures_delta.clear();
    }

    #[test]
    fn indexes_the_last_line_of_large_outputs_without_truncating() {
        let source = "[\n".to_owned() + &"  123456789,\n".repeat(30_000) + "  \"末行\"\n]";
        let output = FoldedOutput::new(source.clone());
        assert_eq!(output.visible.len(), 30_003);
        assert_eq!(output.row_text(output.visible[30_001]), "  \"末行\"");
        assert_eq!(output.full_text(), source);
    }

    #[test]
    fn splits_extremely_long_lines_at_utf8_boundaries_without_losing_text() {
        let source = format!("\"{}\"", "中🙂".repeat(100_000));
        let output = FoldedOutput::new(source.clone());
        assert!(output.rows.len() > 1);
        assert_eq!(output.rows[0].line, 1);
        assert!(!output.rows[0].continuation);
        assert!(
            output.rows[1..]
                .iter()
                .all(|row| row.continuation && row.line == 1)
        );
        let reconstructed: String = output
            .visible
            .iter()
            .map(|&index| output.row_text(index))
            .collect();
        assert_eq!(reconstructed, source);
    }
}
