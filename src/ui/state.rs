use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use crate::{
    project::ProjectState,
    runtime::{
        CANCELLED_BY_USER, COMPACTION_MARKER, Event, FileContent, ImageContent, Message, ToolCall,
        UserPrompt,
    },
    tool::ExecutionPlan,
};

const IMAGE_SENTINEL: char = '\u{fffc}';

#[derive(Clone, Copy)]
pub enum MessageKind {
    User,
    /// A message sent while the model's turn is in progress.
    Steer,
    Assistant,
    /// An intermediate assistant message whose turn ended in tool calls
    /// rather than a final answer.
    Status,
    System,
    Error,
}

#[derive(Clone, Copy)]
pub enum ToolStatus {
    Streaming,
    Pending,
    WaitingApproval,
    Running,
    Done,
    Failed,
}

#[derive(Default)]
pub struct ToolCounter {
    chars: usize,
    line_breaks: usize,
    multiline: bool,
    trailing_backslashes: usize,
}

#[derive(Default)]
pub struct Elapsed {
    started: Option<Instant>,
    duration: Option<Duration>,
}

impl Elapsed {
    fn started() -> Self {
        Self {
            started: Some(Instant::now()),
            duration: Some(Duration::ZERO),
        }
    }

    fn finish(&mut self) {
        if let Some(started) = self.started.take() {
            *self.duration.get_or_insert(Duration::ZERO) += started.elapsed();
        }
    }

    fn resume(&mut self) {
        if self.started.is_none() {
            self.started = Some(Instant::now());
            self.duration.get_or_insert(Duration::ZERO);
        }
    }

    pub fn value(&self) -> Option<Duration> {
        self.duration.map(|duration| {
            duration
                + self
                    .started
                    .map_or(Duration::ZERO, |started| started.elapsed())
        })
    }
}

impl ToolCounter {
    fn push(&mut self, text: &str) {
        self.chars += text.chars().count();
        let mut line_breaks = 0;
        for character in text.chars() {
            match character {
                '\\' => self.trailing_backslashes += 1,
                'n' if self.trailing_backslashes % 2 == 1 => {
                    line_breaks += 1;
                    self.trailing_backslashes = 0;
                }
                '\n' => {
                    line_breaks += 1;
                    self.trailing_backslashes = 0;
                }
                _ => self.trailing_backslashes = 0,
            }
        }
        self.line_breaks += line_breaks;
        self.multiline |= line_breaks > 0;
    }

    pub fn label(&self) -> String {
        if self.multiline {
            format!("{} lines", self.line_breaks + 1)
        } else {
            format!("{} chars", self.chars)
        }
    }
}

pub enum ChatBlock {
    Message {
        label: String,
        content: String,
        images: Vec<ImageContent>,
        model: String,
        kind: MessageKind,
        expanded: bool,
        /// For the System "context compacted" marker: what the context was
        /// compacted to, rendered as a collapsible section under the message.
        summary: Option<String>,
        /// Total time the turn took, on the turn's final assistant message.
        duration: Option<Duration>,
    },
    Thinking {
        content: String,
        expanded: bool,
        elapsed: Elapsed,
    },
    Tool {
        call_id: Option<String>,
        name: String,
        arguments: String,
        output: Option<String>,
        file: Option<FileContent>,
        diff: Option<String>,
        status: ToolStatus,
        expanded: bool,
        counter: ToolCounter,
        elapsed: Elapsed,
    },
}

pub struct UiState {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub approval_id: Option<String>,
    pub settings_revision: u64,
    pub session_catalog: Vec<crate::session::SessionInfo>,
    pub block_ids: Vec<String>,
    pub raw_view: Option<std::cell::RefCell<super::raw::RawView>>,
    pub input: String,
    pub blocks: Vec<ChatBlock>,
    /// Content revision per block, parallel to `blocks`. Bumped whenever a
    /// mutation changes what a block renders, so the render cache only
    /// re-renders the blocks that actually changed.
    pub render_revisions: Vec<u64>,
    /// Bumped whenever a diff source (git diff, fullscreen tool diff)
    /// changes, so rendered diff lines can be memoized.
    pub diff_generation: u64,
    /// Bumped whenever the block list changes structure (rebuilt or
    /// inserted into), so the per-index render cache can be dropped.
    pub layout_generation: u64,
    pub generating: bool,
    compacting: bool,
    pub connecting: bool,
    pub waiting: bool,
    pub tool_running: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub scroll: u16,
    pub chat_scroll_max: u16,
    pub session: String,
    pub total_tokens: u64,
    pub total_cost: Option<f64>,
    pub context_tokens: u64,
    pub max_context_tokens: u64,
    pub model: String,
    pub reasoning_effort: Option<crate::runtime::ReasoningEffort>,
    /// The session's selected agent ID; `None` is the built-in assistant.
    pub agent: Option<String>,
    /// The selectable agents, for the picker and display names.
    pub agents: Vec<crate::agent::AgentInfo>,
    /// The child session the active `subagent` call is waiting on, if any.
    pub delegation: Option<String>,
    /// The child sessions this session created, with terminal state.
    pub children: Vec<crate::core::state::ChildLink>,
    pub parent: Option<crate::session::ParentRef>,
    pub project: ProjectState,
    pub approval: Option<ToolCall>,
    pub palette_selected: usize,
    pub thinking_expanded: bool,
    pub tools_expanded: bool,
    pub git_panel: bool,
    pub git_panel_width: Option<u16>,
    pub git_split_dragging: bool,
    pub git_fullscreen_diff: bool,
    pub fullscreen_tool_diff: Option<String>,
    pub git_status_scroll: u16,
    pub git_diff_scroll: u16,
    pub plan: Option<ExecutionPlan>,
    pub plan_panel: bool,
    pub plan_panel_height: Option<u16>,
    pub plan_split_dragging: bool,
    pub plan_scroll: u16,
    pub search: Option<ChatSearch>,
    pub model_picker: Option<ModelPicker>,
    pub agent_picker: Option<AgentPicker>,
    pub session_picker: Option<SessionPicker>,
    pub recent_models: Vec<String>,
    pub recent_commands: Vec<String>,
    pub image_cell_size: Option<(u16, u16)>,
    generation_started: Option<Instant>,
    generated_bytes: usize,
    reported_generation_duration: Duration,
    reported_output_tokens: u64,
    average_generation_speed: Option<f64>,
    assistant: Option<usize>,
    reasoning: Option<usize>,
    response_model: String,
    tool_drafts: BTreeMap<usize, usize>,
    /// Where the current model response's blocks start in `blocks`, so a
    /// broken reply can be dropped whole when the request is retried.
    response_blocks: usize,
    tool_calls: BTreeMap<String, usize>,
    selected: Option<usize>,
    input_cursor: usize,
    pasted: Vec<PastedRange>,
    input_images: Vec<InputImage>,
    next_input_image_id: u64,
    pub text_selection: Option<TextSelection>,
    pub selection_anchor: Option<TextPoint>,
    pub input_selection: Option<TextSelection>,
    pub input_selection_anchor: Option<TextPoint>,
    toast: Option<Toast>,
}

pub struct ChatSearch {
    pub query: String,
    pub cursor: usize,
    pub current: usize,
    pub total: usize,
}

#[derive(Default)]
pub struct ModelPicker {
    pub query: String,
    pub cursor: usize,
    pub selected: usize,
}

#[derive(Default)]
pub struct AgentPicker {
    pub query: String,
    pub cursor: usize,
    pub selected: usize,
}

#[derive(Default)]
pub struct SessionPicker {
    pub query: String,
    pub cursor: usize,
    pub selected: usize,
    pub sessions: Vec<crate::session::SessionInfo>,
}

impl ChatSearch {
    pub fn insert_char(&mut self, character: char) {
        self.query.insert(self.cursor, character);
        self.cursor += character.len_utf8();
    }

    pub fn backspace(&mut self) {
        let Some((start, _)) = self.query[..self.cursor].char_indices().next_back() else {
            return;
        };
        self.query.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub fn move_left(&mut self) {
        if let Some((start, _)) = self.query[..self.cursor].char_indices().next_back() {
            self.cursor = start;
        }
    }

    pub fn move_right(&mut self) {
        if let Some(character) = self.query[self.cursor..].chars().next() {
            self.cursor += character.len_utf8();
        }
    }

    pub fn move_word_left(&mut self) {
        self.cursor = previous_word_start(&self.query, self.cursor);
    }

    pub fn move_word_right(&mut self) {
        self.cursor = next_word_start(&self.query, self.cursor);
    }

    pub fn delete_word_back(&mut self) {
        let start = previous_word_start(&self.query, self.cursor);
        self.query.replace_range(start..self.cursor, "");
        self.cursor = start;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextPoint {
    pub row: u16,
    pub column: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextSelection {
    pub start: TextPoint,
    pub end: TextPoint,
}

struct Toast {
    message: String,
    expires: Instant,
}

#[derive(Clone)]
struct PastedRange {
    start: usize,
    end: usize,
    chars: usize,
}

#[derive(Clone)]
struct InputImage {
    id: u64,
    start: usize,
    end: usize,
    label: String,
    started: Instant,
    image: Option<ImageContent>,
}

impl UiState {
    pub fn new() -> Self {
        Self {
            session_id: String::new(),
            turn_id: None,
            approval_id: None,
            settings_revision: 0,
            session_catalog: Vec::new(),
            block_ids: Vec::new(),
            raw_view: None,
            input: String::new(),
            blocks: Vec::new(),
            generating: false,
            compacting: false,
            connecting: false,
            waiting: false,
            tool_running: false,
            error: None,
            notice: None,
            scroll: 0,
            chat_scroll_max: 0,
            session: String::new(),
            total_tokens: 0,
            total_cost: None,
            context_tokens: 0,
            max_context_tokens: 0,
            model: String::new(),
            reasoning_effort: None,
            agent: None,
            agents: Vec::new(),
            delegation: None,
            children: Vec::new(),
            parent: None,
            project: ProjectState::default(),
            approval: None,
            palette_selected: 0,
            thinking_expanded: false,
            tools_expanded: false,
            git_panel: true,
            git_panel_width: None,
            git_split_dragging: false,
            git_fullscreen_diff: false,
            fullscreen_tool_diff: None,
            git_status_scroll: 0,
            git_diff_scroll: 0,
            plan: None,
            plan_panel: false,
            plan_panel_height: None,
            plan_split_dragging: false,
            plan_scroll: 0,
            search: None,
            model_picker: None,
            agent_picker: None,
            session_picker: None,
            recent_models: Vec::new(),
            recent_commands: Vec::new(),
            image_cell_size: None,
            generation_started: None,
            generated_bytes: 0,
            reported_generation_duration: Duration::ZERO,
            reported_output_tokens: 0,
            average_generation_speed: None,
            assistant: None,
            reasoning: None,
            response_model: String::new(),
            tool_drafts: BTreeMap::new(),
            response_blocks: 0,
            tool_calls: BTreeMap::new(),
            selected: None,
            input_cursor: 0,
            pasted: Vec::new(),
            input_images: Vec::new(),
            next_input_image_id: 0,
            text_selection: None,
            selection_anchor: None,
            input_selection: None,
            input_selection_anchor: None,
            toast: None,
            render_revisions: Vec::new(),
            diff_generation: 0,
            layout_generation: 0,
        }
    }

    /// The display name of the selected agent; the ID when the agent is no
    /// longer in the catalog.
    pub fn agent_name(&self) -> Option<String> {
        let id = self.agent.as_deref().unwrap_or("assistant");
        Some(
            self.agents
                .iter()
                .find(|agent| agent.id == id)
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| {
                    if id == "assistant" {
                        "Assistant".into()
                    } else {
                        id.into()
                    }
                }),
        )
    }

    /// Appends a block with a fresh render revision.
    fn push_block(&mut self, block: ChatBlock) {
        self.render_revisions.push(0);
        self.blocks.push(block);
    }

    /// Marks the block at `index` as changed so the render cache re-renders it.
    fn bump_render(&mut self, index: usize) {
        if let Some(revision) = self.render_revisions.get_mut(index) {
            *revision += 1;
        }
    }

    /// A model turn that requested tools is an intermediate status, not a
    /// final answer: relabel the current assistant message once the first
    /// tool call starts streaming.
    fn mark_assistant_status(&mut self) {
        if let Some(assistant) = self.assistant
            && let ChatBlock::Message { kind, label, .. } = &mut self.blocks[assistant]
            && matches!(*kind, MessageKind::Assistant)
        {
            *kind = MessageKind::Status;
            *label = "Status".into();
            self.bump_render(assistant);
        }
    }

    pub fn take_input(&mut self) -> Option<UserPrompt> {
        let content = self.input.replace(IMAGE_SENTINEL, "").trim().to_owned();
        if (content.is_empty() && self.input_images.is_empty()) || self.image_loading() {
            return None;
        }
        let images = std::mem::take(&mut self.input_images)
            .into_iter()
            .map(|item| item.image.unwrap())
            .collect();
        self.input.clear();
        self.input_cursor = 0;
        self.pasted.clear();
        self.error = None;
        self.notice = None;
        self.scroll = 0;
        self.clear_input_selection();
        Some(UserPrompt { content, images })
    }

    pub fn set_input(&mut self, input: String) {
        self.input = input;
        self.input_cursor = self.input.len();
        self.pasted.clear();
        self.input_images.clear();
        self.palette_selected = 0;
        self.clear_input_selection();
    }

    pub fn clear_input(&mut self) {
        self.set_input(String::new());
    }

    /// Drops any in-progress composer selection. Called whenever the input
    /// text changes, since a stale highlight would no longer line up.
    fn clear_input_selection(&mut self) {
        self.input_selection = None;
        self.input_selection_anchor = None;
    }

    pub fn insert_char(&mut self, character: char) {
        self.shift_input_items(self.input_cursor, character.len_utf8() as isize);
        self.input.insert(self.input_cursor, character);
        self.input_cursor += character.len_utf8();
        self.clear_input_selection();
    }

    pub fn insert_paste(&mut self, text: &str, collapse_at: usize) {
        let chars = text.chars().count();
        let start = self.input_cursor;
        self.shift_input_items(start, text.len() as isize);
        self.input.insert_str(start, text);
        self.input_cursor += text.len();
        if chars > collapse_at {
            self.pasted.push(PastedRange {
                start,
                end: self.input_cursor,
                chars,
            });
            self.pasted.sort_by_key(|range| range.start);
        }
        self.clear_input_selection();
    }

    pub fn insert_image(&mut self, image: ImageContent) {
        let id = self.begin_image_load("Processing image");
        self.finish_image_load(id, image);
    }

    pub fn begin_image_load(&mut self, label: impl Into<String>) -> u64 {
        let id = self.next_input_image_id;
        self.next_input_image_id += 1;
        let start = self.input_cursor;
        let width = IMAGE_SENTINEL.len_utf8();
        self.shift_input_items(start, width as isize);
        self.input.insert(start, IMAGE_SENTINEL);
        self.input_cursor += width;
        self.input_images.push(InputImage {
            id,
            start,
            end: self.input_cursor,
            label: label.into(),
            started: Instant::now(),
            image: None,
        });
        self.input_images.sort_by_key(|item| item.start);
        self.clear_input_selection();
        id
    }

    pub fn finish_image_load(&mut self, id: u64, image: ImageContent) -> bool {
        let Some(item) = self.input_images.iter_mut().find(|item| item.id == id) else {
            return false;
        };
        item.image = Some(image);
        true
    }

    pub fn fail_image_load(&mut self, id: u64) -> bool {
        let Some(index) = self
            .input_images
            .iter()
            .position(|item| item.id == id && item.image.is_none())
        else {
            return false;
        };
        self.remove_input_image(index);
        true
    }

    pub fn replace_image_load_with_paste(
        &mut self,
        id: u64,
        text: &str,
        collapse_at: usize,
    ) -> bool {
        let Some(index) = self
            .input_images
            .iter()
            .position(|item| item.id == id && item.image.is_none())
        else {
            return false;
        };
        let cursor_after = self.input_cursor > self.input_images[index].start;
        let start = self.remove_input_image(index);
        self.shift_input_items(start, text.len() as isize);
        self.input.insert_str(start, text);
        if cursor_after {
            self.input_cursor += text.len();
        }
        let chars = text.chars().count();
        if chars > collapse_at {
            self.pasted.push(PastedRange {
                start,
                end: start + text.len(),
                chars,
            });
            self.pasted.sort_by_key(|range| range.start);
        }
        true
    }

    pub fn has_input_images(&self) -> bool {
        !self.input_images.is_empty()
    }

    pub fn image_loading(&self) -> bool {
        self.input_images.iter().any(|item| item.image.is_none())
    }

    pub fn backspace(&mut self) {
        if let Some(index) = self
            .input_images
            .iter()
            .position(|item| item.end == self.input_cursor)
        {
            self.remove_input_image(index);
            return;
        }
        if let Some(index) = self
            .pasted
            .iter()
            .position(|range| range.end == self.input_cursor)
        {
            let range = self.pasted.remove(index);
            self.input.replace_range(range.start..range.end, "");
            self.input_cursor = range.start;
            self.shift_input_items(range.end, -((range.end - range.start) as isize));
            self.clear_input_selection();
            return;
        }
        let Some((start, _)) = self.input[..self.input_cursor].char_indices().next_back() else {
            return;
        };
        self.input.replace_range(start..self.input_cursor, "");
        let removed = self.input_cursor - start;
        self.input_cursor = start;
        self.shift_input_items(start + removed, -(removed as isize));
        self.clear_input_selection();
    }

    pub fn delete(&mut self) {
        if let Some(index) = self
            .input_images
            .iter()
            .position(|item| item.start == self.input_cursor)
        {
            self.remove_input_image(index);
            return;
        }
        if let Some(index) = self
            .pasted
            .iter()
            .position(|range| range.start == self.input_cursor)
        {
            let range = self.pasted.remove(index);
            self.input.replace_range(range.start..range.end, "");
            self.shift_input_items(range.end, -((range.end - range.start) as isize));
            self.clear_input_selection();
            return;
        }
        let Some(character) = self.input[self.input_cursor..].chars().next() else {
            return;
        };
        let end = self.input_cursor + character.len_utf8();
        self.input.replace_range(self.input_cursor..end, "");
        self.shift_input_items(end, -(character.len_utf8() as isize));
        self.clear_input_selection();
    }

    pub fn move_input_left(&mut self) {
        if let Some(range) = self
            .pasted
            .iter()
            .find(|range| range.end == self.input_cursor)
        {
            self.input_cursor = range.start;
        } else if let Some((start, _)) = self.input[..self.input_cursor].char_indices().next_back()
        {
            self.input_cursor = start;
        }
    }

    pub fn move_input_right(&mut self) {
        if let Some(range) = self
            .pasted
            .iter()
            .find(|range| range.start == self.input_cursor)
        {
            self.input_cursor = range.end;
        } else if let Some(character) = self.input[self.input_cursor..].chars().next() {
            self.input_cursor += character.len_utf8();
        }
    }

    pub fn move_input_word_left(&mut self) {
        if let Some((start, _)) = self
            .input_items()
            .into_iter()
            .find(|(_, end)| *end == self.input_cursor)
        {
            self.input_cursor = start;
            return;
        }
        let target = previous_word_start(&self.input, self.input_cursor);
        self.input_cursor = self
            .input_items()
            .into_iter()
            .filter(|(start, end)| *start < self.input_cursor && *end > target)
            .map(|(_, end)| end)
            .max()
            .unwrap_or(target);
    }

    pub fn move_input_word_right(&mut self) {
        if let Some((_, end)) = self
            .input_items()
            .into_iter()
            .find(|(start, _)| *start == self.input_cursor)
        {
            self.input_cursor = end;
            return;
        }
        let target = next_word_start(&self.input, self.input_cursor);
        self.input_cursor = self
            .input_items()
            .into_iter()
            .filter(|(start, end)| *start < target && *end > self.input_cursor)
            .map(|(start, _)| start)
            .min()
            .unwrap_or(target);
    }

    pub fn delete_input_word_back(&mut self) {
        let end = self.input_cursor;
        self.move_input_word_left();
        let start = self.input_cursor;
        if start == end {
            return;
        }
        self.pasted
            .retain(|range| range.start < start || range.end > end);
        self.input_images
            .retain(|item| item.start < start || item.end > end);
        self.input.replace_range(start..end, "");
        self.shift_input_items(end, -((end - start) as isize));
        self.clear_input_selection();
    }

    pub fn move_input_home(&mut self) {
        self.input_cursor = 0;
    }

    pub fn move_input_end(&mut self) {
        self.input_cursor = self.input.len();
    }

    pub fn input_lines(&self) -> Vec<ratatui::text::Line<'static>> {
        use ratatui::{
            style::{Color, Style},
            text::{Line, Span},
        };

        let mut lines = vec![Line::from(Span::raw(" "))];
        let mut offset = 0;
        for (start, end, label, color, gap) in self.input_plates() {
            push_input_text(&mut lines, &self.input[offset..start]);
            lines.last_mut().unwrap().spans.push(Span::styled(
                label,
                Style::default().fg(Color::Black).bg(color),
            ));
            if gap && end < self.input.len() {
                lines.last_mut().unwrap().spans.push(Span::raw(" "));
            }
            offset = end;
        }
        push_input_text(&mut lines, &self.input[offset..]);
        lines
    }

    pub fn input_cursor(&self, width: u16) -> (u16, u16) {
        let mut row = 0u16;
        let mut column = 1u16;
        let mut offset = 0;
        for (start, end, label, _, gap) in self.input_plates() {
            if start >= self.input_cursor {
                break;
            }
            advance_cursor(&self.input[offset..start], width, &mut row, &mut column);
            advance_cursor(&label, width, &mut row, &mut column);
            if gap && end < self.input.len() {
                advance_cursor(" ", width, &mut row, &mut column);
            }
            offset = end;
        }
        advance_cursor(
            &self.input[offset..self.input_cursor],
            width,
            &mut row,
            &mut column,
        );
        (row, column)
    }

    pub fn input_plates(&self) -> Vec<(usize, usize, String, ratatui::style::Color, bool)> {
        use ratatui::style::Color;

        let mut plates = self
            .pasted
            .iter()
            .map(|range| {
                (
                    range.start,
                    range.end,
                    format!(" Pasted {} chars ", range.chars),
                    Color::Magenta,
                    false,
                )
            })
            .chain(self.input_images.iter().map(|item| {
                let (label, color) = if let Some(image) = &item.image {
                    let dimensions = if image.width == 0 || image.height == 0 {
                        String::new()
                    } else {
                        format!(" · {}×{}", image.width, image.height)
                    };
                    (format!(" Image{dimensions} "), Color::Cyan)
                } else {
                    (
                        format!(
                            " {} · {:.1}s ",
                            item.label,
                            item.started.elapsed().as_secs_f32()
                        ),
                        Color::Yellow,
                    )
                };
                (item.start, item.end, label, color, true)
            }))
            .collect::<Vec<_>>();
        plates.sort_by_key(|plate| plate.0);
        plates
    }

    fn input_items(&self) -> Vec<(usize, usize)> {
        self.pasted
            .iter()
            .map(|range| (range.start, range.end))
            .chain(self.input_images.iter().map(|item| (item.start, item.end)))
            .collect()
    }

    fn remove_input_image(&mut self, index: usize) -> usize {
        let item = self.input_images.remove(index);
        self.input.replace_range(item.start..item.end, "");
        if self.input_cursor >= item.end {
            self.input_cursor -= item.end - item.start;
        } else if self.input_cursor > item.start {
            self.input_cursor = item.start;
        }
        self.shift_input_items(item.end, -((item.end - item.start) as isize));
        self.clear_input_selection();
        item.start
    }

    fn shift_input_items(&mut self, from: usize, delta: isize) {
        for range in self.pasted.iter_mut().filter(|range| range.start >= from) {
            range.start = range.start.checked_add_signed(delta).unwrap();
            range.end = range.end.checked_add_signed(delta).unwrap();
        }
        for item in self
            .input_images
            .iter_mut()
            .filter(|item| item.start >= from)
        {
            item.start = item.start.checked_add_signed(delta).unwrap();
            item.end = item.end.checked_add_signed(delta).unwrap();
        }
    }

    #[cfg(test)]
    pub fn push_user(&mut self, content: String) {
        self.push_user_with_images(content, Vec::new());
    }

    pub fn push_user_with_images(&mut self, content: String, images: Vec<ImageContent>) {
        self.push_block(ChatBlock::Message {
            label: "You".into(),
            content: crate::runtime::strip_runtime_context(&content).to_owned(),
            images,
            model: String::new(),
            kind: MessageKind::User,
            expanded: true,
            summary: None,
            duration: None,
        });
    }

    pub fn push_steer_with_images(&mut self, content: String, images: Vec<ImageContent>) {
        self.push_block(ChatBlock::Message {
            label: "Steer".into(),
            content: crate::runtime::strip_runtime_context(&content).to_owned(),
            images,
            model: String::new(),
            kind: MessageKind::Steer,
            expanded: true,
            summary: None,
            duration: None,
        });
    }

    pub fn set_error(&mut self, error: impl Into<String>) {
        let error = error.into();
        self.error = Some(error.clone());
        self.push_block(ChatBlock::Message {
            label: "Error".into(),
            content: error,
            images: Vec::new(),
            model: String::new(),
            kind: MessageKind::Error,
            expanded: true,
            summary: None,
            duration: None,
        });
    }

    pub fn toggle_thinking_default(&mut self) {
        self.thinking_expanded = !self.thinking_expanded;
        let changed = self
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, block)| matches!(block, ChatBlock::Thinking { .. }))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        for index in changed {
            if let ChatBlock::Thinking { expanded, .. } = &mut self.blocks[index] {
                *expanded = self.thinking_expanded;
            }
            self.bump_render(index);
        }
    }

    pub fn toggle_tools_default(&mut self) {
        self.tools_expanded = !self.tools_expanded;
        let changed = self
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, block)| matches!(block, ChatBlock::Tool { .. }))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        for index in changed {
            if let ChatBlock::Tool { expanded, .. } = &mut self.blocks[index] {
                *expanded = self.tools_expanded;
            }
            self.bump_render(index);
        }
    }

    pub fn toggle_plan_panel(&mut self) {
        self.plan_panel = !self.plan_panel;
        self.plan_split_dragging = false;
    }

    pub fn open_fullscreen_git_diff(&mut self, path: Option<std::path::PathBuf>) {
        self.git_fullscreen_diff = true;
        self.git_diff_scroll = 0;
        self.fullscreen_tool_diff = None;
        self.project.git_diff_path = path;
        self.project.git_diff.clear();
        self.diff_generation = self.diff_generation.wrapping_add(1);
    }

    pub fn open_fullscreen_tool_diff(&mut self, diff: String) {
        self.git_fullscreen_diff = true;
        self.git_diff_scroll = 0;
        self.fullscreen_tool_diff = Some(diff);
        self.diff_generation = self.diff_generation.wrapping_add(1);
    }

    pub fn close_fullscreen_git_diff(&mut self) {
        self.git_fullscreen_diff = false;
        self.git_diff_scroll = 0;
        self.fullscreen_tool_diff = None;
        self.project.git_diff_path = None;
        self.diff_generation = self.diff_generation.wrapping_add(1);
    }

    pub fn fullscreen_diff(&self) -> &str {
        self.fullscreen_tool_diff
            .as_deref()
            .unwrap_or(&self.project.git_diff)
    }

    pub fn show_toast(&mut self, message: impl Into<String>) {
        self.toast = Some(Toast {
            message: message.into(),
            expires: Instant::now() + Duration::from_secs(3),
        });
    }

    /// Expires the toast if its time is up. Returns whether it did, so the
    /// caller knows a redraw is needed.
    pub fn expire_toast(&mut self) -> bool {
        if self
            .toast
            .as_ref()
            .is_some_and(|toast| Instant::now() >= toast.expires)
        {
            self.toast = None;
            return true;
        }
        false
    }

    pub fn toast(&self) -> Option<&str> {
        self.toast.as_ref().map(|toast| toast.message.as_str())
    }

    /// Whether the display contains anything that changes over time (live
    /// elapsed timers, generation speed, pending image loads, an expiring
    /// toast), so the event loop keeps redrawing without new events.
    pub fn is_live(&self) -> bool {
        self.generating
            || self.connecting
            || self.waiting
            || self.tool_running
            || self.image_loading()
            || self.toast.is_some()
    }

    pub fn conversation_focused(&self) -> bool {
        self.selected.is_some()
    }
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn select_previous(&mut self) {
        let sections = self.sections();
        if let Some(position) = self
            .selected
            .and_then(|selected| sections.iter().position(|index| *index == selected))
        {
            self.selected = Some(sections[position.saturating_sub(1)]);
        }
    }

    pub fn select_next(&mut self) {
        let sections = self.sections();
        if let Some(position) = self
            .selected
            .and_then(|selected| sections.iter().position(|index| *index == selected))
        {
            self.selected = Some(sections[(position + 1).min(sections.len() - 1)]);
        }
    }

    pub fn focus_input(&mut self) {
        self.selected = None;
    }

    pub fn start_search(&mut self) {
        self.focus_input();
        self.search = Some(ChatSearch {
            query: String::new(),
            cursor: 0,
            current: 0,
            total: 0,
        });
    }

    pub fn has_chat_images(&self) -> bool {
        self.blocks.iter().any(|block| {
            matches!(
                block,
                ChatBlock::Message { images, .. } if !images.is_empty()
            )
        })
    }

    #[cfg(test)]
    pub fn select(&mut self, index: usize) {
        if self.blocks.get(index).is_some_and(collapsible) {
            self.selected = Some(index);
        }
    }

    pub fn toggle_selected(&mut self) {
        if let Some(index) = self.selected {
            self.toggle(index);
        }
    }

    pub fn toggle(&mut self, index: usize) {
        if let Some(
            ChatBlock::Message {
                kind:
                    MessageKind::User
                    | MessageKind::Steer
                    | MessageKind::Assistant
                    | MessageKind::Status,
                expanded,
                ..
            }
            | ChatBlock::Message {
                kind: MessageKind::System,
                summary: Some(_),
                expanded,
                ..
            }
            | ChatBlock::Thinking { expanded, .. }
            | ChatBlock::Tool { expanded, .. },
        ) = self.blocks.get_mut(index)
        {
            *expanded = !*expanded;
            self.bump_render(index);
        }
    }

    pub fn collapse(&mut self, index: usize) {
        if let Some(
            ChatBlock::Message {
                kind: MessageKind::User | MessageKind::Assistant | MessageKind::Status,
                expanded,
                ..
            }
            | ChatBlock::Message {
                kind: MessageKind::System,
                summary: Some(_),
                expanded,
                ..
            }
            | ChatBlock::Thinking { expanded, .. }
            | ChatBlock::Tool { expanded, .. },
        ) = self.blocks.get_mut(index)
        {
            *expanded = false;
            self.bump_render(index);
        }
    }

    fn sections(&self) -> Vec<usize> {
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(index, block)| collapsible(block).then_some(index))
            .collect()
    }

    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Update(update) => {
                self.apply(update.event.clone());
                for change in &update.changes {
                    if let crate::core::state::Change::Insert { before, block } = change {
                        let index = before
                            .as_ref()
                            .and_then(|id| self.block_ids.iter().position(|item| item == id))
                            .unwrap_or(self.block_ids.len());
                        self.block_ids.insert(index, block.id.clone());
                    }
                }
            }
            Event::RawRequest(_) => {}
            Event::RawData {
                session_id,
                block_id,
                result,
            } => {
                if session_id == self.session_id
                    && let Some(view) = &mut self.raw_view
                    && view.borrow().block_id == block_id
                {
                    view.borrow_mut().load(result);
                }
            }
            Event::Snapshot(snapshot) => self.set_snapshot(*snapshot),
            Event::Catalog(sessions) => {
                self.session_catalog = sessions;
                if let Some(picker) = &mut self.session_picker {
                    let selected = picker
                        .sessions
                        .get(picker.selected)
                        .map(|session| session.name.clone());
                    picker.sessions = self.session_catalog.clone();
                    picker.selected = selected
                        .and_then(|name| {
                            picker
                                .sessions
                                .iter()
                                .position(|session| session.name == name)
                        })
                        .unwrap_or(0);
                }
            }
            Event::OperationStarted { id, compacting } => {
                self.turn_id = Some(id);
                self.compacting = compacting;
                if compacting {
                    self.generating = true;
                    self.notice = Some("compacting context".into());
                }
            }
            Event::SettingsRevision(revision) => self.settings_revision = revision,
            Event::MessageAccepted(Message::User { content, images }) => {
                self.push_user_with_images(content, images)
            }
            Event::MessageAccepted(Message::Steer { content, images }) => {
                self.push_steer_with_images(content, images)
            }
            Event::ApprovalResolved { tool, decision, .. } => {
                self.approval = None;
                self.approval_id = None;
                let content = match decision {
                    crate::runtime::ApprovalDecision::AllowOnce => {
                        format!("Tool approved: {tool} · once")
                    }
                    crate::runtime::ApprovalDecision::AllowSession => {
                        format!("Tool approved: {tool} · session")
                    }
                    crate::runtime::ApprovalDecision::Deny => format!("Tool denied: {tool}"),
                };
                self.push_block(ChatBlock::Message {
                    label: "System".into(),
                    content,
                    images: Vec::new(),
                    model: String::new(),
                    kind: MessageKind::System,
                    expanded: true,
                    summary: None,
                    duration: None,
                });
            }
            Event::Notice(notice) => self.notice = Some(notice),
            Event::PromptRejected(prompt, error) => {
                if self.input.is_empty() && !self.has_input_images() {
                    self.set_input(prompt.content);
                    for image in prompt.images {
                        self.insert_image(image);
                    }
                } else {
                    self.insert_paste(&format!("\n{}", prompt.content), usize::MAX);
                    for image in prompt.images {
                        self.insert_image(image);
                    }
                }
                self.notice = Some(error);
            }
            Event::Diff { path, content } => {
                self.project.git_diff_path = path;
                self.project.git_diff = content;
                self.diff_generation = self.diff_generation.wrapping_add(1);
            }
            Event::ToolFile { call_id, file } => {
                let changed = if let Some(block) = self.tool_calls.get(&call_id).copied()
                    && let ChatBlock::Tool {
                        file: block_file, ..
                    } = &mut self.blocks[block]
                {
                    *block_file = Some(file);
                    Some(block)
                } else {
                    None
                };
                if let Some(block) = changed {
                    self.bump_render(block);
                }
            }
            Event::Ready
            | Event::Barrier(_)
            | Event::RefreshProject
            | Event::SteersDelivered(_)
            | Event::ToolImage { .. }
            | Event::MessageAccepted(_) => {}
            Event::History(messages) => self.set_history(messages),
            Event::SessionChanged(session) => self.session = session,
            Event::UsageChanged {
                total_tokens,
                total_cost,
            } => {
                self.total_tokens = total_tokens;
                self.total_cost = total_cost;
            }
            Event::ContextChanged { tokens, max_tokens } => {
                self.context_tokens = tokens;
                self.max_context_tokens = max_tokens;
            }
            Event::SettingsChanged {
                model,
                reasoning_effort,
                agent,
            } => {
                self.model = model;
                self.reasoning_effort = reasoning_effort;
                self.agent = agent;
            }
            Event::DelegationChanged { child, children } => {
                self.delegation = child;
                self.children = children;
            }
            Event::SteerReceipt { to, agent } => {
                self.push_block(ChatBlock::Message {
                    label: "System".into(),
                    content: format!("steered to {agent} ({to})"),
                    images: Vec::new(),
                    model: String::new(),
                    kind: MessageKind::System,
                    expanded: true,
                    summary: None,
                    duration: None,
                });
            }
            Event::ProjectChanged(project) => {
                self.project.cwd = project.cwd;
                self.project.git_available = project.git_available;
                self.project.git_files = project.git_files;
                self.diff_generation = self.diff_generation.wrapping_add(1);
            }
            Event::PlanChanged(plan) => {
                if plan.is_some() {
                    self.plan_panel = true;
                }
                self.plan = plan;
                self.plan_scroll = 0;
            }
            Event::GenerationStarted => {
                self.generating = true;
                self.compacting = false;
                self.connecting = true;
                self.waiting = false;
                self.tool_running = false;
                self.error = None;
                self.generation_started = None;
                self.generated_bytes = 0;
                self.reported_generation_duration = Duration::ZERO;
                self.reported_output_tokens = 0;
                self.average_generation_speed = None;
            }
            Event::ModelRequestStarted(model) => {
                self.finish_reasoning();
                self.connecting = true;
                self.waiting = false;
                self.tool_running = false;
                self.response_model = model;
                self.tool_drafts.clear();
                self.assistant = None;
                self.reasoning = None;
                self.response_blocks = self.blocks.len();
                self.generation_started = None;
                self.generated_bytes = 0;
            }
            Event::ResponseHeadersReceived => {
                self.connecting = false;
                self.waiting = true;
                if self
                    .notice
                    .as_ref()
                    .is_some_and(|notice| notice.starts_with("retrying in "))
                {
                    self.notice = None;
                }
            }
            Event::ResponseStarted => {
                self.connecting = false;
                self.waiting = false;
                self.generation_started = Some(Instant::now());
                if self
                    .notice
                    .as_ref()
                    .is_some_and(|notice| notice.starts_with("retrying in "))
                {
                    self.notice = None;
                }
            }
            Event::ModelResponseFinished {
                output_tokens,
                duration,
            } => {
                self.reported_output_tokens += output_tokens;
                self.reported_generation_duration += duration;
                self.generation_started = None;
                self.generated_bytes = 0;
            }
            Event::ReasoningDelta(delta) => {
                self.generated_bytes += delta.len();
                let block = match self.reasoning {
                    Some(block) => block,
                    None => {
                        self.push_block(ChatBlock::Thinking {
                            content: String::new(),
                            expanded: self.thinking_expanded,
                            elapsed: Elapsed::started(),
                        });
                        let block = self.blocks.len() - 1;
                        self.reasoning = Some(block);
                        block
                    }
                };
                if let ChatBlock::Thinking { content, .. } = &mut self.blocks[block] {
                    content.push_str(&delta);
                }
                self.bump_render(block);
            }
            Event::TextDelta(delta) => {
                self.generated_bytes += delta.len();
                self.finish_reasoning();
                let block = match self.assistant {
                    Some(block) => block,
                    None => {
                        self.push_block(ChatBlock::Message {
                            label: "Assistant".into(),
                            content: String::new(),
                            images: Vec::new(),
                            model: self.response_model.clone(),
                            kind: MessageKind::Assistant,
                            expanded: true,
                            summary: None,
                            duration: None,
                        });
                        let block = self.blocks.len() - 1;
                        self.assistant = Some(block);
                        block
                    }
                };
                if let ChatBlock::Message { content, .. } = &mut self.blocks[block] {
                    content.push_str(&delta);
                }
                self.bump_render(block);
            }
            Event::ToolCallDelta {
                index,
                name,
                arguments,
            } => {
                self.generated_bytes += arguments.len();
                self.finish_reasoning();
                let block = match self.tool_drafts.get(&index).copied() {
                    Some(block) => block,
                    None => {
                        self.push_block(ChatBlock::Tool {
                            call_id: None,
                            name: String::new(),
                            arguments: String::new(),
                            output: None,
                            file: None,
                            diff: None,
                            status: ToolStatus::Streaming,
                            expanded: self.tools_expanded,
                            counter: ToolCounter::default(),
                            elapsed: Elapsed::started(),
                        });
                        let block = self.blocks.len() - 1;
                        self.tool_drafts.insert(index, block);
                        block
                    }
                };
                if let ChatBlock::Tool {
                    name: block_name,
                    arguments: block_arguments,
                    counter,
                    ..
                } = &mut self.blocks[block]
                {
                    if let Some(name) = name {
                        *block_name = name;
                    }
                    counter.push(&arguments);
                    block_arguments.push_str(&arguments);
                }
                self.bump_render(block);
                self.mark_assistant_status();
            }
            Event::ToolCallFinished { index, call } => {
                if let Some(block) = self.tool_drafts.remove(&index) {
                    if let ChatBlock::Tool {
                        call_id,
                        name,
                        arguments,
                        status,
                        ..
                    } = &mut self.blocks[block]
                    {
                        *call_id = Some(call.id.clone());
                        *name = call.name;
                        *arguments =
                            serde_json::to_string_pretty(&call.arguments).unwrap_or_default();
                        *status = ToolStatus::Pending;
                    }
                    self.tool_calls.insert(call.id, block);
                    self.bump_render(block);
                }
                self.mark_assistant_status();
            }
            Event::ApprovalRequested { approval_id, call } => {
                self.approval_id = Some(approval_id);
                for block in self.tool_calls.values().copied() {
                    if let ChatBlock::Tool {
                        status: ToolStatus::Streaming | ToolStatus::Pending,
                        elapsed,
                        ..
                    } = &mut self.blocks[block]
                    {
                        elapsed.finish();
                    }
                }
                self.set_tool_status(&call.id, ToolStatus::WaitingApproval);
                self.approval = Some(call);
            }
            Event::ToolStarted { call_id } => {
                self.tool_running = true;
                self.set_tool_status(&call_id, ToolStatus::Running);
            }
            Event::ToolOutputDelta { call_id, delta } => {
                let changed = if let Some(block) = self.tool_calls.get(&call_id).copied()
                    && let ChatBlock::Tool {
                        output,
                        status,
                        counter,
                        ..
                    } = &mut self.blocks[block]
                    && matches!(status, ToolStatus::Running)
                {
                    counter.push(&delta);
                    output.get_or_insert_with(String::new).push_str(&delta);
                    Some(block)
                } else {
                    None
                };
                if let Some(block) = changed {
                    self.bump_render(block);
                }
            }
            Event::ToolResult {
                call_id,
                output,
                success,
                diff,
            } => {
                let changed = if let Some(block) = self.tool_calls.get(&call_id).copied()
                    && let ChatBlock::Tool {
                        output: block_output,
                        diff: block_diff,
                        status,
                        counter,
                        elapsed,
                        ..
                    } = &mut self.blocks[block]
                {
                    // The counter already tallied streamed deltas; recount
                    // from the final (possibly truncated) output.
                    *counter = ToolCounter::default();
                    counter.push(&output);
                    elapsed.finish();
                    *block_output = Some(output);
                    *block_diff = diff;
                    *status = if success {
                        ToolStatus::Done
                    } else {
                        ToolStatus::Failed
                    };
                    Some(block)
                } else {
                    None
                };
                if let Some(block) = changed {
                    self.bump_render(block);
                }
                // One batch may hold several calls; a finished result does
                // not stop the others from running.
                self.tool_running = self.any_tool_running();
            }
            Event::ResponseDiscarded => {
                // A broken response is being retried from scratch: drop
                // every block the unfinished reply added so the chat
                // shows only what the model's context will carry.
                if self.blocks.len() > self.response_blocks {
                    self.blocks.truncate(self.response_blocks);
                    self.render_revisions.truncate(self.response_blocks);
                    self.layout_generation = self.layout_generation.wrapping_add(1);
                }
                self.reasoning = None;
                self.assistant = None;
                self.tool_drafts.clear();
                if matches!(&self.selected, Some(index) if *index >= self.blocks.len()) {
                    self.selected = None;
                }
                self.generated_bytes = 0;
            }
            Event::Retrying {
                seconds,
                attempt,
                error,
            } => {
                self.connecting = true;
                self.waiting = false;
                self.notice = Some(format!(
                    "retrying in {seconds}s (retry {attempt}): {error} · Esc to cancel"
                ));
            }
            Event::CompactionStarted => {
                self.notice = Some("compacting context".into());
            }
            Event::ContextCompacted { summary } => {
                let block = ChatBlock::Message {
                    label: "System".into(),
                    content: "context compacted".into(),
                    images: Vec::new(),
                    model: String::new(),
                    kind: MessageKind::System,
                    expanded: false,
                    summary: Some(summary),
                    duration: None,
                };
                let index = if self.generating && !self.compacting {
                    self.blocks
                        .iter()
                        .rposition(|block| {
                            matches!(
                                block,
                                ChatBlock::Message {
                                    kind: MessageKind::User | MessageKind::Steer,
                                    ..
                                }
                            )
                        })
                        .unwrap_or_else(|| self.blocks.len())
                } else {
                    // A manual compaction: the marker goes at the end of
                    // the conversation, where it is persisted.
                    self.blocks.len()
                };
                self.blocks.insert(index, block);
                self.render_revisions.insert(index, 0);
                self.layout_generation = self.layout_generation.wrapping_add(1);
                // Inserting before the current user shifts every later
                // block: re-index the stored positions so the active
                // tool's deltas and result still land on its block.
                self.shift_block_indices(index, 1);
                if self.notice.as_deref() == Some("compacting context") {
                    self.notice = None;
                }
            }
            Event::GenerationFinished { duration } => {
                if let Some(duration) = duration
                    && let Some(index) = self.blocks.iter().rposition(|block| {
                        matches!(
                            block,
                            ChatBlock::Message {
                                kind: MessageKind::Assistant,
                                ..
                            }
                        )
                    })
                    && let ChatBlock::Message {
                        duration: turn_duration,
                        ..
                    } = &mut self.blocks[index]
                {
                    *turn_duration = Some(duration);
                    self.bump_render(index);
                }
                self.turn_id = None;
                self.approval_id = None;
                self.finish_reasoning();
                if !self.reported_generation_duration.is_zero() {
                    self.average_generation_speed = Some(
                        self.reported_output_tokens as f64
                            / self.reported_generation_duration.as_secs_f64(),
                    );
                }
                self.generating = false;
                self.compacting = false;
                self.connecting = false;
                self.waiting = false;
                self.tool_running = false;
                self.approval = None;
                self.generation_started = None;
                self.generated_bytes = 0;
                self.reported_generation_duration = Duration::ZERO;
                self.reported_output_tokens = 0;
            }
            Event::GenerationCancelled => {
                self.turn_id = None;
                self.approval_id = None;
                self.finish_reasoning();
                let mut changed = Vec::new();
                for (index, block) in self.blocks.iter_mut().enumerate() {
                    if let ChatBlock::Tool {
                        output,
                        status,
                        counter,
                        elapsed,
                        ..
                    } = block
                        && matches!(
                            status,
                            ToolStatus::Streaming
                                | ToolStatus::Pending
                                | ToolStatus::WaitingApproval
                                | ToolStatus::Running
                        )
                    {
                        *status = ToolStatus::Failed;
                        // Keep any output the tool already streamed.
                        if output.is_none() {
                            *output = Some(CANCELLED_BY_USER.into());
                            counter.push(CANCELLED_BY_USER);
                            changed.push(index);
                        }
                        elapsed.finish();
                    }
                }
                for index in changed {
                    self.bump_render(index);
                }
                self.push_block(ChatBlock::Message {
                    label: "System".into(),
                    content: CANCELLED_BY_USER.into(),
                    images: Vec::new(),
                    model: String::new(),
                    kind: MessageKind::System,
                    expanded: true,
                    summary: None,
                    duration: None,
                });
                self.generating = false;
                self.compacting = false;
                self.connecting = false;
                self.waiting = false;
                self.tool_running = false;
                self.approval = None;
                self.notice = None;
                self.assistant = None;
                self.reasoning = None;
                self.tool_drafts.clear();
                self.generation_started = None;
                self.generated_bytes = 0;
                self.reported_generation_duration = Duration::ZERO;
                self.reported_output_tokens = 0;
            }
            Event::Error(error) => {
                self.turn_id = None;
                self.approval_id = None;
                self.finish_reasoning();
                self.generating = false;
                self.compacting = false;
                self.connecting = false;
                self.waiting = false;
                self.tool_running = false;
                self.approval = None;
                self.generation_started = None;
                self.generated_bytes = 0;
                self.reported_generation_duration = Duration::ZERO;
                self.reported_output_tokens = 0;
                self.notice = None;
                self.set_error(error);
            }
        }
    }

    fn set_snapshot(&mut self, snapshot: crate::core::state::Snapshot) {
        use crate::core::state::{BlockKind, ToolStatus as Status};
        let same_session = self.session_id == snapshot.session_id;
        if !same_session {
            self.raw_view = None;
        }
        let expanded = self
            .block_ids
            .iter()
            .zip(&self.blocks)
            .map(|(id, block)| {
                let expanded = match block {
                    ChatBlock::Message { expanded, .. }
                    | ChatBlock::Thinking { expanded, .. }
                    | ChatBlock::Tool { expanded, .. } => *expanded,
                };
                (id.clone(), expanded)
            })
            .collect::<BTreeMap<_, _>>();
        self.blocks.clear();
        self.block_ids.clear();
        self.render_revisions.clear();
        self.tool_calls.clear();
        self.tool_drafts.clear();
        self.layout_generation = self.layout_generation.wrapping_add(1);
        for block in &snapshot.blocks {
            let saved = same_session
                .then(|| expanded.get(&block.id).copied())
                .flatten();
            let elapsed = Elapsed {
                started: block.timer.running().then(Instant::now),
                duration: (block.timer.running() || !block.timer.value().is_zero())
                    .then(|| block.timer.value()),
            };
            let rendered = match block.kind {
                BlockKind::Thinking => ChatBlock::Thinking {
                    content: block.content.clone(),
                    expanded: saved.unwrap_or(self.thinking_expanded),
                    elapsed,
                },
                BlockKind::Tool => {
                    let tool = block.tool.as_ref().unwrap();
                    let mut counter = ToolCounter::default();
                    counter.push(&tool.arguments);
                    if let Some(output) = &tool.output {
                        counter.push(output);
                    }
                    if let Some(id) = &tool.call_id {
                        self.tool_calls.insert(id.clone(), self.blocks.len());
                    }
                    ChatBlock::Tool {
                        call_id: tool.call_id.clone(),
                        name: tool.name.clone(),
                        arguments: tool.arguments.clone(),
                        output: tool.output.clone(),
                        file: block.file.clone(),
                        diff: tool.diff.clone(),
                        status: match tool.status {
                            Status::Streaming => ToolStatus::Streaming,
                            Status::Pending => ToolStatus::Pending,
                            Status::WaitingApproval => ToolStatus::WaitingApproval,
                            Status::Running => ToolStatus::Running,
                            Status::Done => ToolStatus::Done,
                            Status::Failed => ToolStatus::Failed,
                        },
                        counter,
                        elapsed,
                        expanded: saved.unwrap_or(self.tools_expanded),
                    }
                }
                kind => {
                    let (label, kind) = match kind {
                        BlockKind::User => ("You", MessageKind::User),
                        BlockKind::Steer => ("Steer", MessageKind::Steer),
                        BlockKind::Assistant => ("Assistant", MessageKind::Assistant),
                        BlockKind::Status => ("Status", MessageKind::Status),
                        BlockKind::Error => ("Error", MessageKind::Error),
                        _ => ("System", MessageKind::System),
                    };
                    ChatBlock::Message {
                        label: if block.kind == BlockKind::Assistant {
                            block.agent.clone().unwrap_or_else(|| label.into())
                        } else {
                            label.into()
                        },
                        kind,
                        content: block.content.clone(),
                        model: block.model.clone(),
                        images: block.images.clone(),
                        summary: block.summary.clone(),
                        expanded: saved.unwrap_or(block.summary.is_none()),
                        duration: block.duration_ms.map(Duration::from_millis),
                    }
                }
            };
            self.push_block(rendered);
            self.block_ids.push(block.id.clone());
        }
        self.assistant = snapshot
            .assistant_id
            .and_then(|id| self.block_ids.iter().position(|value| *value == id));
        self.reasoning = snapshot
            .reasoning_id
            .and_then(|id| self.block_ids.iter().position(|value| *value == id));
        for (draft, id) in snapshot.drafts {
            if let Some(index) = self.block_ids.iter().position(|value| *value == id) {
                self.tool_drafts.insert(draft, index);
            }
        }
        self.parent = snapshot.parent;
        let state = snapshot.state;
        self.session_id = snapshot.session_id;
        self.session = state.title;
        self.turn_id = state.turn_id;
        self.generating = self.turn_id.is_some();
        self.compacting = state.compacting;
        self.connecting = matches!(state.phase.as_str(), "connecting" | "retrying");
        self.waiting = state.phase == "waiting";
        self.tool_running = state.phase == "tool";
        self.model = state.model;
        self.response_model = state.response_model;
        self.reasoning_effort = state.reasoning_effort;
        self.agent = state.agent;
        self.delegation = state.delegation;
        self.children = state.children;
        self.settings_revision = state.settings_revision;
        self.total_tokens = state.total_tokens;
        self.total_cost = state.total_cost;
        self.context_tokens = state.context_tokens;
        self.max_context_tokens = state.max_context_tokens;
        self.approval_id = state.approval.as_ref().map(|approval| approval.id.clone());
        self.approval = state.approval.map(|approval| approval.call);
        self.error = state.error;
        self.notice = state.notice;
        self.reported_output_tokens = state.output_tokens;
        self.reported_generation_duration = Duration::from_millis(state.generation_ms);
        self.average_generation_speed = (state.generation_ms > 0)
            .then(|| state.output_tokens as f64 * 1000.0 / state.generation_ms as f64);
        self.generation_started = None;
        self.generated_bytes = 0;
        self.plan = snapshot.plan;
        if self.plan.is_some() {
            self.plan_panel = true;
        }
        let diff = same_session.then(|| {
            (
                self.project.git_diff_path.clone(),
                self.project.git_diff.clone(),
            )
        });
        self.project = snapshot.project;
        if let Some((path, content)) = diff {
            self.project.git_diff_path = path;
            self.project.git_diff = content;
        }
        self.diff_generation = self.diff_generation.wrapping_add(1);
        if !same_session {
            self.scroll = 0;
            self.selected = None;
            self.git_fullscreen_diff = false;
            self.search = None;
        }
    }

    pub fn generation_speed(&self) -> Option<f64> {
        let elapsed = self.generation_started?.elapsed().as_secs_f64();
        let tokens = self.generated_bytes.div_ceil(4);
        Some(tokens as f64 / elapsed)
    }

    pub fn average_generation_speed(&self) -> Option<f64> {
        self.average_generation_speed
    }

    /// Shifts every stored block index at or after `from` by `delta`,
    /// after an insertion moves the later blocks.
    fn shift_block_indices(&mut self, from: usize, delta: usize) {
        for index in self.tool_drafts.values_mut() {
            if *index >= from {
                *index += delta;
            }
        }
        for index in self.tool_calls.values_mut() {
            if *index >= from {
                *index += delta;
            }
        }
        if let Some(index) = self.assistant
            && index >= from
        {
            self.assistant = Some(index + delta);
        }
        if let Some(index) = self.reasoning
            && index >= from
        {
            self.reasoning = Some(index + delta);
        }
        if let Some(index) = self.selected
            && index >= from
        {
            self.selected = Some(index + delta);
        }
    }

    fn set_tool_status(&mut self, call_id: &str, value: ToolStatus) {
        if let Some(block) = self.tool_calls.get(call_id).copied()
            && let ChatBlock::Tool {
                status, elapsed, ..
            } = &mut self.blocks[block]
        {
            *status = value;
            match value {
                ToolStatus::WaitingApproval => elapsed.finish(),
                ToolStatus::Running => elapsed.resume(),
                _ => {}
            }
        }
    }

    /// Whether any of the turn's calls is still running: one assistant
    /// message may hold several, and they run side by side, so a single
    /// finished result does not mean the turn stopped working.
    fn any_tool_running(&self) -> bool {
        self.tool_calls
            .values()
            .filter_map(|block| self.blocks.get(*block))
            .any(|block| {
                matches!(
                    block,
                    ChatBlock::Tool {
                        status: ToolStatus::Running,
                        ..
                    }
                )
            })
    }

    fn finish_reasoning(&mut self) {
        if let Some(block) = self.reasoning.take()
            && let ChatBlock::Thinking { elapsed, .. } = &mut self.blocks[block]
        {
            elapsed.finish();
        }
    }

    /// Splits a persisted compaction marker into its label and embedded summary.
    fn compaction_marker(content: String) -> (String, Option<String>) {
        let summary = content
            .strip_prefix(format!("{COMPACTION_MARKER}\n").as_str())
            .map(str::to_owned);
        match summary {
            Some(summary) => ("context compacted".into(), Some(summary)),
            None => (content, None),
        }
    }

    fn set_history(&mut self, messages: Vec<Message>) {
        self.blocks.clear();
        self.render_revisions.clear();
        self.layout_generation = self.layout_generation.wrapping_add(1);
        self.tool_calls.clear();
        for message in messages {
            match message {
                Message::System { content, .. } => {
                    let (content, summary) = Self::compaction_marker(content);
                    self.push_block(ChatBlock::Message {
                        label: "System".into(),
                        content,
                        images: Vec::new(),
                        model: String::new(),
                        kind: MessageKind::System,
                        expanded: false,
                        summary,
                        duration: None,
                    });
                }
                Message::User { content, images } => self.push_block(ChatBlock::Message {
                    label: "You".into(),
                    content: crate::runtime::strip_runtime_context(&content).to_owned(),
                    images,
                    model: String::new(),
                    kind: MessageKind::User,
                    expanded: true,
                    summary: None,
                    duration: None,
                }),
                Message::Steer { content, images } => self.push_block(ChatBlock::Message {
                    label: "Steer".into(),
                    content: crate::runtime::strip_runtime_context(&content).to_owned(),
                    images,
                    model: String::new(),
                    kind: MessageKind::Steer,
                    expanded: true,
                    summary: None,
                    duration: None,
                }),
                Message::Assistant {
                    content,
                    model,
                    reasoning,
                    tool_calls,
                    response_items: _,
                    duration_ms,
                    ..
                } => {
                    if !reasoning.is_empty() {
                        self.push_block(ChatBlock::Thinking {
                            content: reasoning,
                            expanded: self.thinking_expanded,
                            elapsed: Elapsed::default(),
                        });
                    }
                    if !content.is_empty() {
                        // A turn that requested tools is an intermediate
                        // status, not a final answer.
                        let intermediate = !tool_calls.is_empty();
                        self.push_block(ChatBlock::Message {
                            label: if intermediate { "Status" } else { "Assistant" }.into(),
                            content,
                            images: Vec::new(),
                            model,
                            kind: if intermediate {
                                MessageKind::Status
                            } else {
                                MessageKind::Assistant
                            },
                            expanded: true,
                            summary: None,
                            duration: duration_ms.map(Duration::from_millis),
                        });
                    }
                    for call in tool_calls {
                        let mut counter = ToolCounter::default();
                        counter.push(&call.arguments.to_string());
                        self.push_block(ChatBlock::Tool {
                            call_id: Some(call.id.clone()),
                            name: call.name,
                            arguments: serde_json::to_string_pretty(&call.arguments)
                                .unwrap_or_default(),
                            output: None,
                            file: None,
                            diff: None,
                            status: ToolStatus::Pending,
                            expanded: self.tools_expanded,
                            counter,
                            elapsed: Elapsed::default(),
                        });
                        self.tool_calls.insert(call.id, self.blocks.len() - 1);
                    }
                }
                Message::Tool {
                    call_id,
                    content,
                    file,
                    diff,
                    ..
                } => {
                    if let Some(block) = self.tool_calls.get(&call_id).copied()
                        && let ChatBlock::Tool {
                            output,
                            file: block_file,
                            diff: block_diff,
                            status,
                            counter,
                            ..
                        } = &mut self.blocks[block]
                    {
                        *status = if content.starts_with("Error:") {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Done
                        };
                        counter.push(&content);
                        *output = Some(content);
                        *block_file = file;
                        *block_diff = diff;
                    }
                }
            }
        }
        self.scroll = 0;
        self.error = None;
        self.notice = None;
        self.assistant = None;
        self.reasoning = None;
        self.tool_drafts.clear();
        self.selected = None;
    }
}

fn push_input_text(lines: &mut Vec<ratatui::text::Line<'static>>, text: &str) {
    use ratatui::text::{Line, Span};

    let mut parts = text.split('\n').peekable();
    while let Some(part) = parts.next() {
        if !part.is_empty() {
            lines
                .last_mut()
                .unwrap()
                .spans
                .push(Span::raw(part.to_owned()));
        }
        if parts.peek().is_some() {
            lines.push(Line::from(Span::raw(" ")));
        }
    }
}

fn advance_cursor(text: &str, width: u16, row: &mut u16, column: &mut u16) {
    for character in text.chars() {
        if character == '\n' {
            *row += 1;
            *column = 1;
        } else {
            *column += 1;
            if *column >= width {
                *row += 1;
                *column = 0;
            }
        }
    }
}

fn collapsible(block: &ChatBlock) -> bool {
    matches!(
        block,
        ChatBlock::Message {
            kind: MessageKind::User
                | MessageKind::Steer
                | MessageKind::Assistant
                | MessageKind::Status,
            ..
        } | ChatBlock::Message {
            kind: MessageKind::System,
            summary: Some(_),
            ..
        } | ChatBlock::Thinking { .. }
            | ChatBlock::Tool { .. }
    )
}

fn previous_word_start(text: &str, cursor: usize) -> usize {
    let mut start = cursor;
    let mut characters = text[..cursor].char_indices().rev().peekable();
    while let Some(&(index, character)) = characters.peek() {
        if character.is_alphanumeric() {
            break;
        }
        start = index;
        characters.next();
    }
    while let Some(&(index, character)) = characters.peek() {
        if !character.is_alphanumeric() {
            break;
        }
        start = index;
        characters.next();
    }
    start
}

fn next_word_start(text: &str, cursor: usize) -> usize {
    let mut end = cursor;
    let mut characters = text[cursor..].char_indices().peekable();
    while let Some(&(index, character)) = characters.peek() {
        if !character.is_alphanumeric() {
            break;
        }
        end = cursor + index + character.len_utf8();
        characters.next();
    }
    while let Some(&(index, character)) = characters.peek() {
        if character.is_alphanumeric() {
            break;
        }
        end = cursor + index + character.len_utf8();
        characters.next();
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_restores_live_tool_drafts_and_compaction_insertions() {
        use crate::core::state::Projection;
        let mut projection = Projection::new("shared".into());
        for event in [
            Event::MessageAccepted(Message::user("work".into())),
            Event::OperationStarted {
                id: "turn".into(),
                compacting: false,
            },
            Event::GenerationStarted,
            Event::ModelRequestStarted("model".into()),
            Event::ReasoningDelta("thinking".into()),
            Event::TextDelta("checking".into()),
            Event::ToolCallDelta {
                index: 0,
                name: Some("shell".into()),
                arguments: "{\"command\":".into(),
            },
        ] {
            projection.apply(&event);
        }
        let mut state = UiState::new();
        state.apply(Event::Snapshot(Box::new(projection.snapshot())));
        state.project.git_diff_path = Some("file.rs".into());
        state.project.git_diff = "local diff".into();
        state.apply(Event::Snapshot(Box::new(projection.snapshot())));
        assert_eq!(state.project.git_diff, "local diff");
        assert!(state.generating);
        let call = ToolCall {
            id: "call".into(),
            name: "shell".into(),
            arguments: serde_json::json!({"command":"pwd"}),
        };
        for event in [
            Event::ToolCallDelta {
                index: 0,
                name: None,
                arguments: "\"pwd\"}".into(),
            },
            Event::ToolCallFinished { index: 0, call },
            Event::ContextCompacted {
                summary: "summary".into(),
            },
            Event::ToolStarted {
                call_id: "call".into(),
            },
            Event::ToolOutputDelta {
                call_id: "call".into(),
                delta: "/project".into(),
            },
        ] {
            let changes = projection.apply(&event);
            state.apply(Event::Update(std::sync::Arc::new(crate::core::Update {
                session_id: "shared".into(),
                seq: projection.snapshot.seq,
                changes,
                event,
            })));
        }
        assert_eq!(state.blocks.len(), projection.snapshot.blocks.len());
        assert_eq!(
            state.block_ids,
            projection
                .snapshot
                .blocks
                .iter()
                .map(|block| block.id.clone())
                .collect::<Vec<_>>()
        );
        let index = state.tool_calls["call"];
        assert!(
            matches!(&state.blocks[index], ChatBlock::Tool { arguments, output, status: ToolStatus::Running, .. }
            if arguments.contains("pwd") && output.as_deref() == Some("/project"))
        );
        state.apply(Event::Snapshot(Box::new(projection.snapshot())));
        state.apply(Event::ToolOutputDelta {
            call_id: "call".into(),
            delta: "\nnext".into(),
        });
        assert!(
            matches!(&state.blocks[state.tool_calls["call"]], ChatBlock::Tool { output, .. }
            if output.as_deref() == Some("/project\nnext"))
        );
    }
    use ratatui::style::Color;
    use serde_json::json;

    #[test]
    fn thinking_is_collapsed_and_keyboard_toggleable() {
        let mut state = UiState::new();
        state.apply(Event::ResponseStarted);
        state.apply(Event::ReasoningDelta("working it out".into()));

        assert!(matches!(
            state.blocks[0],
            ChatBlock::Thinking {
                expanded: false,
                ..
            }
        ));
        state.select(0);
        assert_eq!(state.selected(), Some(0));
        state.toggle_selected();
        assert!(matches!(
            state.blocks[0],
            ChatBlock::Thinking { expanded: true, .. }
        ));
    }

    #[test]
    fn generation_moves_from_connecting_to_waiting_to_streaming() {
        let mut state = UiState::new();
        state.apply(Event::GenerationStarted);
        assert!(state.generating);
        assert!(state.connecting);
        assert!(!state.waiting);

        state.apply(Event::ModelRequestStarted("test-model".into()));
        assert!(state.connecting);

        state.apply(Event::ResponseHeadersReceived);
        assert!(!state.connecting);
        assert!(state.waiting);

        state.apply(Event::ResponseStarted);
        assert!(state.generating);
        assert!(!state.connecting);
        assert!(!state.waiting);

        state.apply(Event::GenerationFinished { duration: None });
        assert!(!state.generating);
        assert!(!state.connecting);
        assert!(!state.waiting);
    }

    #[test]
    fn cancellation_preserves_partial_blocks_and_fails_active_tools() {
        let mut state = UiState::new();
        state.apply(Event::GenerationStarted);
        state.apply(Event::ResponseStarted);
        state.apply(Event::ReasoningDelta("partial thought".into()));
        state.apply(Event::ToolCallDelta {
            index: 0,
            name: Some("read".into()),
            arguments: r#"{"path":"src/main.rs"}"#.into(),
        });

        state.apply(Event::GenerationCancelled);

        assert!(!state.generating);
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Thinking { content, .. } if content == "partial thought"
        ));
        assert!(matches!(
            &state.blocks[1],
            ChatBlock::Tool {
                status: ToolStatus::Failed,
                output: Some(output),
                ..
            } if output == CANCELLED_BY_USER
        ));
        assert!(matches!(
            state.blocks.last(),
            Some(ChatBlock::Message {
                content,
                kind: MessageKind::System,
                ..
            }) if content == CANCELLED_BY_USER
        ));

        state.apply(Event::GenerationStarted);
        state.apply(Event::ModelRequestStarted("test-model".into()));
        state.apply(Event::ResponseStarted);
        state.apply(Event::TextDelta("continued normally".into()));
        assert!(matches!(
            state.blocks.last(),
            Some(ChatBlock::Message {
                content,
                kind: MessageKind::Assistant,
                ..
            }) if content == "continued normally"
        ));
    }

    #[test]
    fn retry_status_is_visible_until_response_headers_arrive() {
        let mut state = UiState::new();
        state.apply(Event::GenerationStarted);
        state.apply(Event::Retrying {
            seconds: 5,
            attempt: 1,
            error: "connection closed".into(),
        });
        assert_eq!(
            state.notice.as_deref(),
            Some("retrying in 5s (retry 1): connection closed · Esc to cancel")
        );
        assert!(state.connecting);

        state.apply(Event::ResponseHeadersReceived);
        assert!(state.notice.is_none());
        assert!(!state.connecting);
        assert!(state.waiting);
    }

    #[test]
    fn a_discarded_response_leaves_no_blocks_of_the_broken_reply() {
        let mut state = UiState::new();
        state.apply(Event::GenerationStarted);
        state.push_user("go".into());
        state.apply(Event::ModelRequestStarted("model".into()));
        state.apply(Event::ResponseStarted);
        state.apply(Event::ReasoningDelta("half a thought".into()));
        state.apply(Event::TextDelta("half an answer".into()));
        state.apply(Event::ToolCallDelta {
            index: 0,
            name: Some("shell".into()),
            arguments: "{\"command\"".into(),
        });

        state.apply(Event::ResponseDiscarded);

        // Nothing of the unfinished reply survives: only the user
        // message is left, so the retried answer takes its place without
        // duplication.
        assert_eq!(state.blocks.len(), 1);
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Message {
                kind: MessageKind::User,
                ..
            }
        ));
        state.apply(Event::TextDelta("clean answer".into()));
        assert_eq!(state.blocks.len(), 2);
        assert!(matches!(
            state.blocks.last(),
            Some(ChatBlock::Message {
                content,
                kind: MessageKind::Assistant,
                ..
            }) if content == "clean answer"
        ));
    }

    #[test]
    fn context_compaction_marker_precedes_pending_user_message() {
        let mut state = UiState::new();
        state.apply(Event::GenerationStarted);
        state.push_user("continue".into());
        state.apply(Event::ContextChanged {
            tokens: 750,
            max_tokens: 1000,
        });
        state.apply(Event::CompactionStarted);
        assert_eq!(state.notice.as_deref(), Some("compacting context"));
        state.apply(Event::ContextCompacted {
            summary: "dense summary".into(),
        });

        assert_eq!(state.context_tokens, 750);
        assert!(state.notice.is_none());
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Message {
                kind: MessageKind::System,
                content,
                summary,
                expanded,
                ..
            } if content == "context compacted"
                && summary.as_deref() == Some("dense summary")
                && !expanded
        ));
        assert!(matches!(
            state.blocks[1],
            ChatBlock::Message {
                kind: MessageKind::User,
                ..
            }
        ));

        state.select(0);
        state.toggle_selected();
        assert!(matches!(
            state.blocks[0],
            ChatBlock::Message {
                kind: MessageKind::System,
                summary: Some(_),
                expanded: true,
                ..
            }
        ));
    }

    #[test]
    fn snapshot_restores_manual_compaction_marker_placement() {
        let mut projection = crate::core::state::Projection::new("compact".into());
        for event in [
            Event::MessageAccepted(Message::user("work".into())),
            Event::GenerationStarted,
            Event::TextDelta("done".into()),
            Event::GenerationFinished { duration: None },
            Event::OperationStarted {
                id: "compact".into(),
                compacting: true,
            },
        ] {
            projection.apply(&event);
        }
        let mut state = UiState::new();
        state.apply(Event::Snapshot(Box::new(projection.snapshot())));
        let event = Event::ContextCompacted {
            summary: "summary".into(),
        };
        let changes = projection.apply(&event);
        state.apply(Event::Update(std::sync::Arc::new(crate::core::Update {
            session_id: "compact".into(),
            seq: projection.snapshot.seq,
            changes,
            event,
        })));
        assert!(
            matches!(state.blocks.last().unwrap(), ChatBlock::Message { summary: Some(summary), .. } if summary == "summary")
        );
        assert_eq!(
            state.block_ids.last().unwrap(),
            &projection.snapshot.blocks.last().unwrap().id
        );
    }

    #[test]
    fn manual_compaction_marker_appends_to_the_conversation_end() {
        let mut state = UiState::new();
        state.push_user("build the feature".into());
        state.apply(Event::TextDelta("done".into()));
        state.apply(Event::GenerationFinished { duration: None });
        state.apply(Event::OperationStarted {
            id: "compact".into(),
            compacting: true,
        });
        state.apply(Event::ContextCompacted {
            summary: "dense summary".into(),
        });

        assert_eq!(state.blocks.len(), 3);
        assert!(matches!(
            &state.blocks[2],
            ChatBlock::Message {
                kind: MessageKind::System,
                content,
                summary,
                ..
            } if content == "context compacted"
                && summary.as_deref() == Some("dense summary")
        ));
        assert!(matches!(
            state.blocks[1],
            ChatBlock::Message {
                kind: MessageKind::Assistant,
                ..
            }
        ));
    }

    #[test]
    fn mid_turn_compaction_reindexes_active_tool_blocks() {
        let mut state = UiState::new();
        state.push_user("old request".into());
        state.apply(Event::TextDelta("old answer".into()));
        state.push_user("run it".into());
        state.apply(Event::GenerationStarted);
        state.apply(Event::ModelRequestStarted("model".into()));
        state.apply(Event::ResponseStarted);
        state.apply(Event::ToolCallDelta {
            index: 0,
            name: Some("shell".into()),
            arguments: "{}".into(),
        });
        state.apply(Event::ToolCallFinished {
            index: 0,
            call: ToolCall {
                id: "call_1".into(),
                name: "shell".into(),
                arguments: json!({}),
            },
        });

        // The mid-turn marker lands before the current user while the
        // tool block is still pending: the active block must keep
        // receiving its status and output.
        state.apply(Event::CompactionStarted);
        state.apply(Event::ContextCompacted {
            summary: "mid-turn summary".into(),
        });
        state.apply(Event::ToolStarted {
            call_id: "call_1".into(),
        });
        state.apply(Event::ToolOutputDelta {
            call_id: "call_1".into(),
            delta: "output".into(),
        });
        state.apply(Event::ToolResult {
            call_id: "call_1".into(),
            output: "output".into(),
            success: true,
            diff: None,
        });

        assert_eq!(state.blocks.len(), 5);
        assert!(matches!(
            &state.blocks[2],
            ChatBlock::Message {
                kind: MessageKind::System,
                summary: Some(summary),
                ..
            } if summary == "mid-turn summary"
        ));
        assert!(matches!(
            &state.blocks[3],
            ChatBlock::Message {
                kind: MessageKind::User,
                ..
            }
        ));
        assert!(matches!(
            &state.blocks[4],
            ChatBlock::Tool {
                call_id: Some(call_id),
                output: Some(output),
                status: ToolStatus::Done,
                ..
            } if call_id == "call_1" && output == "output"
        ));
        assert!(!state.blocks.iter().any(|block| matches!(
            block,
            ChatBlock::Tool {
                status: ToolStatus::Pending,
                ..
            }
        )));
    }

    #[test]
    fn loaded_history_restores_compaction_markers_with_summaries() {
        let mut state = UiState::new();
        state.apply(Event::History(vec![
            Message::user("old turn".into()),
            Message::system(format!("{COMPACTION_MARKER}\nsummarized the early turns")),
            Message::user("continue".into()),
        ]));

        assert!(matches!(
            &state.blocks[1],
            ChatBlock::Message {
                label,
                kind: MessageKind::System,
                content,
                summary,
                expanded,
                ..
            } if label == "System"
                && content == "context compacted"
                && summary.as_deref() == Some("summarized the early turns")
                && !expanded
        ));

        state.toggle(1);
        assert!(matches!(
            state.blocks[1],
            ChatBlock::Message {
                kind: MessageKind::System,
                summary: Some(_),
                expanded: true,
                ..
            }
        ));
    }

    #[test]
    fn user_and_assistant_messages_are_collapsible() {
        let mut state = UiState::new();
        state.push_user("hello".into());
        state.apply(Event::TextDelta("hi".into()));

        state.select(1);
        assert_eq!(state.selected(), Some(1));
        state.toggle_selected();
        assert!(matches!(
            state.blocks[1],
            ChatBlock::Message {
                expanded: false,
                ..
            }
        ));

        state.select_previous();
        assert_eq!(state.selected(), Some(0));
    }

    #[test]
    fn usage_updates_the_session_total() {
        let mut state = UiState::new();
        state.apply(Event::UsageChanged {
            total_tokens: 12_345,
            total_cost: Some(0.25),
        });
        assert_eq!(state.total_tokens, 12_345);
        assert_eq!(state.total_cost, Some(0.25));
    }

    #[test]
    fn errors_append_without_erasing_the_transcript() {
        let mut state = UiState::new();
        state.push_user("keep this".into());
        state.apply(Event::TextDelta("partial response".into()));
        state.apply(Event::Error("model turn limit reached".into()));

        assert_eq!(state.blocks.len(), 3);
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Message {
                content,
                kind: MessageKind::User,
                ..
            } if content == "keep this"
        ));
        assert!(matches!(
            state.blocks.last(),
            Some(ChatBlock::Message {
                content,
                kind: MessageKind::Error,
                ..
            }) if content == "model turn limit reached"
        ));
    }

    #[test]
    fn tool_call_and_result_share_one_block() {
        let mut state = UiState::new();
        let arguments = r#"{"path":"src/main.rs"}"#;
        state.apply(Event::ToolCallDelta {
            index: 0,
            name: Some("read".into()),
            arguments: arguments.into(),
        });
        state.apply(Event::ToolCallFinished {
            index: 0,
            call: ToolCall {
                id: "call_1".into(),
                name: "read".into(),
                arguments: json!({ "path": "src/main.rs" }),
            },
        });
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool { counter, .. }
                if counter.label() == format!("{} chars", arguments.chars().count())
        ));
        state.apply(Event::ApprovalRequested {
            approval_id: "approval".into(),
            call: ToolCall {
                id: "call_1".into(),
                name: "read".into(),
                arguments: json!({ "path": "src/main.rs" }),
            },
        });
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool {
                status: ToolStatus::WaitingApproval,
                elapsed,
                ..
            } if elapsed.started.is_none()
        ));
        state.apply(Event::ToolStarted {
            call_id: "call_1".into(),
        });
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool {
                status: ToolStatus::Running,
                elapsed,
                ..
            } if elapsed.started.is_some()
        ));
        state.apply(Event::ToolResult {
            call_id: "call_1".into(),
            output: "contents".into(),
            success: true,
            diff: None,
        });

        assert_eq!(state.blocks.len(), 1);
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool {
                output: Some(output),
                status: ToolStatus::Done,
                expanded: false,
                ..
            } if output == "contents"
        ));
    }

    #[test]
    fn tool_calling_assistant_message_is_labeled_status() {
        let mut state = UiState::new();
        state.apply(Event::GenerationStarted);
        state.apply(Event::ModelRequestStarted("test-model".into()));
        state.apply(Event::ResponseStarted);
        state.apply(Event::TextDelta("Let me check the file first.".into()));
        state.apply(Event::ToolCallDelta {
            index: 0,
            name: Some("read".into()),
            arguments: r#"{"path":"src/main.rs"}"#.into(),
        });

        // The moment the first tool call starts streaming, the turn is an
        // intermediate status rather than a final answer.
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Message {
                label,
                kind: MessageKind::Status,
                ..
            } if label == "Status"
        ));

        state.apply(Event::ToolCallFinished {
            index: 0,
            call: ToolCall {
                id: "call_1".into(),
                name: "read".into(),
                arguments: json!({ "path": "src/main.rs" }),
            },
        });

        // An assistant turn that requests tools is an intermediate status.
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Message {
                label,
                kind: MessageKind::Status,
                content,
                ..
            } if label == "Status"
                && content == "Let me check the file first."
        ));

        state.apply(Event::ModelRequestStarted("test-model".into()));
        state.apply(Event::ResponseStarted);
        state.apply(Event::TextDelta("Here is the answer.".into()));
        state.apply(Event::GenerationFinished {
            duration: Some(Duration::from_secs(3)),
        });

        // The final assistant turn keeps its label and carries the turn's
        // total time, from the user's prompt to the finished answer.
        assert!(matches!(
            state.blocks.last(),
            Some(ChatBlock::Message {
                label,
                kind: MessageKind::Assistant,
                duration: Some(duration),
                ..
            }) if label == "Assistant" && *duration == Duration::from_secs(3)
        ));
        // Intermediate statuses stay without a turn duration.
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Message {
                kind: MessageKind::Status,
                duration,
                ..
            } if duration.is_none()
        ));
    }

    #[test]
    fn loaded_history_marks_tool_calling_turns_as_status() {
        let mut state = UiState::new();
        state.apply(Event::History(vec![
            Message::user("do the thing".into()),
            Message::assistant(
                "Checking first.".into(),
                "test-model".into(),
                String::new(),
                vec![ToolCall {
                    id: "call_1".into(),
                    name: "read".into(),
                    arguments: json!({ "path": "src/main.rs" }),
                }],
            ),
            Message::tool("call_1".into(), "contents".into(), None, None),
            Message::assistant(
                "All done.".into(),
                "test-model".into(),
                String::new(),
                vec![],
            ),
        ]));

        // Blocks: you, status, tool, assistant.
        assert!(matches!(
            &state.blocks[1],
            ChatBlock::Message {
                label,
                kind: MessageKind::Status,
                content,
                ..
            } if label == "Status" && content == "Checking first."
        ));
        assert!(matches!(
            state.blocks.last(),
            Some(ChatBlock::Message {
                label,
                kind: MessageKind::Assistant,
                ..
            }) if label == "Assistant"
        ));
    }

    #[test]
    fn tool_output_deltas_stream_into_the_running_block() {
        let mut state = UiState::new();
        state.apply(Event::ToolCallDelta {
            index: 0,
            name: Some("shell".into()),
            arguments: r#"{"command":"build"}"#.into(),
        });
        state.apply(Event::ToolCallFinished {
            index: 0,
            call: ToolCall {
                id: "call_1".into(),
                name: "shell".into(),
                arguments: json!({}),
            },
        });
        state.apply(Event::ToolStarted {
            call_id: "call_1".into(),
        });
        state.apply(Event::ToolOutputDelta {
            call_id: "call_1".into(),
            delta: "step one\n".into(),
        });
        state.apply(Event::ToolOutputDelta {
            call_id: "call_1".into(),
            delta: "step two".into(),
        });

        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool {
                output: Some(output),
                status: ToolStatus::Running,
                counter,
                ..
            } if output == "step one\nstep two" && counter.label() == "2 lines"
        ));

        state.apply(Event::ToolResult {
            call_id: "call_1".into(),
            output: "final\nresult".into(),
            success: true,
            diff: None,
        });

        // The counter recounts the final output instead of stacking on the
        // streamed character count.
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool {
                output: Some(output),
                status: ToolStatus::Done,
                counter,
                ..
            } if output == "final\nresult" && counter.label() == "2 lines"
        ));

        // A delta arriving after the result is ignored.
        state.apply(Event::ToolOutputDelta {
            call_id: "call_1".into(),
            delta: "late".into(),
        });
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool { output: Some(output), .. } if output == "final\nresult"
        ));
    }

    #[test]
    fn a_finished_result_keeps_the_other_calls_of_a_batch_running() {
        let mut state = UiState::new();
        state.apply(Event::GenerationStarted);
        for (index, id) in [(0, "call_1"), (1, "call_2")] {
            state.apply(Event::ToolCallDelta {
                index,
                name: Some("shell".into()),
                arguments: "{}".into(),
            });
            state.apply(Event::ToolCallFinished {
                index,
                call: ToolCall {
                    id: id.into(),
                    name: "shell".into(),
                    arguments: json!({}),
                },
            });
            state.apply(Event::ToolStarted { call_id: id.into() });
        }

        state.apply(Event::ToolResult {
            call_id: "call_2".into(),
            output: "done".into(),
            success: true,
            diff: None,
        });

        // The calls of one assistant message run together, so one finished
        // result leaves the other call running, with its timer still going.
        assert!(state.tool_running);
        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool { status: ToolStatus::Running, elapsed, .. }
                if elapsed.started.is_some()
        ));
        assert!(matches!(
            &state.blocks[1],
            ChatBlock::Tool { status: ToolStatus::Done, elapsed, .. }
                if elapsed.started.is_none()
        ));

        state.apply(Event::ToolResult {
            call_id: "call_1".into(),
            output: "done".into(),
            success: true,
            diff: None,
        });
        assert!(!state.tool_running);
    }

    #[test]
    fn cancellation_preserves_streamed_tool_output() {
        let mut state = UiState::new();
        state.apply(Event::GenerationStarted);
        state.apply(Event::ToolCallDelta {
            index: 0,
            name: Some("shell".into()),
            arguments: "{}".into(),
        });
        state.apply(Event::ToolCallFinished {
            index: 0,
            call: ToolCall {
                id: "call_1".into(),
                name: "shell".into(),
                arguments: json!({}),
            },
        });
        state.apply(Event::ToolStarted {
            call_id: "call_1".into(),
        });
        state.apply(Event::ToolOutputDelta {
            call_id: "call_1".into(),
            delta: "partial output".into(),
        });

        state.apply(Event::GenerationCancelled);

        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool {
                output: Some(output),
                status: ToolStatus::Failed,
                ..
            } if output == "partial output"
        ));
    }

    #[test]
    fn approval_pauses_every_pending_tool_in_the_batch() {
        let mut state = UiState::new();
        for index in 0..2 {
            state.apply(Event::ToolCallDelta {
                index,
                name: Some("read".into()),
                arguments: "{}".into(),
            });
            state.apply(Event::ToolCallFinished {
                index,
                call: ToolCall {
                    id: format!("call_{index}"),
                    name: "read".into(),
                    arguments: json!({}),
                },
            });
        }

        state.apply(Event::ApprovalRequested {
            approval_id: "approval".into(),
            call: ToolCall {
                id: "call_0".into(),
                name: "read".into(),
                arguments: json!({}),
            },
        });

        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool {
                status: ToolStatus::WaitingApproval,
                elapsed,
                ..
            } if elapsed.started.is_none()
        ));
        assert!(matches!(
            &state.blocks[1],
            ChatBlock::Tool {
                status: ToolStatus::Pending,
                elapsed,
                ..
            } if elapsed.started.is_none()
        ));

        state.apply(Event::ToolStarted {
            call_id: "call_0".into(),
        });

        assert!(matches!(
            &state.blocks[0],
            ChatBlock::Tool { elapsed, .. } if elapsed.started.is_some()
        ));
        assert!(matches!(
            &state.blocks[1],
            ChatBlock::Tool { elapsed, .. } if elapsed.started.is_none()
        ));
    }

    #[test]
    fn tool_counter_switches_permanently_from_chars_to_lines() {
        let mut counter = ToolCounter::default();
        counter.push("abcé");
        assert_eq!(counter.label(), "4 chars");

        counter.push("\nnext");
        assert_eq!(counter.label(), "2 lines");

        counter.push(" text\n");
        assert_eq!(counter.label(), "3 lines");
    }

    #[test]
    fn tool_counter_handles_streamed_newline_escapes() {
        let mut counter = ToolCounter::default();
        counter.push(r"first\");
        assert_eq!(counter.label(), "6 chars");

        counter.push("nsecond");
        assert_eq!(counter.label(), "2 lines");

        counter.push(r"\\nthird\nfourth");
        assert_eq!(counter.label(), "3 lines");
    }

    #[test]
    fn visibility_commands_change_existing_and_new_blocks() {
        let mut state = UiState::new();
        state.apply(Event::ReasoningDelta("existing".into()));
        state.apply(Event::ToolCallDelta {
            index: 0,
            name: Some("read".into()),
            arguments: "{}".into(),
        });
        state.toggle_thinking_default();
        state.toggle_tools_default();
        assert!(state.notice.is_none());

        assert!(matches!(
            state.blocks[0],
            ChatBlock::Thinking { expanded: true, .. }
        ));
        assert!(matches!(
            state.blocks[1],
            ChatBlock::Tool { expanded: true, .. }
        ));

        state.apply(Event::ReasoningDelta("visible".into()));
        state.apply(Event::ToolCallDelta {
            index: 1,
            name: Some("read".into()),
            arguments: "{}".into(),
        });

        assert!(matches!(
            state.blocks[2],
            ChatBlock::Thinking { expanded: true, .. }
        ));
        assert!(matches!(
            state.blocks[3],
            ChatBlock::Tool { expanded: true, .. }
        ));

        state.toggle_thinking_default();
        state.toggle_tools_default();
        assert!(state.blocks.iter().all(|block| !matches!(
            block,
            ChatBlock::Thinking { expanded: true, .. } | ChatBlock::Tool { expanded: true, .. }
        )));
    }

    #[test]
    fn plan_updates_open_the_pane_and_plan_tools_stay_in_chat() {
        let mut state = UiState::new();
        state.apply(Event::PlanChanged(Some(ExecutionPlan {
            explanation: None,
            plan: vec![crate::tool::PlanStep {
                step: "implement pane".into(),
                status: crate::tool::PlanStatus::InProgress,
            }],
        })));
        assert!(state.plan_panel);
        assert_eq!(state.plan.as_ref().unwrap().plan[0].step, "implement pane");

        state.toggle_plan_panel();
        assert!(!state.plan_panel);
        state.apply(Event::ToolCallDelta {
            index: 0,
            name: Some("update_plan".into()),
            arguments: "{}".into(),
        });
        assert!(matches!(
            state.blocks[0],
            ChatBlock::Tool { ref name, .. } if name == "update_plan"
        ));
    }

    #[test]
    fn fullscreen_diff_has_independent_open_and_scroll_state() {
        let mut state = UiState::new();
        state.project.git_diff = "old file diff".into();
        state.project.git_diff_path = Some("old.rs".into());
        state.git_diff_scroll = 10;

        state.open_fullscreen_git_diff(Some("src/new.rs".into()));
        assert!(state.git_fullscreen_diff);
        assert_eq!(state.git_diff_scroll, 0);
        assert!(state.project.git_diff.is_empty());
        assert_eq!(
            state.project.git_diff_path.as_deref(),
            Some(std::path::Path::new("src/new.rs"))
        );

        state.close_fullscreen_git_diff();
        assert!(!state.git_fullscreen_diff);
        assert!(state.project.git_diff_path.is_none());
    }

    #[test]
    fn large_paste_moves_and_deletes_as_one_input_item() {
        let mut state = UiState::new();
        state.insert_char('a');
        state.insert_paste("long paste", 4);
        state.insert_char('z');

        assert_eq!(state.input, "along pastez");
        assert!(state.input_lines()[0].spans.iter().any(|span| {
            span.content == " Pasted 10 chars " && span.style.bg == Some(Color::Magenta)
        }));

        state.move_input_left();
        state.move_input_left();
        state.delete();
        assert_eq!(state.input, "az");
    }

    #[test]
    fn home_and_end_move_around_collapsed_pastes() {
        let mut state = UiState::new();
        state.insert_char('a');
        state.insert_paste("long paste", 4);
        state.insert_char('z');

        state.move_input_home();
        state.insert_char('>');
        state.move_input_end();
        state.insert_char('<');

        assert_eq!(state.input, ">along pastez<");
        assert!(
            state.input_lines()[0]
                .spans
                .iter()
                .any(|span| span.content == " Pasted 10 chars ")
        );
    }

    #[test]
    fn word_navigation_uses_non_alphanumeric_boundaries() {
        let mut state = UiState::new();
        state.set_input("alpha-beta gamma".into());

        state.move_input_word_left();
        state.insert_char('|');
        assert_eq!(state.input, "alpha-beta |gamma");

        state.move_input_word_left();
        state.insert_char('|');
        assert_eq!(state.input, "alpha-|beta |gamma");

        state.move_input_word_right();
        state.insert_char('|');
        assert_eq!(state.input, "alpha-|beta ||gamma");
    }

    #[test]
    fn word_backspace_deletes_words_but_keeps_punctuation_boundaries() {
        let mut state = UiState::new();
        state.set_input("alpha-beta gamma".into());

        state.delete_input_word_back();
        assert_eq!(state.input, "alpha-beta ");
        state.delete_input_word_back();
        assert_eq!(state.input, "alpha-");
    }

    #[test]
    fn word_navigation_keeps_collapsed_pastes_atomic() {
        let mut state = UiState::new();
        state.insert_char('a');
        state.insert_paste("long paste", 4);
        state.insert_char('z');

        state.move_input_word_left();
        assert_eq!(state.input_cursor, "along paste".len());
        state.move_input_word_left();
        assert_eq!(state.input_cursor, 1);
    }

    #[test]
    fn search_word_editing_uses_the_same_boundaries() {
        let mut search = ChatSearch {
            query: "alpha-beta gamma".into(),
            cursor: "alpha-beta gamma".len(),
            current: 0,
            total: 0,
        };

        search.move_word_left();
        assert_eq!(search.cursor, "alpha-beta ".len());
        search.delete_word_back();
        assert_eq!(search.query, "alpha-gamma");
        assert_eq!(search.cursor, "alpha-".len());
    }

    #[test]
    fn image_plates_are_atomic_input_items() {
        let mut state = UiState::new();
        state.insert_char('a');
        state.insert_image(ImageContent {
            mime_type: "image/png".into(),
            data: "aW1hZ2U=".into(),
            path: None,
            width: 10,
            height: 20,
        });
        state.insert_char('z');

        assert!(
            state.input_lines()[0]
                .spans
                .iter()
                .any(|span| span.content == " Image · 10×20 ")
        );
        let plate = state.input_lines();
        let image = plate[0]
            .spans
            .iter()
            .position(|span| span.content == " Image · 10×20 ")
            .unwrap();
        assert_eq!(plate[0].spans[image + 1].content, " ");

        state.move_input_left();
        state.backspace();
        let prompt = state.take_input().unwrap();
        assert_eq!(prompt.content, "az");
        assert!(prompt.images.is_empty());
    }

    #[test]
    fn pending_image_load_is_visible_and_blocks_submission() {
        let mut state = UiState::new();
        let id = state.begin_image_load("Processing image");
        state.insert_char('x');

        assert!(state.image_loading());
        assert!(state.take_input().is_none());
        assert!(state.input_lines()[0].spans.iter().any(|span| {
            span.content.starts_with(" Processing image · ") && span.style.bg == Some(Color::Yellow)
        }));

        assert!(state.finish_image_load(
            id,
            ImageContent {
                mime_type: "image/png".into(),
                data: "aW1hZ2U=".into(),
                path: None,
                width: 10,
                height: 20,
            }
        ));
        assert!(!state.image_loading());
        assert_eq!(state.take_input().unwrap().content, "x");
    }

    #[test]
    fn clipboard_text_replaces_pending_plate_at_its_original_position() {
        let mut state = UiState::new();
        state.insert_char('a');
        let id = state.begin_image_load("Reading clipboard");
        state.insert_char('z');

        assert!(state.replace_image_load_with_paste(id, "one\ntwo", 200));
        let prompt = state.take_input().unwrap();
        assert_eq!(prompt.content, "aone\ntwoz");
        assert!(prompt.images.is_empty());
    }

    #[test]
    fn image_only_input_can_be_submitted() {
        let mut state = UiState::new();
        state.insert_image(ImageContent {
            mime_type: "image/png".into(),
            data: "aW1hZ2U=".into(),
            path: None,
            width: 1,
            height: 1,
        });

        let prompt = state.take_input().unwrap();
        assert!(prompt.content.is_empty());
        assert_eq!(prompt.images.len(), 1);
    }

    #[test]
    fn short_multiline_paste_remains_visible_text() {
        let mut state = UiState::new();
        state.insert_paste("one\ntwo", 200);
        let lines = state.input_lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].spans[1].content, "one");
        assert_eq!(lines[1].spans[1].content, "two");
    }

    #[test]
    fn terminal_carriage_returns_can_be_normalized_before_paste() {
        let mut state = UiState::new();
        let text = "one\r\ntwo\rthree"
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        state.insert_paste(&text, 200);

        assert_eq!(state.input, "one\ntwo\nthree");
        assert_eq!(state.input_lines().len(), 3);
    }

    #[test]
    fn elapsed_time_stays_frozen_while_paused() {
        let mut elapsed = Elapsed::started();
        elapsed.finish();
        let paused = elapsed.value();

        std::thread::sleep(Duration::from_millis(2));

        assert_eq!(elapsed.value(), paused);
        elapsed.resume();
        assert!(elapsed.started.is_some());
    }
}
