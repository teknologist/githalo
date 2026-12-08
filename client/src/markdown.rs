//! 纯 Rust CommonMark / GFM 文档解析、目录大纲（TOC）提取、代码块高亮及仓内安全链接/图片路径校验。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, Options, Parser, Tag, TagEnd,
};

use crate::i18n::{is_zh, tr};
use crate::syntax::{self, SyntaxSpan};

/// 允许解析预览的 Markdown 源文档上限（512 KiB），超限截断并提示切换源码。
pub const MAX_MARKDOWN_BYTES: usize = 512 * 1024;
/// 单次预览产出的最大块级元素数量，避免超长碎片文档撑爆虚拟列表。
pub const MAX_BLOCKS: usize = 3_000;
/// GFM 表格最大列数上限。
pub const MAX_TABLE_COLS: usize = 24;
/// GFM 表格最大数据行数上限。
pub const MAX_TABLE_ROWS: usize = 500;
/// 列表展示最大缩进层级。
pub const MAX_LIST_DEPTH: usize = 6;
/// 单篇 Markdown 所有代码块共享的累计高亮时间预算（400ms）。
const CODE_HIGHLIGHT_TOTAL_BUDGET: Duration = Duration::from_millis(400);
/// 单个代码块最多高亮的行数，超出部分保留纯文本降级。
const MAX_CODE_BLOCK_HIGHLIGHT_LINES: usize = 600;
/// 本地图片安全加载体积上限（16 MiB）。
const MAX_LOCAL_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// 判断给定路径是否为受支持的 Markdown 文档。
pub fn is_markdown_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdx"
    )
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub link_idx: Option<usize>,
}

impl InlineStyle {
    fn is_plain(self) -> bool {
        !self.bold && !self.italic && !self.strikethrough && !self.code && self.link_idx.is_none()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InlineSpan {
    pub start: usize,
    pub end: usize,
    pub style: InlineStyle,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarkdownLink {
    pub url: String,
    pub title: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RichText {
    pub text: String,
    /// 保证严格按 `start` 递增、互不重叠、全部落在 UTF-8 字符边界。
    pub spans: Vec<InlineSpan>,
    pub links: Vec<MarkdownLink>,
}

impl RichText {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    pub fn plain_text(&self) -> String {
        self.text.replace('\u{00A0}', " ").trim().to_owned()
    }
}

#[derive(Default)]
struct RichTextBuilder {
    text: String,
    spans: Vec<InlineSpan>,
    links: Vec<MarkdownLink>,
    bold_depth: usize,
    italic_depth: usize,
    strike_depth: usize,
    link_stack: Vec<usize>,
}

impl RichTextBuilder {
    fn current_style(&self, code: bool) -> InlineStyle {
        InlineStyle {
            bold: self.bold_depth > 0,
            italic: self.italic_depth > 0,
            strikethrough: self.strike_depth > 0,
            code,
            link_idx: self.link_stack.last().copied(),
        }
    }

    fn push_styled(&mut self, fragment: &str, style: InlineStyle) {
        if fragment.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(fragment);
        let end = self.text.len();
        if style.is_plain() {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.end == start
            && last.style == style
        {
            last.end = end;
        } else {
            self.spans.push(InlineSpan { start, end, style });
        }
    }

    fn push_text(&mut self, fragment: &str) {
        let style = self.current_style(false);
        self.push_styled(fragment, style);
    }

    fn push_inline_code(&mut self, code: &str) {
        let style = self.current_style(true);
        // 用不间断空格留出左右呼吸内边距，让浅底圆角视觉更近似行内胶囊。
        self.push_styled("\u{00A0}", style);
        self.push_styled(code, style);
        self.push_styled("\u{00A0}", style);
    }

    fn push_link(&mut self, url: String, title: String) {
        let idx = self.links.len();
        self.links.push(MarkdownLink { url, title });
        self.link_stack.push(idx);
    }

    fn pop_link(&mut self) {
        self.link_stack.pop();
    }

    fn finish(self) -> RichText {
        RichText {
            text: self.text,
            spans: self.spans,
            links: self.links,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CalloutKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TableAlign {
    Left,
    Center,
    Right,
}

impl From<Alignment> for TableAlign {
    fn from(value: Alignment) -> Self {
        match value {
            Alignment::None | Alignment::Left => Self::Left,
            Alignment::Center => Self::Center,
            Alignment::Right => Self::Right,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TocEntry {
    pub level: u8,
    pub title: String,
    pub anchor: String,
    pub block_index: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HighlightedCodeLine {
    pub text: String,
    pub spans: Vec<SyntaxSpan>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        text: RichText,
        anchor: String,
    },
    Paragraph {
        text: RichText,
    },
    CodeBlock {
        language: String,
        raw_code: String,
        lines: Vec<HighlightedCodeLine>,
    },
    BlockQuote {
        callout: Option<CalloutKind>,
        paragraphs: Vec<RichText>,
    },
    ListItem {
        depth: usize,
        ordered_number: Option<u64>,
        task: Option<bool>,
        text: RichText,
        extra_paragraphs: Vec<RichText>,
    },
    Table {
        alignments: Vec<TableAlign>,
        headers: Vec<RichText>,
        rows: Vec<Vec<RichText>>,
        truncated_rows: usize,
    },
    Image {
        alt: String,
        url: String,
        title: String,
        link_url: Option<String>,
    },
    ThematicBreak,
    TruncatedNotice {
        original_bytes: usize,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MarkdownDocument {
    pub blocks: Vec<MarkdownBlock>,
    pub toc: Vec<TocEntry>,
    pub anchor_to_block: BTreeMap<String, usize>,
    pub light_theme: bool,
}

impl MarkdownDocument {
    pub fn find_anchor(&self, raw_anchor: &str) -> Option<usize> {
        let trimmed = raw_anchor.trim().trim_start_matches('#');
        if trimmed.is_empty() {
            return None;
        }
        let decoded = percent_decode(trimmed);
        self.anchor_to_block
            .get(&decoded)
            .or_else(|| self.anchor_to_block.get(&decoded.to_ascii_lowercase()))
            .or_else(|| self.anchor_to_block.get(&slugify_heading(&decoded)))
            .copied()
    }
}

/// 生成兼容 GitHub / GFM 的标题锚点（保留中文等 Unicode 字母数字与 `-`/`_`）。
pub fn slugify_heading(title: &str) -> String {
    let mut slug = String::with_capacity(title.len());
    for ch in title.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            for lower in ch.to_lowercase() {
                slug.push(lower);
            }
        } else if ch.is_whitespace() {
            slug.push('-');
        }
    }
    slug
}

fn truncate_utf8_prefix(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

fn map_blockquote_kind(kind: Option<BlockQuoteKind>) -> Option<CalloutKind> {
    kind.map(|k| match k {
        BlockQuoteKind::Note => CalloutKind::Note,
        BlockQuoteKind::Tip => CalloutKind::Tip,
        BlockQuoteKind::Important => CalloutKind::Important,
        BlockQuoteKind::Warning => CalloutKind::Warning,
        BlockQuoteKind::Caution => CalloutKind::Caution,
    })
}

fn is_html_line_break(raw: &str) -> bool {
    let normalized = raw.trim().to_ascii_lowercase();
    matches!(normalized.as_str(), "<br>" | "<br/>" | "<br />")
}

struct ActiveHeading {
    level: u8,
    explicit_id: Option<String>,
    builder: RichTextBuilder,
}

struct ActiveCodeBlock {
    language: String,
    raw: String,
}

struct ActiveQuote {
    callout: Option<CalloutKind>,
    paragraphs: Vec<RichText>,
    current: Option<RichTextBuilder>,
}

struct ActiveListLevel {
    next_number: Option<u64>,
}

struct ActiveListItem {
    depth: usize,
    ordered_number: Option<u64>,
    task: Option<bool>,
    primary: Option<RichText>,
    extra_paragraphs: Vec<RichText>,
    current: Option<RichTextBuilder>,
    emitted: bool,
}

struct ActiveTable {
    alignments: Vec<TableAlign>,
    in_head: bool,
    headers: Vec<RichText>,
    rows: Vec<Vec<RichText>>,
    current_row: Vec<RichText>,
    current_cell: Option<RichTextBuilder>,
    truncated_rows: usize,
}

struct ActiveParagraph {
    builder: RichTextBuilder,
    standalone_image: Option<PendingImage>,
    saw_non_image_content: bool,
}

struct PendingImage {
    url: String,
    title: String,
    alt: String,
    link_url: Option<String>,
}

struct ImageCapture {
    url: String,
    title: String,
    alt: String,
}

struct ActiveFootnote {
    label: String,
    builder: RichTextBuilder,
    wrote_prefix: bool,
}

struct ParseState {
    doc: MarkdownDocument,
    anchor_counts: HashMap<String, usize>,
    heading: Option<ActiveHeading>,
    code_block: Option<ActiveCodeBlock>,
    quote_stack: Vec<ActiveQuote>,
    list_stack: Vec<ActiveListLevel>,
    item_stack: Vec<ActiveListItem>,
    table: Option<ActiveTable>,
    paragraph: Option<ActiveParagraph>,
    image: Option<ImageCapture>,
    footnote: Option<ActiveFootnote>,
    html_block: bool,
    metadata_block: bool,
    highlight_started: Instant,
    highlight_budget_exhausted: bool,
}

impl ParseState {
    fn new(light_theme: bool) -> Self {
        Self {
            doc: MarkdownDocument {
                blocks: Vec::new(),
                toc: Vec::new(),
                anchor_to_block: BTreeMap::new(),
                light_theme,
            },
            anchor_counts: HashMap::new(),
            heading: None,
            code_block: None,
            quote_stack: Vec::new(),
            list_stack: Vec::new(),
            item_stack: Vec::new(),
            table: None,
            paragraph: None,
            image: None,
            footnote: None,
            html_block: false,
            metadata_block: false,
            highlight_started: Instant::now(),
            highlight_budget_exhausted: false,
        }
    }

    fn can_push_block(&self) -> bool {
        self.doc.blocks.len() < MAX_BLOCKS
    }

    fn push_block(&mut self, block: MarkdownBlock) -> Option<usize> {
        if !self.can_push_block() {
            return None;
        }
        let idx = self.doc.blocks.len();
        self.doc.blocks.push(block);
        Some(idx)
    }

    fn allocate_anchor(&mut self, base: String) -> String {
        let base_key = if base.is_empty() {
            "section".to_owned()
        } else {
            base
        };
        let count = self.anchor_counts.entry(base_key.clone()).or_insert(0);
        let final_slug = if *count == 0 {
            base_key
        } else {
            format!("{base_key}-{}", *count)
        };
        *count += 1;
        final_slug
    }

    fn flush_active_list_item(&mut self) {
        let can_push = self.can_push_block();
        let Some(item) = self.item_stack.last_mut() else {
            return;
        };
        if let Some(current) = item.current.take() {
            let built = current.finish();
            if !built.is_empty() || item.primary.is_none() {
                if item.primary.is_none() {
                    item.primary = Some(built);
                } else {
                    item.extra_paragraphs.push(built);
                }
            }
        }
        if !item.emitted {
            let text = item.primary.take().unwrap_or_default();
            let extra_paragraphs = std::mem::take(&mut item.extra_paragraphs);
            let should_emit =
                !text.is_empty() || !extra_paragraphs.is_empty() || item.task.is_some();
            item.emitted = true;
            let depth = item.depth;
            let ordered_number = item.ordered_number;
            let task = item.task;
            if should_emit && can_push {
                self.doc.blocks.push(MarkdownBlock::ListItem {
                    depth,
                    ordered_number,
                    task,
                    text,
                    extra_paragraphs,
                });
            }
        } else {
            let extra_paragraphs = std::mem::take(&mut item.extra_paragraphs);
            let depth = item.depth;
            for p in extra_paragraphs {
                if !p.is_empty() && can_push && self.doc.blocks.len() < MAX_BLOCKS {
                    self.doc.blocks.push(MarkdownBlock::ListItem {
                        depth,
                        ordered_number: None,
                        task: None,
                        text: p,
                        extra_paragraphs: Vec::new(),
                    });
                }
            }
        }
    }

    fn active_inline_builder(&mut self) -> Option<&mut RichTextBuilder> {
        if let Some(h) = &mut self.heading {
            return Some(&mut h.builder);
        }
        if let Some(t) = &mut self.table
            && let Some(cell) = &mut t.current_cell
        {
            return Some(cell);
        }
        if let Some(q) = self.quote_stack.last_mut() {
            return Some(q.current.get_or_insert_with(RichTextBuilder::default));
        }
        if let Some(item) = self.item_stack.last_mut() {
            return Some(item.current.get_or_insert_with(RichTextBuilder::default));
        }
        if let Some(p) = &mut self.paragraph {
            return Some(&mut p.builder);
        }
        if let Some(f) = &mut self.footnote {
            return Some(&mut f.builder);
        }
        None
    }

    fn build_code_lines(&mut self, language: &str, raw_code: &str) -> Vec<HighlightedCodeLine> {
        let trimmed_code = raw_code.strip_suffix('\n').unwrap_or(raw_code);
        let raw_lines: Vec<&str> = trimmed_code.split('\n').collect();
        let line_count = raw_lines.len();
        let can_highlight = !self.highlight_budget_exhausted
            && line_count <= MAX_CODE_BLOCK_HIGHLIGHT_LINES
            && !language.trim().is_empty();

        let spans_per_line = if can_highlight {
            let elapsed = self.highlight_started.elapsed();
            if elapsed >= CODE_HIGHLIGHT_TOTAL_BUDGET {
                self.highlight_budget_exhausted = true;
                vec![Vec::new(); line_count]
            } else {
                let remaining = CODE_HIGHLIGHT_TOTAL_BUDGET.saturating_sub(elapsed);
                let spans = syntax::highlight_code_snippet_for_theme(
                    language,
                    trimmed_code,
                    self.doc.light_theme,
                    remaining,
                );
                if self.highlight_started.elapsed() >= CODE_HIGHLIGHT_TOTAL_BUDGET {
                    self.highlight_budget_exhausted = true;
                }
                spans
            }
        } else {
            vec![Vec::new(); line_count]
        };

        raw_lines
            .into_iter()
            .enumerate()
            .map(|(idx, line)| {
                let text = line.trim_end_matches('\r').to_owned();
                let spans = spans_per_line.get(idx).cloned().unwrap_or_default();
                HighlightedCodeLine { text, spans }
            })
            .collect()
    }

    fn handle_event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.handle_start(tag),
            Event::End(end) => self.handle_end(end),
            Event::Text(text) => self.handle_text(&text),
            Event::Code(code) => self.handle_inline_code(&code),
            Event::InlineMath(math) | Event::DisplayMath(math) => self.handle_inline_code(&math),
            Event::SoftBreak => {
                if let Some(img) = &mut self.image {
                    img.alt.push(' ');
                } else if let Some(b) = self.active_inline_builder() {
                    b.push_text(" ");
                }
            }
            Event::HardBreak => {
                if let Some(img) = &mut self.image {
                    img.alt.push(' ');
                } else if let Some(b) = self.active_inline_builder() {
                    b.push_text("\n");
                }
            }
            Event::Rule => {
                self.flush_active_list_item();
                self.push_block(MarkdownBlock::ThematicBreak);
            }
            Event::TaskListMarker(checked) => {
                if let Some(item) = self.item_stack.last_mut()
                    && item.task.is_none()
                {
                    item.task = Some(checked);
                }
            }
            Event::FootnoteReference(label) => {
                if let Some(b) = self.active_inline_builder() {
                    b.push_inline_code(&format!("[^{label}]"));
                }
            }
            Event::InlineHtml(html) => {
                if is_html_line_break(&html)
                    && let Some(b) = self.active_inline_builder()
                {
                    b.push_text("\n");
                }
            }
            Event::Html(_) => {}
        }
    }

    fn handle_start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { level, id, .. } => {
                self.flush_active_list_item();
                self.heading = Some(ActiveHeading {
                    level: level as u8,
                    explicit_id: id.map(|s| s.into_string()),
                    builder: RichTextBuilder::default(),
                });
            }
            Tag::BlockQuote(kind) => {
                self.flush_active_list_item();
                self.quote_stack.push(ActiveQuote {
                    callout: map_blockquote_kind(kind),
                    paragraphs: Vec::new(),
                    current: None,
                });
            }
            Tag::CodeBlock(kind) => {
                self.flush_active_list_item();
                let language = match kind {
                    CodeBlockKind::Indented => String::new(),
                    CodeBlockKind::Fenced(lang) => lang
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                };
                self.code_block = Some(ActiveCodeBlock {
                    language,
                    raw: String::new(),
                });
            }
            Tag::HtmlBlock => {
                self.html_block = true;
            }
            Tag::MetadataBlock(_) => {
                self.metadata_block = true;
            }
            Tag::List(start_num) => {
                self.flush_active_list_item();
                self.list_stack.push(ActiveListLevel {
                    next_number: start_num,
                });
            }
            Tag::Item => {
                let ordered_number = self.list_stack.last_mut().and_then(|lvl| {
                    let cur = lvl.next_number;
                    if let Some(n) = &mut lvl.next_number {
                        *n = n.saturating_add(1);
                    }
                    cur
                });
                let depth = self.list_stack.len().saturating_sub(1).min(MAX_LIST_DEPTH);
                self.item_stack.push(ActiveListItem {
                    depth,
                    ordered_number,
                    task: None,
                    primary: None,
                    extra_paragraphs: Vec::new(),
                    current: None,
                    emitted: false,
                });
            }
            Tag::Table(alignments) => {
                self.flush_active_list_item();
                self.table = Some(ActiveTable {
                    alignments: alignments.into_iter().map(TableAlign::from).collect(),
                    in_head: false,
                    headers: Vec::new(),
                    rows: Vec::new(),
                    current_row: Vec::new(),
                    current_cell: None,
                    truncated_rows: 0,
                });
            }
            Tag::TableHead => {
                if let Some(t) = &mut self.table {
                    t.in_head = true;
                    t.current_row.clear();
                }
            }
            Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.current_row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(t) = &mut self.table {
                    t.current_cell = Some(RichTextBuilder::default());
                }
            }
            Tag::Paragraph => {
                if let Some(q) = self.quote_stack.last_mut() {
                    if q.current.is_none() {
                        q.current = Some(RichTextBuilder::default());
                    }
                } else if let Some(item) = self.item_stack.last_mut() {
                    if item.current.is_none() {
                        item.current = Some(RichTextBuilder::default());
                    }
                } else if self.footnote.is_some() {
                    if let Some(f) = &mut self.footnote
                        && !f.builder.text.is_empty()
                    {
                        f.builder.push_text("\n");
                    }
                } else {
                    self.paragraph = Some(ActiveParagraph {
                        builder: RichTextBuilder::default(),
                        standalone_image: None,
                        saw_non_image_content: false,
                    });
                }
            }
            Tag::FootnoteDefinition(label) => {
                let mut builder = RichTextBuilder::default();
                builder.push_inline_code(&format!("[^{label}]"));
                builder.push_text(" ");
                self.footnote = Some(ActiveFootnote {
                    label: label.into_string(),
                    builder,
                    wrote_prefix: true,
                });
            }
            Tag::Emphasis => {
                if let Some(b) = self.active_inline_builder() {
                    b.italic_depth += 1;
                }
            }
            Tag::Strong => {
                if let Some(b) = self.active_inline_builder() {
                    b.bold_depth += 1;
                }
            }
            Tag::Strikethrough => {
                if let Some(b) = self.active_inline_builder() {
                    b.strike_depth += 1;
                }
            }
            Tag::Link {
                dest_url, title, ..
            } => {
                if let Some(b) = self.active_inline_builder() {
                    b.push_link(dest_url.into_string(), title.into_string());
                }
            }
            Tag::Image {
                dest_url, title, ..
            } => {
                self.image = Some(ImageCapture {
                    url: dest_url.into_string(),
                    title: title.into_string(),
                    alt: String::new(),
                });
            }
            Tag::DefinitionList | Tag::DefinitionListTitle | Tag::DefinitionListDefinition => {}
            Tag::Superscript | Tag::Subscript => {}
        }
    }

    fn handle_end(&mut self, end: TagEnd) {
        match end {
            TagEnd::Heading(_) => {
                if let Some(h) = self.heading.take() {
                    let rich = h.builder.finish();
                    let title = rich.plain_text();
                    let base = h
                        .explicit_id
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| slugify_heading(&title));
                    let anchor = self.allocate_anchor(base);
                    if let Some(block_index) = self.push_block(MarkdownBlock::Heading {
                        level: h.level,
                        text: rich,
                        anchor: anchor.clone(),
                    }) {
                        self.doc.anchor_to_block.insert(anchor.clone(), block_index);
                        self.doc.toc.push(TocEntry {
                            level: h.level,
                            title,
                            anchor,
                            block_index,
                        });
                    }
                }
            }
            TagEnd::BlockQuote(_) => {
                if let Some(mut q) = self.quote_stack.pop() {
                    if let Some(cur) = q.current.take() {
                        let built = cur.finish();
                        if !built.is_empty() {
                            q.paragraphs.push(built);
                        }
                    }
                    if let Some(parent_q) = self.quote_stack.last_mut() {
                        parent_q.paragraphs.extend(q.paragraphs);
                    } else if !q.paragraphs.is_empty() {
                        self.push_block(MarkdownBlock::BlockQuote {
                            callout: q.callout,
                            paragraphs: q.paragraphs,
                        });
                    }
                }
            }
            TagEnd::CodeBlock => {
                if let Some(cb) = self.code_block.take() {
                    let lines = self.build_code_lines(&cb.language, &cb.raw);
                    let raw_code = cb.raw.strip_suffix('\n').unwrap_or(&cb.raw).to_owned();
                    self.push_block(MarkdownBlock::CodeBlock {
                        language: cb.language,
                        raw_code,
                        lines,
                    });
                }
            }
            TagEnd::HtmlBlock => {
                self.html_block = false;
            }
            TagEnd::MetadataBlock(_) => {
                self.metadata_block = false;
            }
            TagEnd::List(_) => {
                self.list_stack.pop();
            }
            TagEnd::Item => {
                self.flush_active_list_item();
                self.item_stack.pop();
            }
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    t.in_head = false;
                    t.headers = std::mem::take(&mut t.current_row);
                    if t.headers.len() > MAX_TABLE_COLS {
                        t.headers.truncate(MAX_TABLE_COLS);
                    }
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = &mut self.table {
                    let mut row = std::mem::take(&mut t.current_row);
                    if row.len() > MAX_TABLE_COLS {
                        row.truncate(MAX_TABLE_COLS);
                    }
                    if t.rows.len() < MAX_TABLE_ROWS {
                        t.rows.push(row);
                    } else {
                        t.truncated_rows += 1;
                    }
                }
            }
            TagEnd::TableCell => {
                if let Some(t) = &mut self.table
                    && let Some(cell) = t.current_cell.take()
                {
                    t.current_row.push(cell.finish());
                }
            }
            TagEnd::Table => {
                if let Some(mut t) = self.table.take() {
                    let col_count = t
                        .alignments
                        .len()
                        .max(t.headers.len())
                        .max(t.rows.iter().map(Vec::len).max().unwrap_or(0))
                        .min(MAX_TABLE_COLS);
                    t.alignments.resize(col_count, TableAlign::Left);
                    self.push_block(MarkdownBlock::Table {
                        alignments: t.alignments,
                        headers: t.headers,
                        rows: t.rows,
                        truncated_rows: t.truncated_rows,
                    });
                }
            }
            TagEnd::Paragraph => {
                if let Some(q) = self.quote_stack.last_mut() {
                    if let Some(cur) = q.current.take() {
                        let built = cur.finish();
                        if !built.is_empty() {
                            q.paragraphs.push(built);
                        }
                    }
                } else if let Some(item) = self.item_stack.last_mut() {
                    if let Some(cur) = item.current.take() {
                        let built = cur.finish();
                        if !built.is_empty() {
                            if item.primary.is_none() && !item.emitted {
                                item.primary = Some(built);
                            } else {
                                item.extra_paragraphs.push(built);
                            }
                        }
                    }
                } else if let Some(p) = self.paragraph.take() {
                    if !p.saw_non_image_content
                        && p.builder.text.trim().is_empty()
                        && let Some(img) = p.standalone_image
                    {
                        self.push_block(MarkdownBlock::Image {
                            alt: img.alt,
                            url: img.url,
                            title: img.title,
                            link_url: img.link_url,
                        });
                    } else {
                        let built = p.builder.finish();
                        if !built.text.is_empty() {
                            self.push_block(MarkdownBlock::Paragraph { text: built });
                        }
                    }
                }
            }
            TagEnd::FootnoteDefinition => {
                if let Some(f) = self.footnote.take() {
                    let _ = (&f.label, f.wrote_prefix);
                    let built = f.builder.finish();
                    if !built.is_empty() {
                        self.push_block(MarkdownBlock::Paragraph { text: built });
                    }
                }
            }
            TagEnd::Emphasis => {
                if let Some(b) = self.active_inline_builder() {
                    b.italic_depth = b.italic_depth.saturating_sub(1);
                }
            }
            TagEnd::Strong => {
                if let Some(b) = self.active_inline_builder() {
                    b.bold_depth = b.bold_depth.saturating_sub(1);
                }
            }
            TagEnd::Strikethrough => {
                if let Some(b) = self.active_inline_builder() {
                    b.strike_depth = b.strike_depth.saturating_sub(1);
                }
            }
            TagEnd::Link => {
                if let Some(b) = self.active_inline_builder() {
                    b.pop_link();
                }
            }
            TagEnd::Image => {
                if let Some(img) = self.image.take() {
                    let alt_fallback = if img.alt.trim().is_empty() {
                        img.url
                            .rsplit('/')
                            .next()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("image")
                            .to_owned()
                    } else {
                        img.alt.trim().to_owned()
                    };

                    // 普通段落内若当前尚无其他文本和其它图片，则先缓存为独立图片块候选；
                    // 若后续出现文字或第二个图片（如徽章行），再降级回退成行内图文。
                    if self.heading.is_none()
                        && self.table.is_none()
                        && self.quote_stack.is_empty()
                        && self.item_stack.is_empty()
                        && self.footnote.is_none()
                        && let Some(p) = &mut self.paragraph
                    {
                        if !p.saw_non_image_content
                            && p.standalone_image.is_none()
                            && p.builder.text.trim().is_empty()
                        {
                            let link_url = p
                                .builder
                                .link_stack
                                .last()
                                .and_then(|&idx| p.builder.links.get(idx))
                                .map(|l| l.url.clone());
                            p.standalone_image = Some(PendingImage {
                                url: img.url,
                                title: img.title,
                                alt: alt_fallback,
                                link_url,
                            });
                            return;
                        }

                        // 若之前暂存了第一张图片（例如一排徽章），先把它补进 builder，再继续推入当前图片。
                        p.saw_non_image_content = true;
                        if let Some(prev) = p.standalone_image.take() {
                            if let Some(url) = prev.link_url {
                                p.builder.push_link(url, prev.title.clone());
                                p.builder.push_text(&format!("[{}]", prev.alt));
                                p.builder.pop_link();
                            } else {
                                p.builder.push_inline_code(&prev.alt);
                            }
                        }
                        if p.builder.link_stack.is_empty() {
                            p.builder.push_inline_code(&alt_fallback);
                        } else {
                            p.builder.push_text(&format!("[{alt_fallback}]"));
                        }
                        return;
                    }

                    if let Some(b) = self.active_inline_builder() {
                        if b.link_stack.is_empty() {
                            b.push_inline_code(&alt_fallback);
                        } else {
                            b.push_text(&format!("[{alt_fallback}]"));
                        }
                    }
                }
            }
            TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript => {}
        }
    }

    fn handle_text(&mut self, text: &str) {
        if self.html_block || self.metadata_block {
            return;
        }
        if let Some(img) = &mut self.image {
            img.alt.push_str(text);
            return;
        }
        if let Some(cb) = &mut self.code_block {
            cb.raw.push_str(text);
            return;
        }
        // 非普通段落上下文先路由到对应 builder。
        if self.heading.is_some()
            || self.table.is_some()
            || !self.quote_stack.is_empty()
            || !self.item_stack.is_empty()
            || self.footnote.is_some()
        {
            if let Some(b) = self.active_inline_builder() {
                b.push_text(text);
            }
            return;
        }
        if let Some(p) = &mut self.paragraph {
            if !text.trim().is_empty() {
                p.saw_non_image_content = true;
                if let Some(prev) = p.standalone_image.take() {
                    if let Some(url) = prev.link_url {
                        p.builder.push_link(url, prev.title);
                        p.builder.push_text(&format!("[{}]", prev.alt));
                        p.builder.pop_link();
                    } else {
                        p.builder.push_inline_code(&prev.alt);
                    }
                }
            }
            p.builder.push_text(text);
        } else if let Some(b) = self.active_inline_builder() {
            b.push_text(text);
        }
    }

    fn handle_inline_code(&mut self, code: &str) {
        if self.html_block || self.metadata_block {
            return;
        }
        if let Some(img) = &mut self.image {
            img.alt.push_str(code);
            return;
        }
        if self.heading.is_none()
            && self.table.is_none()
            && self.quote_stack.is_empty()
            && self.item_stack.is_empty()
            && self.footnote.is_none()
            && let Some(p) = &mut self.paragraph
        {
            p.saw_non_image_content = true;
            if let Some(prev) = p.standalone_image.take() {
                if let Some(url) = prev.link_url {
                    p.builder.push_link(url, prev.title);
                    p.builder.push_text(&format!("[{}]", prev.alt));
                    p.builder.pop_link();
                } else {
                    p.builder.push_inline_code(&prev.alt);
                }
            }
        }
        if let Some(b) = self.active_inline_builder() {
            b.push_inline_code(code);
        }
    }
}

/// 将 Markdown 文本解析为结构化块级文档、TOC 及代码高亮信息（建议在后台线程调用）。
pub fn parse_markdown(input: &str, light_theme: bool) -> MarkdownDocument {
    let original_bytes = input.len();
    let truncated = original_bytes > MAX_MARKDOWN_BYTES;
    let source = truncate_utf8_prefix(input, MAX_MARKDOWN_BYTES);

    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_GFM);
    options.insert(Options::ENABLE_HEADING_ATTRIBUTES);

    let mut state = ParseState::new(light_theme);
    for event in Parser::new_ext(source, options) {
        if !state.can_push_block() {
            break;
        }
        state.handle_event(event);
    }

    if truncated || !state.can_push_block() {
        state
            .doc
            .blocks
            .push(MarkdownBlock::TruncatedNotice { original_bytes });
    }
    state.doc
}

/// 轻量 UTF-8 URL 百分号解码（遇到非法序列时原样保留 `%`）。
pub fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResolvedLink {
    ExternalUrl(String),
    HeadingAnchor(String),
    RepoFile {
        relative: PathBuf,
        anchor: Option<String>,
    },
    RepoDir(PathBuf),
    Unsupported(String),
}

fn has_uri_scheme(raw: &str) -> bool {
    let Some((scheme, _)) = raw.split_once(':') else {
        return false;
    };
    !scheme.is_empty()
        && !scheme.contains('/')
        && !scheme.contains('\\')
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn normalize_repo_relative(
    current_rel_path: &Path,
    raw_rel: &str,
) -> Result<PathBuf, &'static str> {
    let decoded = percent_decode(raw_rel);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return Ok(current_rel_path.to_path_buf());
    }

    let mut stack: Vec<String> = Vec::new();
    if !trimmed.starts_with('/')
        && let Some(parent) = current_rel_path.parent()
    {
        for comp in parent.components() {
            if let Component::Normal(seg) = comp {
                stack.push(seg.to_string_lossy().into_owned());
            }
        }
    }

    let cleaned = trimmed.trim_start_matches('/');
    for seg in cleaned.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err(tr(
                        "目标路径超出了当前仓库范围",
                        "The target path is outside the repository",
                    ));
                }
            }
            part => {
                if stack.is_empty() && part == ".git" {
                    return Err(tr(
                        "不允许直接访问 .git 内部目录",
                        "Direct access to the .git directory is not allowed",
                    ));
                }
                stack.push(part.to_owned());
            }
        }
    }

    let mut out = PathBuf::new();
    for seg in stack {
        out.push(seg);
    }
    Ok(out)
}

/// 解析 Markdown 链接目标，区分外部 URL、页内锚点、仓内文件与仓内目录并严格防路径穿越。
pub fn resolve_link_target(
    worktree_root: &Path,
    current_rel_path: &Path,
    raw_url: &str,
) -> ResolvedLink {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return ResolvedLink::Unsupported(tr("空链接目标", "The link target is empty").into());
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
    {
        return ResolvedLink::ExternalUrl(trimmed.to_owned());
    }
    if has_uri_scheme(trimmed) {
        return ResolvedLink::Unsupported(if is_zh() {
            format!("不支持打开该链接协议：{trimmed}")
        } else {
            format!("Cannot open this link protocol: {trimmed}")
        });
    }

    if let Some(anchor) = trimmed.strip_prefix('#') {
        return ResolvedLink::HeadingAnchor(percent_decode(anchor));
    }

    let (path_and_query, anchor) = match trimmed.split_once('#') {
        Some((before, frag)) => (before, (!frag.is_empty()).then(|| percent_decode(frag))),
        None => (trimmed, None),
    };
    let path_only = path_and_query.split('?').next().unwrap_or(path_and_query);

    let relative = match normalize_repo_relative(current_rel_path, path_only) {
        Ok(rel) => rel,
        Err(msg) => return ResolvedLink::Unsupported(msg.into()),
    };

    let Ok(root_real) = worktree_root.canonicalize() else {
        return ResolvedLink::Unsupported(
            tr(
                "无法访问当前仓库根目录",
                "Could not access the repository root",
            )
            .into(),
        );
    };
    let candidate = if relative.as_os_str().is_empty() {
        root_real.clone()
    } else {
        root_real.join(&relative)
    };
    let Ok(real) = candidate.canonicalize() else {
        return ResolvedLink::Unsupported(if is_zh() {
            format!("仓内目标不存在：{}", relative.display())
        } else {
            format!(
                "Target does not exist in the repository: {}",
                relative.display()
            )
        });
    };
    if !real.starts_with(&root_real) {
        return ResolvedLink::Unsupported(
            tr(
                "目标路径超出了当前仓库范围",
                "The target path is outside the repository",
            )
            .into(),
        );
    }
    let Ok(verified_rel) = real.strip_prefix(&root_real) else {
        return ResolvedLink::Unsupported(
            tr(
                "目标路径超出了当前仓库范围",
                "The target path is outside the repository",
            )
            .into(),
        );
    };
    if verified_rel
        .components()
        .next()
        .is_some_and(|c| c.as_os_str() == ".git")
    {
        return ResolvedLink::Unsupported(
            tr(
                "不允许直接访问 .git 内部目录",
                "Direct access to the .git directory is not allowed",
            )
            .into(),
        );
    }

    if real.is_dir() {
        ResolvedLink::RepoDir(verified_rel.to_path_buf())
    } else if real.is_file() {
        ResolvedLink::RepoFile {
            relative: verified_rel.to_path_buf(),
            anchor,
        }
    } else {
        ResolvedLink::Unsupported(if is_zh() {
            format!("不支持打开该文件类型：{}", relative.display())
        } else {
            format!("Cannot open this file type: {}", relative.display())
        })
    }
}

/// 校验并返回仓库内本地图片的绝对磁盘路径；拒绝远端 URL、路径穿越及超大文件。
pub fn resolve_local_image_path(
    worktree_root: &Path,
    current_rel_path: &Path,
    raw_url: &str,
) -> Option<PathBuf> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || has_uri_scheme(trimmed) {
        return None;
    }
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let path_only = without_frag.split('?').next().unwrap_or(without_frag);
    let relative = normalize_repo_relative(current_rel_path, path_only).ok()?;
    if relative.as_os_str().is_empty() {
        return None;
    }
    let ext = relative.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "avif"
    ) {
        return None;
    }
    let root_real = worktree_root.canonicalize().ok()?;
    let real = root_real.join(&relative).canonicalize().ok()?;
    if !real.starts_with(&root_real) {
        return None;
    }
    let verified_rel = real.strip_prefix(&root_real).ok()?;
    if verified_rel
        .components()
        .next()
        .is_some_and(|c| c.as_os_str() == ".git")
    {
        return None;
    }
    let meta = fs::metadata(&real).ok()?;
    if !meta.is_file() || meta.len() > MAX_LOCAL_IMAGE_BYTES {
        return None;
    }
    Some(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_rich_text_valid(rt: &RichText) {
        let mut prev_end = 0;
        for span in &rt.spans {
            assert!(span.start < span.end, "empty/inverted span: {span:?}");
            assert!(
                span.start >= prev_end,
                "overlapping span: prev_end={prev_end}, span={span:?}, text={:?}",
                rt.text
            );
            assert!(span.end <= rt.text.len());
            assert!(rt.text.is_char_boundary(span.start));
            assert!(rt.text.is_char_boundary(span.end));
            if let Some(link_idx) = span.style.link_idx {
                assert!(link_idx < rt.links.len());
            }
            prev_end = span.end;
        }
    }

    #[test]
    fn parses_headings_toc_and_duplicate_anchors() {
        let md = "# 复星医药 Octo\n\n## 安装步骤\n\n## 安装步骤\n\n### API Overview (v2)\n";
        let doc = parse_markdown(md, false);
        assert_eq!(doc.toc.len(), 4);
        assert_eq!(doc.toc[0].level, 1);
        assert_eq!(doc.toc[0].anchor, "复星医药-octo");
        assert_eq!(doc.toc[1].anchor, "安装步骤");
        assert_eq!(doc.toc[2].anchor, "安装步骤-1");
        assert_eq!(doc.toc[3].anchor, "api-overview-v2");
        assert_eq!(doc.find_anchor("#安装步骤"), Some(doc.toc[1].block_index));
        assert_eq!(doc.find_anchor("安装步骤-1"), Some(doc.toc[2].block_index));
        assert_eq!(
            doc.find_anchor("%E5%AE%89%E8%A3%85%E6%AD%A5%E9%AA%A4"),
            Some(doc.toc[1].block_index)
        );
    }

    #[test]
    fn builds_non_overlapping_utf8_spans_for_nested_inline_styles() {
        let md = "普通 **粗体 *斜粗体* 结束** ~~删除~~ `inline_code` [**带样式链接**](https://example.com)";
        let doc = parse_markdown(md, true);
        assert_eq!(doc.blocks.len(), 1);
        let MarkdownBlock::Paragraph { text } = &doc.blocks[0] else {
            panic!("expected paragraph");
        };
        assert_rich_text_valid(text);
        assert_eq!(text.links.len(), 1);
        assert_eq!(text.links[0].url, "https://example.com");
        assert!(text.spans.iter().any(|s| s.style.bold && s.style.italic));
        assert!(text.spans.iter().any(|s| s.style.strikethrough));
        assert!(text.spans.iter().any(|s| s.style.code));
        assert!(
            text.spans
                .iter()
                .any(|s| s.style.bold && s.style.link_idx == Some(0))
        );
    }

    #[test]
    fn parses_gfm_table_callout_lists_and_code_blocks() {
        let md = "\
> [!WARNING]
> 请勿直接修改生产库。

| 测试环境 | 用户端 | 管理平台 |
| :--- | :---: | ---: |
| 内部 | [Web](http://10.0.0.1) | `admin` |

- [x] 已完成任务
- [ ] 待办任务
  1. 子条目
     ```rust
     pub fn ok() -> bool { true }
     ```
";
        let doc = parse_markdown(md, false);
        assert!(doc.blocks.iter().any(|b| matches!(
            b,
            MarkdownBlock::BlockQuote {
                callout: Some(CalloutKind::Warning),
                ..
            }
        )));
        let table = doc
            .blocks
            .iter()
            .find_map(|b| match b {
                MarkdownBlock::Table {
                    alignments,
                    headers,
                    rows,
                    ..
                } => Some((alignments, headers, rows)),
                _ => None,
            })
            .expect("table block");
        assert_eq!(
            table.0,
            &vec![TableAlign::Left, TableAlign::Center, TableAlign::Right]
        );
        assert_eq!(table.1.len(), 3);
        assert_eq!(table.2.len(), 1);
        assert_rich_text_valid(&table.2[0][1]);
        assert_rich_text_valid(&table.2[0][2]);

        let list_items: Vec<_> = doc
            .blocks
            .iter()
            .filter_map(|b| match b {
                MarkdownBlock::ListItem {
                    depth,
                    ordered_number,
                    task,
                    text,
                    ..
                } => Some((*depth, *ordered_number, *task, text.plain_text())),
                _ => None,
            })
            .collect();
        assert_eq!(list_items.len(), 3);
        assert_eq!(list_items[0].2, Some(true));
        assert_eq!(list_items[1].2, Some(false));
        assert_eq!(list_items[2], (1, Some(1), None, "子条目".to_owned()));

        assert!(doc.blocks.iter().any(|b| matches!(
            b,
            MarkdownBlock::CodeBlock { language, lines, .. }
                if language == "rust" && !lines.is_empty() && !lines[0].spans.is_empty()
        )));
    }

    #[test]
    fn promotes_standalone_image_and_preserves_inline_linked_badges() {
        let md = "\
![架构图](docs/arch.png \"结构\")

[![CI](https://img.shields.io/badge/ci-ok-green)](https://github.com/org/repo/actions) 文字说明
";
        let doc = parse_markdown(md, false);
        assert!(matches!(
            &doc.blocks[0],
            MarkdownBlock::Image { alt, url, title, link_url: None }
            if alt == "架构图" && url == "docs/arch.png" && title == "结构"
        ));
        let MarkdownBlock::Paragraph { text } = &doc.blocks[1] else {
            panic!("expected paragraph with badge link");
        };
        assert_rich_text_valid(text);
        assert_eq!(text.links[0].url, "https://github.com/org/repo/actions");
        assert!(text.text.contains("[CI]"));
    }

    #[test]
    fn resolves_links_and_blocks_path_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("docs/sub")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join("README.md"), "# Root\n").unwrap();
        fs::write(root.join("docs/项目指南.md"), "# 指南\n").unwrap();
        fs::write(root.join("docs/sub/logo.png"), [0x89, b'P', b'N', b'G']).unwrap();
        fs::write(root.join(".git/config"), "[core]\n").unwrap();

        let current = Path::new("docs/当前文档.md");
        assert_eq!(
            resolve_link_target(root, current, "https://rust-lang.org"),
            ResolvedLink::ExternalUrl("https://rust-lang.org".into())
        );
        assert_eq!(
            resolve_link_target(root, current, "#%E6%8C%87%E5%8D%97"),
            ResolvedLink::HeadingAnchor("指南".into())
        );
        assert_eq!(
            resolve_link_target(root, current, "../README.md#介绍"),
            ResolvedLink::RepoFile {
                relative: PathBuf::from("README.md"),
                anchor: Some("介绍".into()),
            }
        );
        assert_eq!(
            resolve_link_target(root, current, "%E9%A1%B9%E7%9B%AE%E6%8C%87%E5%8D%97.md"),
            ResolvedLink::RepoFile {
                relative: PathBuf::from("docs/项目指南.md"),
                anchor: None,
            }
        );
        assert_eq!(
            resolve_link_target(root, current, "sub/"),
            ResolvedLink::RepoDir(PathBuf::from("docs/sub"))
        );

        assert!(matches!(
            resolve_link_target(root, current, "../../etc/passwd"),
            ResolvedLink::Unsupported(_)
        ));
        assert!(matches!(
            resolve_link_target(root, current, "../.git/config"),
            ResolvedLink::Unsupported(_)
        ));

        assert!(resolve_local_image_path(root, current, "sub/logo.png").is_some());
        assert!(resolve_local_image_path(root, current, "https://a.com/x.png").is_none());
        assert!(resolve_local_image_path(root, current, "../../escape.png").is_none());
        assert!(resolve_local_image_path(root, current, "../.git/logo.png").is_none());
    }

    #[test]
    fn truncates_oversized_markdown_safely_within_budget() {
        let unit = "## 节标题\n\n一段包含中文和 `code` 的正文。\n\n";
        let huge = unit.repeat((MAX_MARKDOWN_BYTES / unit.len()) + 200);
        let started = Instant::now();
        let doc = parse_markdown(&huge, false);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(matches!(
            doc.blocks.last(),
            Some(MarkdownBlock::TruncatedNotice { original_bytes }) if *original_bytes > MAX_MARKDOWN_BYTES
        ));
    }
}
