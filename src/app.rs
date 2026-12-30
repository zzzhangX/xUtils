use std::{
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use arboard::Clipboard;
use eframe::egui::{
    self, Align, Button, Color32, Context, Frame, Id, Key, KeyboardShortcut, Layout, Modifiers,
    RichText, Stroke, Ui,
    text::{CCursor, CCursorRange},
    vec2,
};

use crate::{
    editor::{
        self, ACCENT, CodeLayout, DEFAULT_CODE_SIZE, ERROR, EditorOptions, FoldedOutput, INK, LINE,
        MUTED,
    },
    json::{self, Error, Indent, Location, Mode, Options, Transform},
    search::ResultSearch,
};

const DEBOUNCE: Duration = Duration::from_millis(300);
const NOTICE_DURATION: Duration = Duration::from_secs(4);
const QUERY_ROW_HEIGHT: f32 = 36.0;
const SEARCH_ROW_HEIGHT: f32 = 36.0;
const CODE_SIZES: [u8; 6] = [11, 13, 15, 17, 20, 24];
const WINDOW_CODE_SIZE: &str = "XUTILS_WINDOW_CODE_SIZE";
const FIND_SHORTCUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
const NEW_WINDOW_SHORTCUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::N);
const MIN_INPUT_PANE: f32 = 258.0;
const MIN_OUTPUT_PANE: f32 = 338.0;
const SURFACE: Color32 = Color32::WHITE;
const BACKGROUND: Color32 = Color32::from_rgb(240, 243, 250);
const ACCENT_TINT: Color32 = Color32::from_rgb(231, 234, 253);
const SUCCESS: Color32 = Color32::from_rgb(16, 111, 83);
const SAMPLE: &str = r#"{"项目":"xUtils","任务":[{"名称":"格式化 JSON","完成":true},{"名称":"检查接口响应","完成":false}],"请求编号":900719925474099312345,"标签":["本地处理","开发工具"],"备注":null}"#;

struct Request {
    revision: u64,
    text: String,
    path: String,
    options: Options,
}

struct Completed {
    revision: u64,
    outcome: Result<Option<PreparedOutput>, Error>,
}

struct PreparedOutput {
    view: FoldedOutput,
    match_count: Option<usize>,
}

impl Completed {
    fn new(revision: u64, result: Result<Transform, Error>) -> Self {
        // 大结果的行索引和折叠范围与格式化一起在后台构建。
        let outcome = result.map(|transform| match transform {
            Transform::Empty => None,
            Transform::Output(text) => Some(PreparedOutput {
                view: FoldedOutput::new(text),
                match_count: None,
            }),
            Transform::Matches { output, count } => Some(PreparedOutput {
                view: FoldedOutput::new(output),
                match_count: Some(count),
            }),
        });
        Self { revision, outcome }
    }
}

struct Worker {
    requests: Sender<Request>,
    results: Receiver<Completed>,
}

impl Worker {
    fn start(ctx: Context) -> std::io::Result<Self> {
        let (requests, work) = mpsc::channel::<Request>();
        let (done, results) = mpsc::channel();
        thread::Builder::new()
            .name("xutils-json".into())
            .spawn(move || {
                while let Ok(request) = work.recv() {
                    let outcome = json::transform(&request.text, &request.path, request.options);
                    if done
                        .send(Completed::new(request.revision, outcome))
                        .is_err()
                    {
                        break;
                    }
                    ctx.request_repaint();
                }
            })?;
        Ok(Self { requests, results })
    }
}

enum Status {
    Empty,
    Pending,
    Ready(Option<usize>),
    Invalid(Error),
    Unavailable,
}

struct Notice {
    message: &'static str,
    color: Color32,
    until: Instant,
}

pub struct JsonApp {
    input: String,
    path: String,
    output: FoldedOutput,
    search: ResultSearch,
    code_size: u8,
    child_windows: Vec<Child>,
    options: Options,
    status: Status,
    input_layout: CodeLayout,
    input_jump: Option<Location>,
    worker: Option<Worker>,
    busy: bool,
    revision: u64,
    ready_at: Option<Instant>,
    notice: Option<Notice>,
}

impl JsonApp {
    pub fn new(ctx: &Context) -> Self {
        let mut style = egui::Style {
            visuals: egui::Visuals::light(),
            ..Default::default()
        };
        style.visuals.override_text_color = Some(INK);
        style.visuals.selection.bg_fill = Color32::from_rgb(206, 214, 251);
        style.visuals.selection.stroke = Stroke::new(1.0, ACCENT);
        style.spacing.button_padding = vec2(10.0, 5.0);
        style.spacing.interact_size.y = 28.0;
        ctx.set_theme(egui::Theme::Light);
        ctx.set_style_of(egui::Theme::Light, style);
        ctx.memory_mut(|memory| memory.request_focus(input_id()));
        Self {
            input: String::new(),
            path: String::new(),
            output: FoldedOutput::default(),
            search: ResultSearch::default(),
            code_size: std::env::var(WINDOW_CODE_SIZE)
                .ok()
                .and_then(|size| size.parse().ok())
                .filter(|size| CODE_SIZES.contains(size))
                .unwrap_or(DEFAULT_CODE_SIZE),
            child_windows: Vec::new(),
            options: Options::default(),
            status: Status::Empty,
            input_layout: CodeLayout::default(),
            input_jump: None,
            worker: Worker::start(ctx.clone()).ok(),
            busy: false,
            revision: 0,
            ready_at: None,
            notice: None,
        }
    }

    fn changed(&mut self, ctx: &Context, delay: Duration) {
        // 输入、路径或设置变更时作废旧结果，防止等待期间复制到上一版内容。
        self.revision = self.revision.wrapping_add(1);
        self.output = FoldedOutput::default();
        self.search.clear_matches();
        self.ready_at = None;
        self.notice = None;
        self.input_jump = None;
        self.status = if self.input.len() > json::MAX_INPUT_BYTES {
            Status::Invalid(Error::InputLimit)
        } else if json::is_empty(&self.input) && !self.has_path() {
            Status::Empty
        } else if self.worker.is_none() {
            Status::Unavailable
        } else {
            self.ready_at = Some(Instant::now() + delay);
            Status::Pending
        };
        ctx.request_repaint();
    }

    fn accept(&mut self, completed: Completed) {
        self.busy = false;
        if completed.revision != self.revision {
            return;
        }
        self.status = match completed.outcome {
            Ok(None) => Status::Empty,
            Ok(Some(output)) => {
                self.output = output.view;
                self.search.rebuild(self.output.full_text());
                Status::Ready(output.match_count)
            }
            Err(error) => Status::Invalid(error),
        };
    }

    fn poll_worker(&mut self, ctx: &Context) {
        if let Some(worker) = &self.worker {
            match worker.results.try_recv() {
                Ok(completed) => self.accept(completed),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.worker_failed(),
            }
        }
        if self.busy {
            return;
        }
        let (Some(ready_at), Some(worker)) = (self.ready_at, self.worker.as_ref()) else {
            return;
        };
        let wait = ready_at.saturating_duration_since(Instant::now());
        if !wait.is_zero() {
            ctx.request_repaint_after(wait);
            return;
        }

        // 线程忙时只保留界面的最新快照，不为每次键入累计过期任务。
        self.ready_at = None;
        self.busy = worker
            .requests
            .send(Request {
                revision: self.revision,
                text: self.input.clone(),
                path: self.path.clone(),
                options: self.options,
            })
            .is_ok();
        if !self.busy {
            self.worker_failed();
        }
    }

    fn worker_failed(&mut self) {
        self.worker = None;
        self.busy = false;
        self.ready_at = None;
        if matches!(self.status, Status::Pending) {
            self.status = Status::Unavailable;
        }
    }

    fn notify(&mut self, ctx: &Context, message: &'static str, color: Color32) {
        self.notice = Some(Notice {
            message,
            color,
            until: Instant::now() + NOTICE_DURATION,
        });
        ctx.request_repaint_after(NOTICE_DURATION);
    }

    fn paste(&mut self, ctx: &Context) {
        match Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
            Ok(text) if !text.is_empty() => self.replace_input(ctx, &text, false),
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => {
                self.notify(ctx, "剪贴板里没有可粘贴的文本。", ERROR);
            }
            Err(_) => self.notify(ctx, "无法读取剪贴板，请重试。", ERROR),
        }
    }

    fn has_path(&self) -> bool {
        !self.path.trim().is_empty()
    }

    fn can_copy(&self) -> bool {
        matches!(self.status, Status::Ready(None | Some(1..)))
    }

    fn copy(&mut self, ctx: &Context) {
        if !self.can_copy() {
            return;
        }
        let message = if matches!(self.status, Status::Ready(Some(_))) {
            "已复制匹配结果"
        } else {
            "已复制完整 JSON"
        };
        match Clipboard::new().and_then(|mut clipboard| clipboard.set_text(self.output.full_text()))
        {
            Ok(()) => self.notify(ctx, message, SUCCESS),
            Err(_) => self.notify(ctx, "无法写入剪贴板，请重试。", ERROR),
        }
    }

    fn replace_input(&mut self, ctx: &Context, replacement: &str, whole: bool) {
        let mut state = egui::TextEdit::load_state(ctx, input_id()).unwrap_or_default();
        let end = self.input.chars().count();
        let before = state
            .cursor
            .char_range()
            .unwrap_or_else(|| CCursorRange::one(CCursor::new(end)));
        let range = if whole {
            0..end
        } else {
            let range = before.as_sorted_char_range();
            range.start.into()..range.end.into()
        };
        let start_byte = char_to_byte(&self.input, range.start);
        let end_byte = char_to_byte(&self.input, range.end);
        let normalized = replacement.replace("\r\n", "\n");

        if self.input.len() - (end_byte - start_byte) + normalized.len() > json::MAX_INPUT_BYTES {
            self.notify(ctx, "粘贴后会超过 1 MiB，请分段处理。", ERROR);
            return;
        }

        // 工具栏改动也加入编辑器的撤销记录，清空或粘贴后可以用系统快捷键撤销。
        let mut undoer = state.undoer();
        undoer.add_undo(&(before, self.input.clone()));
        self.input.replace_range(start_byte..end_byte, &normalized);
        let caret = CCursorRange::one(CCursor::new(range.start + normalized.chars().count()));
        state.cursor.set_char_range(Some(caret));
        state.set_undoer(undoer);
        state.store(ctx, input_id());
        ctx.memory_mut(|memory| memory.request_focus(input_id()));
        self.changed(ctx, Duration::ZERO);
    }

    fn jump_to(&mut self, ctx: &Context, location: Location) {
        let mut state = egui::TextEdit::load_state(ctx, input_id()).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(location.char_index))));
        state.store(ctx, input_id());
        ctx.memory_mut(|memory| memory.request_focus(input_id()));
        self.input_jump = Some(location);
        ctx.request_repaint();
    }

    fn filter_native_paste(&mut self, ctx: &Context) {
        if !ctx.memory(|memory| memory.has_focus(input_id())) {
            return;
        }
        let has_paste = ctx.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Paste(_)))
        });
        if !has_paste {
            return;
        }
        let selected_bytes = egui::TextEdit::load_state(ctx, input_id())
            .and_then(|state| state.cursor.char_range())
            .map_or(0, |cursor| {
                let range = cursor.as_sorted_char_range();
                char_to_byte(&self.input, range.end.into())
                    - char_to_byte(&self.input, range.start.into())
            });
        let room = json::MAX_INPUT_BYTES.saturating_sub(self.input.len() - selected_bytes);
        let mut rejected = false;
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                if matches!(event, egui::Event::Paste(text) if text.len() > room) {
                    rejected = true;
                    false
                } else {
                    true
                }
            });
        });
        if rejected {
            self.notify(ctx, "粘贴后会超过 1 MiB，请分段处理。", ERROR);
        }
    }

    fn input_panel(&mut self, ui: &mut Ui, ctx: &Context, height: f32) {
        pane(ui, height, |ui, height| {
            ui.horizontal(|ui| {
                pane_title(ui, "输入");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(!self.input.is_empty(), button("清空"))
                        .clicked()
                    {
                        self.replace_input(ctx, "", true);
                    }
                    if ui
                        .add_enabled(self.input.is_empty(), button("示例"))
                        .clicked()
                    {
                        self.replace_input(ctx, SAMPLE, true);
                    }
                    if ui.add(button("粘贴")).clicked() {
                        self.paste(ctx);
                    }
                });
            });
            ui.add_space(8.0);
            let error = match &self.status {
                Status::Invalid(error) => error.location(),
                _ => None,
            };
            self.filter_native_paste(ctx);
            let changed = editor::input_editor(
                ui,
                &mut self.input,
                &mut self.input_layout,
                EditorOptions {
                    id: input_id(),
                    size: vec2(ui.available_width(), height),
                    hint: "粘贴或输入 JSON",
                    error,
                    jump: self.input_jump.take(),
                    code_size: self.code_size,
                },
            );
            if changed {
                self.changed(ctx, DEBOUNCE);
            }
            ui.add_space(8.0);
            self.input_footer(ui, ctx);
        });
    }

    fn input_footer(&mut self, ui: &mut Ui, ctx: &Context) {
        ui.horizontal(|ui| {
            if let Status::Invalid(error) = &self.status
                && error.is_input_error()
            {
                let message = error.message();
                let detail = error.detail();
                let location = error.location();
                ui.label(RichText::new(message).size(12.0).color(ERROR));
                if let Some(location) = location {
                    let label = format!("第 {} 行，第 {} 列", location.line, location.column);
                    let mut response = ui.add(button(&label));
                    if let Some(detail) = detail {
                        response = response.on_hover_text(detail);
                    }
                    if response.clicked() {
                        self.jump_to(ctx, location);
                    }
                }
            } else {
                ui.label(
                    RichText::new(if self.input.is_empty() {
                        "支持对象、数组和顶层标量".to_owned()
                    } else {
                        format!("{} UTF-8 字节", self.input.len())
                    })
                    .size(12.0)
                    .color(MUTED),
                );
            }
        });
    }

    fn output_panel(&mut self, ui: &mut Ui, ctx: &Context, height: f32) {
        pane(ui, height, |ui, height| {
            let mut copy_requested = false;
            ui.horizontal(|ui| {
                pane_title(ui, "输出");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (label, hint) = if self.has_path() {
                        ("复制匹配", "复制完整匹配数组")
                    } else {
                        ("复制", "复制完整 JSON")
                    };
                    let copy = button(label)
                        .fill(ACCENT_TINT)
                        .stroke(Stroke::new(1.0, ACCENT_TINT));
                    copy_requested = ui
                        .add_enabled(self.can_copy(), copy)
                        .on_hover_text(hint)
                        .clicked();
                    self.output_options(ui, ctx);
                });
            });
            ui.add_space(8.0);
            self.output_search(ui, ctx);
            ui.add_space(8.0);
            let hint = match &self.status {
                Status::Empty if self.has_path() => "输入 JSON 后查看匹配结果",
                Status::Empty => "格式化结果将在这里显示",
                Status::Pending if self.has_path() => "正在查询 JSONPath…",
                Status::Pending => "正在处理 JSON…",
                Status::Ready(_) => "",
                Status::Invalid(error) if error.is_input_error() => "修正输入后查看结果",
                Status::Invalid(Error::QuerySyntax { .. }) => "修正路径后查看结果",
                Status::Invalid(_) => "",
                Status::Unavailable => "处理线程不可用，请重新打开 xUtils",
            };
            let fold = editor::output_editor(
                ui,
                &mut self.output,
                &mut self.search,
                EditorOptions {
                    id: Id::unique("json-output"),
                    size: vec2(ui.available_width(), height - SEARCH_ROW_HEIGHT),
                    hint,
                    error: None,
                    jump: None,
                    code_size: self.code_size,
                },
            );
            if let Some(index) = fold {
                self.output.toggle(index);
                ctx.request_repaint();
            }
            ui.add_space(8.0);
            self.output_footer(ui, ctx);
            if copy_requested {
                self.copy(ctx);
            }
        });
    }

    fn output_search(&mut self, ui: &mut Ui, ctx: &Context) {
        ui.horizontal(|ui| {
            let id = search_id();
            let focused = ctx.memory(|memory| memory.has_focus(id));
            let enter = focused
                .then(|| {
                    ui.input_mut(|input| {
                        // 非空的输入法组合和提交优先交给编辑器，空提交不应吞掉查找快捷键。
                        if input.events.iter().any(|event| {
                            matches!(
                                event,
                                egui::Event::Ime(egui::ImeEvent::Commit(text)
                                    | egui::ImeEvent::Preedit { text, .. }) if !text.is_empty()
                            )
                        }) {
                            return None;
                        }
                        let (index, backwards) = input.events.iter().enumerate().find_map(
                            |(index, event)| match event {
                                egui::Event::Key {
                                    key: Key::Enter,
                                    pressed: true,
                                    modifiers,
                                    ..
                                } if !modifiers.command && !modifiers.ctrl && !modifiers.alt => {
                                    Some((index, modifiers.shift))
                                }
                                _ => None,
                            },
                        )?;
                        input.events.remove(index);
                        Some(backwards)
                    })
                })
                .flatten();
            let stroke = if focused { ACCENT } else { LINE };
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.search.query)
                    .id(id)
                    .hint_text("查找结果")
                    .return_key(None)
                    .desired_width((ui.available_width() - 172.0).max(65.0))
                    .min_size(vec2(0.0, 28.0))
                    .frame(
                        Frame::new()
                            .fill(BACKGROUND)
                            .corner_radius(6)
                            .stroke(Stroke::new(1.0, stroke))
                            .inner_margin(egui::Margin::symmetric(8, 4)),
                    ),
            );
            if response.changed() {
                self.search.rebuild(self.output.full_text());
            } else if let Some(backwards) = enter {
                self.search.step(backwards);
            }

            let can_step = self.search.position().is_some();
            for (symbol, label, backwards) in
                [("↑", "上一个匹配", true), ("↓", "下一个匹配", false)]
            {
                let button = ui.add_enabled(can_step, button(symbol).min_size(vec2(26.0, 28.0)));
                button
                    .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, can_step, label));
                if button.on_hover_text(label).clicked() {
                    self.search.step(backwards);
                }
            }
            let count = match self.search.position() {
                Some((active, count)) => format!("{active} / {count}"),
                None if self.search.query.is_empty() => String::new(),
                None if matches!(self.status, Status::Pending) => "等待结果".into(),
                None if self.output.full_text().is_empty() => "暂无结果".into(),
                None => "无匹配".into(),
            };
            ui.label(RichText::new(count).size(12.0).color(MUTED));
        });
    }

    fn output_footer(&mut self, ui: &mut Ui, ctx: &Context) {
        let (message, color) = match &self.status {
            Status::Ready(Some(0)) => ("没有匹配结果".into(), MUTED),
            Status::Ready(Some(count)) => (format!("匹配 {count} 项"), SUCCESS),
            Status::Ready(None) => ("JSON 有效".into(), SUCCESS),
            Status::Invalid(Error::QuerySyntax { column, .. }) => {
                (format!("JSONPath 无效 · 第 {column} 列"), ERROR)
            }
            Status::Invalid(error) if !error.is_input_error() => (error.message().into(), ERROR),
            _ => (" ".into(), MUTED),
        };
        ui.horizontal(|ui| {
            let response = ui.label(RichText::new(message).size(12.0).color(color));
            if let Status::Invalid(Error::QuerySyntax { detail, .. }) = &self.status {
                response.on_hover_text(detail);
            }
        });
        ui.add_space(8.0);
        let mut changed = false;
        let mut submit = false;
        ui.horizontal(|ui| {
            let label = ui.label(RichText::new("JSONPath").size(13.0).strong());
            let path_id = Id::unique("json-path");
            let border = if matches!(self.status, Status::Invalid(Error::QuerySyntax { .. })) {
                ERROR
            } else if ctx.memory(|memory| memory.has_focus(path_id)) {
                ACCENT
            } else {
                LINE
            };
            let response = ui
                .add(
                    egui::TextEdit::singleline(&mut self.path)
                        .id(path_id)
                        .font(egui::TextStyle::Monospace)
                        .hint_text("$.任务[*].名称")
                        .frame(
                            Frame::new()
                                .fill(BACKGROUND)
                                .corner_radius(6)
                                .stroke(Stroke::new(1.0, border))
                                .inner_margin(egui::Margin::symmetric(8, 4)),
                        )
                        .desired_width((ui.available_width() - 56.0).max(80.0)),
                )
                .labelled_by(label.id);
            changed = response.changed();
            submit = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui
                .add_enabled(!self.path.is_empty(), button("清除"))
                .clicked()
            {
                self.path.clear();
                submit = true;
            }
        });
        if changed || submit {
            let delay = if submit || !self.has_path() {
                Duration::ZERO
            } else {
                DEBOUNCE
            };
            self.changed(ctx, delay);
        }
    }

    fn output_options(&mut self, ui: &mut Ui, ctx: &Context) {
        let mut next = self.options;
        ui.add_enabled_ui(next.mode == Mode::Pretty, |ui| {
            egui::ComboBox::from_id_salt("indent")
                .width(67.0)
                .selected_text(match next.indent {
                    Indent::Two => "2 空格",
                    Indent::Four => "4 空格",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut next.indent, Indent::Two, "2 空格");
                    ui.selectable_value(&mut next.indent, Indent::Four, "4 空格");
                });
        });
        for (mode, label) in [(Mode::Compact, "压缩"), (Mode::Pretty, "格式化")] {
            if ui.add(button(label).selected(next.mode == mode)).clicked() {
                next.mode = mode;
            }
        }
        if next != self.options {
            self.options = next;
            self.changed(ctx, Duration::ZERO);
        }
    }

    fn workspace(&mut self, ui: &mut Ui, ctx: &Context, height: f32) -> egui::Rect {
        let size = vec2(ui.available_width(), height + 128.0);
        ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
            let width = ui.available_width();
            ui.style_mut().interaction.resize_grab_radius_side = 8.0;
            // 使用 egui 原生拖拽分隔条，两栏到达最小宽度时仍能使用工具栏。
            let panel = egui::Panel::left("json-split")
                .default_size(width / 2.0)
                .size_range(MIN_INPUT_PANE..=(width - MIN_OUTPUT_PANE).max(MIN_INPUT_PANE))
                .resizable(true)
                .show_separator_line(true)
                .frame(Frame::NONE.inner_margin(egui::Margin {
                    right: 8,
                    ..Default::default()
                }))
                .show(ui, |ui| {
                    self.input_panel(ui, ctx, height + QUERY_ROW_HEIGHT)
                });
            let rect = panel.response.rect;
            let grip = egui::Pos2::new(rect.right(), rect.center().y);
            ui.painter().rect_filled(
                egui::Rect::from_center_size(grip, vec2(9.0, 28.0)),
                4.0,
                BACKGROUND,
            );
            for offset in [-6.0, 0.0, 6.0] {
                ui.painter()
                    .circle_filled(grip + vec2(0.0, offset), 1.3, MUTED);
            }
            Frame::NONE
                .inner_margin(egui::Margin {
                    left: 8,
                    ..Default::default()
                })
                .show(ui, |ui| self.output_panel(ui, ctx, height));
            rect
        })
        .inner
    }

    fn new_window(&mut self, ctx: &Context) {
        // 窗口独立持有文档和 egui 状态，关闭发起窗口也不会中断其他窗口。
        let child = std::env::current_exe().and_then(|executable| {
            Command::new(executable)
                .env(WINDOW_CODE_SIZE, self.code_size.to_string())
                .stdin(Stdio::null())
                .spawn()
        });
        match child {
            Ok(child) => {
                self.child_windows.push(child);
                ctx.request_repaint_after(Duration::from_secs(1));
            }
            Err(_) => self.notify(ctx, "无法新建窗口，请重试。", ERROR),
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, ctx: &Context) {
        let previous_size = self.code_size;
        ui.horizontal(|ui| {
            ui.label(RichText::new("xUtils").size(22.0).strong());
            ui.label(RichText::new("JSON 工作台").size(13.0).color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(button("新建窗口"))
                    .on_hover_text(ctx.format_shortcut(&NEW_WINDOW_SHORTCUT))
                    .clicked()
                {
                    self.new_window(ctx);
                }
                ui.separator();
                egui::ComboBox::from_id_salt("code-size")
                    .width(52.0)
                    .selected_text(format!("{} pt", self.code_size))
                    .show_ui(ui, |ui| {
                        for size in CODE_SIZES {
                            ui.selectable_value(&mut self.code_size, size, format!("{size} pt"));
                        }
                    });
                ui.label(RichText::new("代码字号").size(13.0).color(MUTED));
            });
        });
        if self.code_size != previous_size {
            self.search.reveal_current();
        }
    }
}

impl eframe::App for JsonApp {
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.poll_worker(ctx);
        if !self.child_windows.is_empty() {
            // 回收已关闭窗口的子进程，避免长时间运行后累积退出记录。
            self.child_windows
                .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
            if !self.child_windows.is_empty() {
                ctx.request_repaint_after(Duration::from_secs(1));
            }
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.until <= Instant::now())
        {
            self.notice = None;
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input_mut(|input| input.consume_shortcut(&NEW_WINDOW_SHORTCUT)) {
            self.new_window(&ctx);
        }
        if ctx.input_mut(|input| input.consume_shortcut(&FIND_SHORTCUT)) {
            ctx.memory_mut(|memory| memory.request_focus(search_id()));
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BACKGROUND).inner_margin(18))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(12.0, 0.0);
                self.toolbar(ui, &ctx);
                ui.add_space(12.0);
                let height = (ui.available_height() - 106.0 - QUERY_ROW_HEIGHT).max(154.0);
                self.workspace(ui, &ctx, height);
                ui.add_space(12.0);
                if let Some(notice) = &self.notice {
                    ui.label(RichText::new(notice.message).color(notice.color).size(12.0));
                }
            });
    }
}

fn pane(ui: &mut Ui, height: f32, contents: impl FnOnce(&mut Ui, f32)) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(10)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(5.0, 0.0);
            contents(ui, height);
        });
}

fn button(label: &str) -> Button<'_> {
    Button::new(RichText::new(label).size(13.0))
        .corner_radius(6)
        .min_size(vec2(0.0, 28.0))
}

fn pane_title(ui: &mut Ui, label: &str) {
    ui.label(RichText::new(label).size(16.0).strong());
}

fn input_id() -> Id {
    Id::unique("json-input")
}

fn search_id() -> Id {
    Id::unique("result-search")
}

fn char_to_byte(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_the_divider_changes_width_and_keeps_both_panes_usable() {
        let ctx = Context::default();
        let mut app = JsonApp::new(&ctx);
        app.input = format!("\"{}\"", "x".repeat(40 * 1024));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 560.0));
        let mut frame = |events| {
            let mut rect = egui::Rect::NOTHING;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                rect = app.workspace(ui, &ctx, 380.0);
            });
            output.textures_delta.clear();
            rect
        };
        let initial = frame(vec![]);
        let handle = egui::Pos2::new(initial.right(), initial.center().y);
        frame(vec![egui::Event::PointerMoved(handle)]);
        frame(vec![egui::Event::PointerButton {
            pos: handle,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]);
        let narrower = frame(vec![egui::Event::PointerMoved(handle - vec2(85.0, 0.0))]);
        assert!(narrower.width() < initial.width() - 60.0);
        let wider = frame(vec![egui::Event::PointerMoved(handle + vec2(85.0, 0.0))]);
        assert!(wider.width() > initial.width() + 60.0);
        let at_edge = frame(vec![egui::Event::PointerMoved(egui::pos2(950.0, handle.y))]);
        assert!(screen.right() - at_edge.right() >= MIN_OUTPUT_PANE - 1.0);
    }

    fn edit(app: &mut JsonApp, ctx: &Context, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(600.0, 500.0),
            )),
            events,
            ..Default::default()
        };
        let mut frame = ctx.run_ui(input, |ui| app.input_panel(ui, ctx, 300.0));
        // 无窗口测试只验证编辑状态，无需把字体纹理上传给渲染器。
        frame.textures_delta.clear();
    }

    #[test]
    fn editor_accepts_ime_commit_and_can_undo_clear() {
        let ctx = Context::default();
        ctx.set_os(egui::os::OperatingSystem::Mac);
        let mut app = JsonApp::new(&ctx);
        edit(&mut app, &ctx, vec![]);
        edit(&mut app, &ctx, vec![egui::Event::Paste("\"".into())]);
        edit(
            &mut app,
            &ctx,
            vec![egui::Event::Ime(egui::ImeEvent::Preedit {
                text: "zhongwen".into(),
                active_range_chars: None,
            })],
        );
        edit(
            &mut app,
            &ctx,
            vec![
                egui::Event::Ime(egui::ImeEvent::Commit("中文🙂".into())),
                egui::Event::Text("\"".into()),
            ],
        );
        assert_eq!(app.input, "\"中文🙂\"");

        app.replace_input(&ctx, "", true);
        assert!(app.input.is_empty());
        let modifiers = egui::Modifiers {
            mac_cmd: true,
            command: true,
            ..Default::default()
        };
        edit(
            &mut app,
            &ctx,
            vec![
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::Key {
                    key: egui::Key::Z,
                    physical_key: Some(egui::Key::Z),
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
            ],
        );
        assert_eq!(app.input, "\"中文🙂\"");
    }

    #[test]
    fn search_enter_navigates_in_both_directions_with_focus_retained() {
        let ctx = Context::default();
        let mut app = JsonApp::new(&ctx);
        app.output = FoldedOutput::new("[\"中文\",\"中文\"]".into());
        app.search.query = "中文".into();
        app.search.rebuild(app.output.full_text());
        ctx.memory_mut(|memory| memory.request_focus(search_id()));

        for (modifiers, expected) in [(Modifiers::NONE, 2), (Modifiers::SHIFT, 1)] {
            let raw = egui::RawInput {
                events: vec![
                    egui::Event::Ime(egui::ImeEvent::Commit(String::new())),
                    egui::Event::Key {
                        key: Key::Enter,
                        physical_key: Some(Key::Enter),
                        pressed: true,
                        repeat: false,
                        modifiers,
                    },
                ],
                ..Default::default()
            };
            let mut frame = ctx.run_ui(raw, |ui| app.output_search(ui, &ctx));
            frame.textures_delta.clear();
            assert_eq!(app.search.position(), Some((expected, 2)));
            assert!(ctx.memory(|memory| memory.has_focus(search_id())));
        }
    }

    #[test]
    fn stale_worker_results_cannot_replace_current_output() {
        let ctx = Context::default();
        let mut app = JsonApp::new(&ctx);
        app.input = "[2]".into();
        app.changed(&ctx, DEBOUNCE);
        app.accept(Completed::new(0, Ok(Transform::Output("[1]".into()))));
        assert!(matches!(app.status, Status::Pending));
        assert!(app.output.full_text().is_empty());

        app.accept(Completed::new(1, Ok(Transform::Output("[2]".into()))));
        assert!(matches!(app.status, Status::Ready(None)));
        assert_eq!(app.output.full_text(), "[2]");

        app.input.clear();
        app.changed(&ctx, DEBOUNCE);
        app.accept(Completed::new(1, Ok(Transform::Output("[2]".into()))));
        assert!(matches!(app.status, Status::Empty));
        assert!(app.output.full_text().is_empty());
    }

    #[test]
    fn changing_or_clearing_a_query_invalidates_copy_until_the_new_result_arrives() {
        let ctx = Context::default();
        let mut app = JsonApp::new(&ctx);
        app.input = "[0,1]".into();
        app.path = "$[0]".into();
        app.changed(&ctx, DEBOUNCE);
        let first = app.revision;
        app.accept(Completed::new(
            first,
            Ok(Transform::Matches {
                output: "[0]".into(),
                count: 1,
            }),
        ));
        assert!(app.can_copy());

        app.path = "$[9]".into();
        app.changed(&ctx, DEBOUNCE);
        app.accept(Completed::new(
            first,
            Ok(Transform::Matches {
                output: "[0]".into(),
                count: 1,
            }),
        ));
        assert!(!app.can_copy());
        assert!(app.output.full_text().is_empty());
        app.accept(Completed::new(
            app.revision,
            Ok(Transform::Matches {
                output: "[]".into(),
                count: 0,
            }),
        ));
        assert!(!app.can_copy());
        assert_eq!(app.output.full_text(), "[]");

        app.path.clear();
        app.changed(&ctx, Duration::ZERO);
        assert!(!app.can_copy());
        app.accept(Completed::new(
            app.revision,
            Ok(Transform::Output("[0,1]".into())),
        ));
        assert!(app.can_copy());
        assert_eq!(app.output.full_text(), "[0,1]");
    }
}
